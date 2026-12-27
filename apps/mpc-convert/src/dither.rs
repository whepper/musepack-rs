//! Deterministic PCM quantization for the Musepack encoder's wide PCM input.
//!
//! `MusepackEncoder::encode_s32` accepts full-scale left-aligned `i32` PCM, so
//! 16-, 24- and 32-bit integer sources reach the encoder at their native
//! precision. 32-bit floating-point sources and resampled streams are quantized
//! to the same full-scale `i32` representation. The default policy applies a
//! deterministic triangular-PDF (TPDF) dither; [`DitherMode::None`] truncates.

use std::fmt;
use std::str::FromStr;

/// Fixed per-track dither seed (`splitmix64` state). Never derived from the
/// input path, so repeated conversions are byte-identical.
const SEED: u64 = 0x4D50_4332_3032_3601;

/// Dither policy used when normalized `f64` samples are quantized to
/// full-scale `i32` PCM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum DitherMode {
    /// Triangular-PDF dither. Exact-zero samples stay zero while the generator
    /// still advances.
    #[default]
    Tpdf,
    /// Plain truncation with no dither.
    None,
}

impl DitherMode {
    /// True when dither noise is added.
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Tpdf)
    }
}

impl fmt::Display for DitherMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tpdf => "tpdf",
            Self::None => "none",
        })
    }
}

impl FromStr for DitherMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tpdf" => Ok(Self::Tpdf),
            "none" => Ok(Self::None),
            _ => Err(format!(
                "invalid dither mode: {value} (expected tpdf or none)"
            )),
        }
    }
}

/// Per-file notice for a source that is quantized rather than passed through
/// as exact integer PCM.
pub(crate) fn precision_notice(width: &str, mode: DitherMode, resampled: bool) -> String {
    let action = if resampled {
        "resampled and quantized to 32-bit PCM"
    } else {
        "quantized to 32-bit PCM"
    };
    match mode {
        DitherMode::Tpdf => format!(
            "{width} → {action} (TPDF dither) before Musepack encoding; \
             low-order precision is replaced by deterministic dither noise"
        ),
        DitherMode::None => format!(
            "{width} → {action} (truncation, no dither) before Musepack encoding; \
             low-order precision is discarded"
        ),
    }
}

/// Triangular-PDF noise generator over `splitmix64`.
pub(crate) struct TpdfDither {
    state: u64,
}

impl TpdfDither {
    pub(crate) fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn uniform(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / (1u64 << 53) as f64;
        ((self.next_u64() >> 11) as f64 * SCALE) - 0.5
    }

    /// One TPDF noise sample on `(-1, 1)` in full-scale `i32` LSB units.
    pub(crate) fn next_lsb_noise(&mut self) -> f64 {
        self.uniform() - self.uniform()
    }
}

/// Clamping accounting for normalized samples beyond `±1.0`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ClipStats {
    clipped: u64,
    max_abs: f64,
}

impl ClipStats {
    pub(crate) fn record(&mut self, sample: f64) {
        let magnitude = sample.abs();
        if magnitude > 1.0 {
            self.clipped += 1;
            if magnitude > self.max_abs {
                self.max_abs = magnitude;
            }
        }
    }

    pub(crate) fn record_slice(&mut self, samples: &[f64]) {
        for sample in samples {
            self.record(*sample);
        }
    }

    pub(crate) fn merged(self, other: Self) -> Self {
        Self {
            clipped: self.clipped + other.clipped,
            max_abs: self.max_abs.max(other.max_abs),
        }
    }

    pub(crate) fn warning(&self) -> Option<String> {
        if self.clipped == 0 {
            return None;
        }
        let overshoot_db = 20.0 * self.max_abs.log10();
        Some(format!(
            "input clipping: {} sample(s) exceeded full scale (0 dBFS) and were \
             clamped to full scale (maximum overshoot +{overshoot_db:.2} dB)",
            self.clipped
        ))
    }
}

/// Normalized `f64` to full-scale left-aligned `i32` (`±2^31`) quantizer.
pub(crate) struct PcmQuantizer {
    dither: Option<TpdfDither>,
    clip: ClipStats,
}

impl PcmQuantizer {
    /// Quantizer with the selected dither policy.
    pub(crate) fn new(mode: DitherMode) -> Self {
        Self {
            dither: mode.is_enabled().then(|| TpdfDither::new(SEED)),
            clip: ClipStats::default(),
        }
    }

    /// Exact quantizer for integer sources: no dither is added, so normalized
    /// 16-, 24- and 32-bit integer samples round-trip exactly.
    pub(crate) fn exact() -> Self {
        Self {
            dither: None,
            clip: ClipStats::default(),
        }
    }

    pub(crate) fn clip_stats(&self) -> ClipStats {
        self.clip
    }

    /// Replace `out` with full-scale `i32` samples.
    pub(crate) fn reduce(&mut self, samples: &[f64], out: &mut Vec<i32>) {
        self.clip.record_slice(samples);
        out.clear();
        out.reserve(samples.len());
        match self.dither.as_mut() {
            Some(dither) => out.extend(samples.iter().map(|s| quantize(*s, Some(dither)))),
            None => out.extend(samples.iter().map(|s| quantize(*s, None))),
        }
    }
}

/// Quantize one normalized sample to full-scale left-aligned `i32`.
///
/// NaN becomes silence; out-of-range values are clamped. When dither is
/// present, exact-zero samples return zero but still advance the generator.
pub(crate) fn quantize(sample: f64, dither: Option<&mut TpdfDither>) -> i32 {
    const SCALE: f64 = 2_147_483_648.0;
    let normalized = if sample.is_nan() {
        0.0
    } else {
        sample.clamp(-1.0, 1.0)
    };
    let scaled = normalized * SCALE;
    let value = match dither {
        Some(dither) => {
            let noise = dither.next_lsb_noise();
            if sample == 0.0 {
                return 0;
            }
            (scaled + noise).round()
        }
        None => scaled.round(),
    };
    value.clamp(-SCALE, SCALE - 1.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_widths_round_trip_exactly() {
        // 16-bit values are represented at a spacing of 65536 in full-scale i32.
        for value in [-32768i16, -12345, -1, 0, 1, 12345, 32767] {
            let normalized = f64::from(value) / 32768.0;
            assert_eq!(quantize(normalized, None), i32::from(value) << 16);
        }
        // 24-bit values are represented at a spacing of 256.
        for value in [-8_388_608i32, -123_456, -1, 0, 1, 1_234_567, 8_388_607] {
            let normalized = f64::from(value) / 8_388_608.0;
            assert_eq!(quantize(normalized, None), value << 8);
        }
        // 32-bit values map 1:1.
        for value in [i32::MIN, -1, 0, 1, i32::MAX] {
            let normalized = f64::from(value) / 2_147_483_648.0;
            assert_eq!(quantize(normalized, None), value);
        }
    }

    #[test]
    fn clamping_and_nan_are_safe() {
        assert_eq!(quantize(f64::NAN, None), 0);
        assert_eq!(quantize(f64::INFINITY, None), i32::MAX);
        assert_eq!(quantize(f64::NEG_INFINITY, None), i32::MIN);
        assert_eq!(quantize(2.0, None), i32::MAX);
        assert_eq!(quantize(-2.0, None), i32::MIN);
    }

    #[test]
    fn zero_samples_stay_silent_and_advance_dither() {
        let mut quantizer = PcmQuantizer::new(DitherMode::Tpdf);
        let mut out = Vec::new();
        quantizer.reduce(&[0.0, -0.0, 0.5, 0.0, 0.5], &mut out);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 0);
        assert_eq!(out[3], 0);
        assert!(out[2] != 0 && out[4] != 0);
    }

    #[test]
    fn dither_is_deterministic_across_chunks() {
        let samples: Vec<f64> = (0..1000)
            .map(|index| ((index as f64) * 0.017).sin() * 0.7)
            .collect();
        let mut whole = Vec::new();
        PcmQuantizer::new(DitherMode::Tpdf).reduce(&samples, &mut whole);
        let mut chunked = Vec::new();
        let mut quantizer = PcmQuantizer::new(DitherMode::Tpdf);
        let mut part = Vec::new();
        for chunk in samples.chunks(37) {
            quantizer.reduce(chunk, &mut part);
            chunked.extend_from_slice(&part);
        }
        assert_eq!(whole, chunked);
    }

    #[test]
    fn clipping_accounting_reports_overshoot() {
        let mut quantizer = PcmQuantizer::new(DitherMode::None);
        let mut out = Vec::new();
        quantizer.reduce(&[1.5, -1.25, 0.5], &mut out);
        let warning = quantizer.clip_stats().warning().unwrap();
        assert!(warning.contains("2 sample(s)"));
        assert!(warning.contains("+3.52 dB"));
    }

    #[test]
    fn parse_display() {
        assert_eq!("tpdf".parse::<DitherMode>(), Ok(DitherMode::Tpdf));
        assert_eq!("none".parse::<DitherMode>(), Ok(DitherMode::None));
        assert!("bad".parse::<DitherMode>().is_err());
        assert_eq!(DitherMode::default(), DitherMode::Tpdf);
    }
}
