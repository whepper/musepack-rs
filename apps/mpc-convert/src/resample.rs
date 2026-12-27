//! Optional sample-rate conversion for `--resample`.
//!
//! The Musepack SV8 encoder accepts 32, 37.8, 44.1 and 48 kHz. Native rates
//! pass through untouched; other rates are converted with a streaming
//! windowed-sinc resampler (`rubato`, MIT) or rejected under
//! [`ResampleMode::Off`]. Samples enter and leave as normalized `f64`; no
//! intermediate integer quantization happens at the source rate.

use std::fmt;
use std::str::FromStr;

use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

use crate::ConvertError;
use crate::dither::ClipStats;

/// Sample rates the encoder accepts and the resampling targets.
pub(crate) const ENCODER_RATES: [u32; 4] = [32_000, 37_800, 44_100, 48_000];

const INPUT_CHUNK_FRAMES: usize = 4_096;
const SINC_LEN: usize = 256;
const OVERSAMPLING_FACTOR: usize = 256;
const F_CUTOFF: f32 = 0.95;
const MAX_FLUSH_CHUNKS: usize = 16;

/// What `--resample` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ResampleMode {
    /// Never resample: only native encoder rates are admitted.
    Off,
    /// Keep native rates untouched; map 88.2/176.4 kHz to 44.1 kHz and every
    /// other rate above 48 kHz to 48 kHz. Rates below 32 kHz are rejected.
    #[default]
    Auto,
    /// Resample any source not already at this rate to it.
    Fixed(u32),
}

impl ResampleMode {
    /// Target rate for `source_rate`, or `None` when the stream passes through
    /// untouched. Under `Auto` a low, non-native rate also returns `None` and
    /// is rejected by [`Self::admits`].
    pub fn target_rate(self, source_rate: u32) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Auto => {
                if ENCODER_RATES.contains(&source_rate) {
                    None
                } else if matches!(source_rate, 88_200 | 176_400) {
                    Some(44_100)
                } else if source_rate > 48_000 {
                    Some(48_000)
                } else {
                    None
                }
            }
            Self::Fixed(target) => (source_rate != target).then_some(target),
        }
    }

    /// Whether a source at `source_rate` may be opened under this mode.
    pub(crate) fn admits(self, source_rate: u32) -> bool {
        ENCODER_RATES.contains(&source_rate) || self.target_rate(source_rate).is_some()
    }
}

impl fmt::Display for ResampleMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("off"),
            Self::Auto => f.write_str("auto"),
            Self::Fixed(rate) => write!(f, "{rate}"),
        }
    }
}

impl FromStr for ResampleMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "off" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            "32000" => Ok(Self::Fixed(32_000)),
            "37800" => Ok(Self::Fixed(37_800)),
            "44100" => Ok(Self::Fixed(44_100)),
            "48000" => Ok(Self::Fixed(48_000)),
            _ => Err(format!(
                "invalid resample mode: {value} (expected off, auto, 32000, 37800, 44100, or 48000)"
            )),
        }
    }
}

/// Per-file diagnostic for a stream that is actually resampled.
pub(crate) fn notice(source_rate: u32, target_rate: u32) -> String {
    format!("{source_rate} Hz \u{2192} {target_rate} Hz (resampled)")
}

/// Streaming sample-rate converter for one file.
pub(crate) struct StreamResampler {
    resampler: SincFixedIn<f64>,
    channels: usize,
    source_rate: u32,
    target_rate: u32,
    input: Vec<f64>,
    in_planar: Vec<Vec<f64>>,
    out_planar: Vec<Vec<f64>>,
    pending: Vec<f64>,
    pending_start: usize,
    hold: usize,
    out_capacity: usize,
    source_clip: ClipStats,
    total_in: u64,
    emitted: u64,
    finished: bool,
}

impl StreamResampler {
    /// Build a converter for `source_rate` → `target_rate`.
    pub(crate) fn new(
        source_rate: u32,
        target_rate: u32,
        channels: u32,
    ) -> Result<Self, ConvertError> {
        if source_rate == 0
            || target_rate == 0
            || source_rate == target_rate
            || !(1..=2).contains(&channels)
            || !ENCODER_RATES.contains(&target_rate)
        {
            return Err(ConvertError::ResampleFailed(
                "invalid resampling request (needs two distinct rates, a supported target, and 1-2 channels)",
            ));
        }
        let channels = channels as usize;
        let parameters = SincInterpolationParameters {
            sinc_len: SINC_LEN,
            f_cutoff: F_CUTOFF,
            oversampling_factor: OVERSAMPLING_FACTOR,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let resampler = SincFixedIn::<f64>::new(
            f64::from(target_rate) / f64::from(source_rate),
            1.0,
            parameters,
            INPUT_CHUNK_FRAMES,
            channels,
        )
        .map_err(|_| ConvertError::ResampleFailed("could not create the sinc resampler"))?;
        let out_capacity = resampler.output_frames_next();
        Ok(Self {
            resampler,
            channels,
            source_rate,
            target_rate,
            input: Vec::with_capacity(INPUT_CHUNK_FRAMES * channels * 2),
            in_planar: vec![vec![0.0; INPUT_CHUNK_FRAMES]; channels],
            out_planar: vec![vec![0.0; out_capacity]; channels],
            pending: Vec::with_capacity(out_capacity * channels * 4),
            pending_start: 0,
            hold: out_capacity,
            out_capacity,
            source_clip: ClipStats::default(),
            total_in: 0,
            emitted: 0,
            finished: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn emitted_frames(&self) -> u64 {
        self.emitted
    }

    /// Clamping accounting for source-rate samples clamped before the filter.
    pub(crate) fn clip_stats(&self) -> ClipStats {
        self.source_clip
    }

    /// Feed normalized interleaved `f64` and append final output samples to
    /// `out`.
    pub(crate) fn push(&mut self, samples: &[f64], out: &mut Vec<f64>) -> Result<(), ConvertError> {
        if self.finished {
            return Err(ConvertError::ResampleFailed(
                "resampler fed after its final flush",
            ));
        }
        if samples.len() % self.channels != 0 {
            return Err(ConvertError::ResampleFailed(
                "decoded PCM is not channel-aligned",
            ));
        }
        self.total_in += (samples.len() / self.channels) as u64;
        self.source_clip.record_slice(samples);
        self.input
            .extend(samples.iter().map(|sample| sanitize(*sample)));
        while self.input.len() >= self.chunk_samples() {
            self.process_filled_chunk()?;
            self.emit_ready(out);
        }
        Ok(())
    }

    /// Drain the filter history and append the exact remaining tail.
    pub(crate) fn flush(&mut self, out: &mut Vec<f64>) -> Result<(), ConvertError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let target_frames = self.target_frames();
        let mut flushes = 0;
        while (self.pending_frames() as u64 + self.emitted) < target_frames
            && flushes < MAX_FLUSH_CHUNKS
        {
            self.pad_to_chunk();
            self.process_filled_chunk()?;
            flushes += 1;
        }
        let remaining = usize::try_from(target_frames.saturating_sub(self.emitted))
            .unwrap_or(usize::MAX)
            .min(self.pending_frames());
        self.emit_frames(remaining, out);
        self.compact();
        Ok(())
    }

    fn target_frames(&self) -> u64 {
        let numerator = u128::from(self.total_in) * u128::from(self.target_rate)
            + u128::from(self.source_rate) / 2;
        (numerator / u128::from(self.source_rate)) as u64
    }

    fn chunk_samples(&self) -> usize {
        INPUT_CHUNK_FRAMES * self.channels
    }

    fn pending_frames(&self) -> usize {
        self.pending.len() / self.channels - self.pending_start
    }

    fn emit_ready(&mut self, out: &mut Vec<f64>) {
        let available = self.pending_frames();
        if available > self.hold {
            let frames = available - self.hold;
            self.emit_frames(frames, out);
        }
        self.compact();
    }

    fn pad_to_chunk(&mut self) {
        let needed = self.chunk_samples();
        if self.input.len() < needed {
            self.input.resize(needed, 0.0);
        }
    }

    fn process_filled_chunk(&mut self) -> Result<(), ConvertError> {
        let chunk_samples = self.chunk_samples();
        for (channel, planar) in self.in_planar.iter_mut().enumerate() {
            for (frame, samples) in self.input[..chunk_samples]
                .chunks_exact(self.channels)
                .enumerate()
            {
                planar[frame] = samples[channel];
            }
        }
        self.input.drain(..chunk_samples);
        let (_, produced) = self
            .resampler
            .process_into_buffer(&self.in_planar, &mut self.out_planar, None)
            .map_err(|_| ConvertError::ResampleFailed("the resampler rejected a chunk"))?;
        let produced = produced.min(self.out_capacity);
        for frame in 0..produced {
            for channel in 0..self.channels {
                self.pending.push(self.out_planar[channel][frame]);
            }
        }
        Ok(())
    }

    fn emit_frames(&mut self, frames: usize, out: &mut Vec<f64>) {
        let frames = frames.min(self.pending_frames());
        if frames == 0 {
            return;
        }
        let start = self.pending_start * self.channels;
        let end = start + frames * self.channels;
        out.extend_from_slice(&self.pending[start..end]);
        self.pending_start += frames;
        self.emitted += frames as u64;
    }

    fn compact(&mut self) {
        if self.pending_start >= self.out_capacity {
            let start = self.pending_start * self.channels;
            self.pending.drain(..start);
            self.pending_start = 0;
        }
    }
}

fn sanitize(sample: f64) -> f64 {
    if sample.is_nan() {
        0.0
    } else {
        sample.clamp(-1.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, frames: usize, frequency: f64, peak: f64) -> Vec<f64> {
        (0..frames)
            .map(|frame| {
                peak * (2.0 * std::f64::consts::PI * frequency * frame as f64 / f64::from(rate))
                    .sin()
            })
            .collect()
    }

    fn resample(source_rate: u32, target_rate: u32, channels: u32, input: &[f64]) -> Vec<f64> {
        let mut stream = StreamResampler::new(source_rate, target_rate, channels).unwrap();
        let mut out = Vec::new();
        for chunk in input.chunks(1_000 * channels as usize) {
            stream.push(chunk, &mut out).unwrap();
        }
        stream.flush(&mut out).unwrap();
        assert_eq!(
            stream.emitted_frames(),
            out.len() as u64 / u64::from(channels)
        );
        out
    }

    #[test]
    fn mode_parsing_display_and_rates() {
        assert_eq!("off".parse::<ResampleMode>(), Ok(ResampleMode::Off));
        assert_eq!("auto".parse::<ResampleMode>(), Ok(ResampleMode::Auto));
        assert_eq!(
            "32000".parse::<ResampleMode>(),
            Ok(ResampleMode::Fixed(32_000))
        );
        assert_eq!(
            "37800".parse::<ResampleMode>(),
            Ok(ResampleMode::Fixed(37_800))
        );
        assert_eq!(
            "44100".parse::<ResampleMode>(),
            Ok(ResampleMode::Fixed(44_100))
        );
        assert_eq!(
            "48000".parse::<ResampleMode>(),
            Ok(ResampleMode::Fixed(48_000))
        );
        assert!("96000".parse::<ResampleMode>().is_err());
        assert_eq!(ResampleMode::default(), ResampleMode::Auto);

        let auto = ResampleMode::Auto;
        for rate in ENCODER_RATES {
            assert_eq!(auto.target_rate(rate), None);
            assert!(auto.admits(rate));
        }
        assert_eq!(auto.target_rate(88_200), Some(44_100));
        assert_eq!(auto.target_rate(176_400), Some(44_100));
        assert_eq!(auto.target_rate(96_000), Some(48_000));
        assert_eq!(auto.target_rate(22_050), None);
        assert!(!auto.admits(22_050));
        assert!(!ResampleMode::Off.admits(96_000));
        assert!(ResampleMode::Fixed(44_100).admits(22_050));
    }

    #[test]
    fn output_length_is_exact_and_chunk_independent() {
        for (source, target) in [
            (96_000u32, 48_000u32),
            (88_200, 44_100),
            (176_400, 44_100),
            (192_000, 48_000),
            (48_000, 44_100),
            (44_100, 48_000),
        ] {
            for frames in [1usize, 37, 4_095, 4_096, 12_000] {
                let input = sine(source, frames, 440.0, 0.5);
                let whole = resample(source, target, 1, &input);
                let expected = (frames as u128 * u128::from(target) + u128::from(source) / 2)
                    / u128::from(source);
                assert_eq!(whole.len() as u128, expected);

                let mut stream = StreamResampler::new(source, target, 1).unwrap();
                let mut chunked = Vec::new();
                for chunk in input.chunks(777) {
                    stream.push(chunk, &mut chunked).unwrap();
                }
                stream.flush(&mut chunked).unwrap();
                assert_eq!(whole, chunked);
            }
        }
    }

    #[test]
    fn impulse_response_is_time_aligned() {
        let source = 96_000u32;
        for impulse_at in [100usize, 4_196, 8_292, 11_900] {
            let mut input = vec![0.0; 12_000];
            input[impulse_at] = 1.0;
            let out = resample(source, 48_000, 1, &input);
            let (peak_at, _) = out
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
                .expect("impulse survives");
            let expected = impulse_at / 2;
            assert!(peak_at.abs_diff(expected) <= 2);
        }
    }

    #[test]
    fn stereo_channels_stay_separate() {
        let frames = 8_820usize;
        let left = sine(88_200, frames, 500.0, 0.5);
        let right = sine(88_200, frames, 2_000.0, 0.25);
        let mut interleaved = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            interleaved.push(left[index]);
            interleaved.push(right[index]);
        }
        let out = resample(88_200, 44_100, 2, &interleaved);
        let right_peak = out
            .iter()
            .skip(1)
            .step_by(2)
            .fold(0.0f64, |peak, sample| peak.max(sample.abs()));
        assert!((right_peak - 0.25).abs() < 0.02);
    }
}
