use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_ALAC, CODEC_ID_FLAC, CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F32BE_PLANAR,
    CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F32LE_PLANAR, CODEC_ID_PCM_F64BE, CODEC_ID_PCM_F64BE_PLANAR,
    CODEC_ID_PCM_F64LE, CODEC_ID_PCM_F64LE_PLANAR, CODEC_ID_PCM_S8, CODEC_ID_PCM_S8_PLANAR,
    CODEC_ID_PCM_S16BE, CODEC_ID_PCM_S16BE_PLANAR, CODEC_ID_PCM_S16LE, CODEC_ID_PCM_S16LE_PLANAR,
    CODEC_ID_PCM_S24BE, CODEC_ID_PCM_S24BE_PLANAR, CODEC_ID_PCM_S24LE, CODEC_ID_PCM_S24LE_PLANAR,
    CODEC_ID_PCM_S32BE, CODEC_ID_PCM_S32BE_PLANAR, CODEC_ID_PCM_S32LE, CODEC_ID_PCM_S32LE_PLANAR,
    CODEC_ID_PCM_U8, CODEC_ID_PCM_U8_PLANAR, CODEC_ID_PCM_U16BE, CODEC_ID_PCM_U16BE_PLANAR,
    CODEC_ID_PCM_U16LE, CODEC_ID_PCM_U16LE_PLANAR, CODEC_ID_PCM_U24BE, CODEC_ID_PCM_U24BE_PLANAR,
    CODEC_ID_PCM_U24LE, CODEC_ID_PCM_U24LE_PLANAR, CODEC_ID_PCM_U32BE, CODEC_ID_PCM_U32BE_PLANAR,
    CODEC_ID_PCM_U32LE, CODEC_ID_PCM_U32LE_PLANAR,
};
use symphonia::core::codecs::audio::{AudioCodecId, AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use crate::resample::{ResampleMode, StreamResampler};
use crate::{AudioProperties, ConvertError};

/// Probe hint for a supported input extension, or `None` to let Symphonia
/// score by content alone for any other file name.
pub(crate) fn hint_for_path(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("flac") => Some("flac"),
        Some("wav") => Some("wav"),
        Some("aiff" | "aif") => Some("aiff"),
        Some("m4a") => Some("m4a"),
        Some("mp4") => Some("mp4"),
        Some("alac") => Some("alac"),
        _ => None,
    }
}

/// Effective bits per sample for floating-point PCM codecs. The RIFF
/// reader reports `bits_per_sample = None` for float WAVE/AIFF, so the
/// codec identity is the only source for the exact width; returning it
/// here lets `AudioProperties::validate` admit 32-bit float input (and
/// reject 64-bit float with `UnsupportedBitDepth`) instead of failing
/// with a generic missing-properties error.
fn float_pcm_bits(codec: AudioCodecId) -> Option<u32> {
    match codec {
        CODEC_ID_PCM_F32LE
        | CODEC_ID_PCM_F32LE_PLANAR
        | CODEC_ID_PCM_F32BE
        | CODEC_ID_PCM_F32BE_PLANAR => Some(32),
        CODEC_ID_PCM_F64LE
        | CODEC_ID_PCM_F64LE_PLANAR
        | CODEC_ID_PCM_F64BE
        | CODEC_ID_PCM_F64BE_PLANAR => Some(64),
        _ => None,
    }
}

/// Whether `codec` is admitted as converter input: FLAC, any PCM
/// variant (width is gated separately by `AudioProperties::validate`),
/// or ALAC. Everything else — AAC/MP3/Vorbis in an MP4 or other
/// container — is rejected as `UnsupportedInput` at open, so e.g. an
/// AAC `.m4a` can never be mistaken for an ALAC input.
fn is_admitted_codec(codec: AudioCodecId) -> bool {
    matches!(
        codec,
        CODEC_ID_ALAC
            | CODEC_ID_FLAC
            | CODEC_ID_PCM_S8
            | CODEC_ID_PCM_S8_PLANAR
            | CODEC_ID_PCM_S16LE
            | CODEC_ID_PCM_S16LE_PLANAR
            | CODEC_ID_PCM_S16BE
            | CODEC_ID_PCM_S16BE_PLANAR
            | CODEC_ID_PCM_S24LE
            | CODEC_ID_PCM_S24LE_PLANAR
            | CODEC_ID_PCM_S24BE
            | CODEC_ID_PCM_S24BE_PLANAR
            | CODEC_ID_PCM_S32LE
            | CODEC_ID_PCM_S32LE_PLANAR
            | CODEC_ID_PCM_S32BE
            | CODEC_ID_PCM_S32BE_PLANAR
            | CODEC_ID_PCM_U8
            | CODEC_ID_PCM_U8_PLANAR
            | CODEC_ID_PCM_U16LE
            | CODEC_ID_PCM_U16LE_PLANAR
            | CODEC_ID_PCM_U16BE
            | CODEC_ID_PCM_U16BE_PLANAR
            | CODEC_ID_PCM_U24LE
            | CODEC_ID_PCM_U24LE_PLANAR
            | CODEC_ID_PCM_U24BE
            | CODEC_ID_PCM_U24BE_PLANAR
            | CODEC_ID_PCM_U32LE
            | CODEC_ID_PCM_U32LE_PLANAR
            | CODEC_ID_PCM_U32BE
            | CODEC_ID_PCM_U32BE_PLANAR
            | CODEC_ID_PCM_F32LE
            | CODEC_ID_PCM_F32LE_PLANAR
            | CODEC_ID_PCM_F32BE
            | CODEC_ID_PCM_F32BE_PLANAR
            | CODEC_ID_PCM_F64LE
            | CODEC_ID_PCM_F64LE_PLANAR
            | CODEC_ID_PCM_F64BE
            | CODEC_ID_PCM_F64BE_PLANAR
    )
}

/// Bit depth from an ALAC magic cookie. Symphonia's isomp4 reader
/// parses the cookie for channels/sample-rate/extra data but never
/// copies its bit-depth byte into the codec parameters, so for ALAC
/// tracks the width lives only at cookie offset 5 (after the u32
/// frame length and the compatible-version byte). Verified against
/// ffmpeg-encoded 16- and 24-bit fixtures.
fn alac_cookie_bits(codec: AudioCodecId, extra_data: &Option<Box<[u8]>>) -> Option<u32> {
    if codec != CODEC_ID_ALAC {
        return None;
    }
    let cookie = extra_data.as_ref()?;
    let depth = u32::from(*cookie.get(5)?);
    (1..=32).contains(&depth).then_some(depth)
}

/// A header shape that makes Symphonia 0.6.1's RIFF reader overflow a
/// `u16` multiply (`num_channels * bytes_per_sample`) while probing, which
/// panics in overflow-checked builds. Neither shape can occur in a valid
/// converter input (channels are gated to 1-8 later), so rejecting it in
/// [`probe_hazard`] preserves every accepted input's behavior while turning
/// the debug-build panic into the typed error the release build produces
/// (the multiply wraps there and probing then fails or reports the absurd
/// channel count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeHazard {
    /// WAV PCM `fmt` whose channel count overflows Symphonia's `u16`
    /// block-align multiply during probing (probing then fails there).
    WavPcmChannelOverflow,
    /// AIFF/AIFC PCM `COMM` whose channel count overflows the same multiply
    /// in `make_packet_info` (probing succeeds there and reports the count).
    AiffPcmChannelOverflow {
        /// Declared channel count.
        channels: u16,
        /// Effective PCM bits per sample after Symphonia's rounding.
        bits_per_sample: u16,
    },
}

/// Sniff `path` for a [`ProbeHazard`] by walking RIFF/AIFF chunks to the
/// first `fmt `/`COMM` chunk. Permissive by design: every ambiguity (short
/// reads, unknown magics, non-PCM formats, in-range counts) returns `None`
/// and leaves the file to Symphonia's own handling unchanged.
pub(crate) fn probe_hazard(path: &Path) -> Option<ProbeHazard> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header).ok()?;
    if (&header[0..4] == b"RIFF" || &header[0..4] == b"RF64") && &header[8..12] == b"WAVE" {
        wav_probe_hazard(&mut file)
    } else if &header[0..4] == b"FORM" && (&header[8..12] == b"AIFF" || &header[8..12] == b"AIFC") {
        aiff_probe_hazard(&mut file, &header[8..12] == b"AIFC")
    } else {
        None
    }
}

fn skip_chunk(file: &mut File, size: u64) -> Option<()> {
    file.seek(SeekFrom::Current((size + (size % 2)) as i64))
        .ok()?;
    Some(())
}

fn wav_probe_hazard(file: &mut File) -> Option<ProbeHazard> {
    loop {
        let mut chunk = [0u8; 8];
        file.read_exact(&mut chunk).ok()?;
        let size = u64::from(u32::from_le_bytes(chunk[4..8].try_into().ok()?));
        if &chunk[0..4] == b"fmt " {
            if size < 16 {
                return None;
            }
            let mut fmt = [0u8; 16];
            file.read_exact(&mut fmt).ok()?;
            let format_tag = u16::from_le_bytes(fmt[0..2].try_into().ok()?);
            let channels = u16::from_le_bytes(fmt[2..4].try_into().ok()?);
            let bits = u16::from_le_bytes(fmt[14..16].try_into().ok()?);
            if format_tag == 1
                && matches!(bits, 16 | 24 | 32)
                && u32::from(channels) * (u32::from(bits) / 8) > u32::from(u16::MAX)
            {
                return Some(ProbeHazard::WavPcmChannelOverflow);
            }
            return None;
        }
        skip_chunk(file, size)?;
    }
}

fn aiff_probe_hazard(file: &mut File, aifc: bool) -> Option<ProbeHazard> {
    fn rounded_pcm_bits(sample_size: u16) -> Option<u16> {
        match sample_size {
            1..=8 => Some(8),
            9..=16 => Some(16),
            17..=24 => Some(24),
            25..=32 => Some(32),
            _ => None,
        }
    }
    loop {
        let mut chunk = [0u8; 8];
        file.read_exact(&mut chunk).ok()?;
        let size = u64::from(u32::from_be_bytes(chunk[4..8].try_into().ok()?));
        if &chunk[0..4] == b"COMM" {
            let need: usize = if aifc { 22 } else { 18 };
            if size < need as u64 {
                return None;
            }
            let mut comm = [0u8; 22];
            file.read_exact(&mut comm[..need]).ok()?;
            let channels = u16::from_be_bytes(comm[0..2].try_into().ok()?);
            let sample_size = u16::from_be_bytes(comm[6..8].try_into().ok()?);
            let effective_bits = if !aifc {
                rounded_pcm_bits(sample_size)?
            } else {
                match &comm[18..22] {
                    b"none" | b"NONE" => rounded_pcm_bits(sample_size)?,
                    b"in24" | b"IN24" if sample_size == 24 => 24,
                    b"in32" | b"IN32" | b"23ni" | b"23NI" if sample_size == 32 => 32,
                    b"sowt" | b"SOWT" | b"twos" | b"TWOS" if sample_size == 16 => 16,
                    b"raw " | b"RAW " if sample_size == 8 => 8,
                    _ => return None,
                }
            };
            if u32::from(channels) * (u32::from(effective_bits) / 8) > u32::from(u16::MAX) {
                return Some(ProbeHazard::AiffPcmChannelOverflow {
                    channels,
                    bits_per_sample: effective_bits,
                });
            }
            return None;
        }
        skip_chunk(file, size)?;
    }
}

/// Byte patches that make a streamed RIFF/WAVE header truthful.
///
/// Tools that write WAV to a non-seekable pipe (ffmpeg, sox, arecord) cannot
/// seek back to fill in the real sizes, so they emit u32::MAX or 0 for the
/// RIFF and data chunk size fields. Symphonia 0.6.1 maps a u32::MAX data
/// length to "unknown" and keeps reading until EOF, where its final packet
/// read fails with UnexpectedEof; the converter surfaces that as
/// DecodeFailed ("could not decode the input") even though every sample
/// decoded fine. Rewriting both size fields to the real byte counts makes the
/// demuxer end the stream cleanly, exactly like a seekably-written file.
///
/// Returns the (offset, little-endian u32) patches to apply, or None when
/// the file is not a RIFF/WAVE file. The file position is reset to 0 on return.
fn streamed_wav_patches(file: &mut File, file_len: u64) -> Option<Vec<(u64, [u8; 4])>> {
    let mut header = [0u8; 12];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }
    let mut patches = Vec::new();
    let riff_size = u32::from_le_bytes(header[4..8].try_into().ok()?);
    if riff_size == u32::MAX || riff_size == 0 {
        let real = file_len.saturating_sub(8).min(u64::from(u32::MAX));
        patches.push((4, (real as u32).to_le_bytes()));
    }
    let mut offset = 12u64;
    loop {
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut chunk = [0u8; 8];
        if file.read_exact(&mut chunk).is_err() {
            break;
        }
        let size = u32::from_le_bytes(chunk[4..8].try_into().ok()?);
        if &chunk[0..4] == b"data" {
            if size == u32::MAX || size == 0 {
                let real = file_len.saturating_sub(offset + 8).min(u64::from(u32::MAX));
                patches.push((offset + 4, (real as u32).to_le_bytes()));
            }
            break;
        }
        offset = offset.saturating_add(8 + u64::from(size) + u64::from(size % 2));
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    Some(patches)
}

/// A seekable File view that applies a few 4-byte header patches on read,
/// so a streamed WAV placeholder sizes become the real byte counts without
/// copying or modifying the original file.
struct PatchedHeaderSource {
    inner: File,
    len: u64,
    patches: Vec<(u64, [u8; 4])>,
}

impl Read for PatchedHeaderSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        if count > 0 {
            let end = self.inner.stream_position()?;
            let start = end - count as u64;
            for &(offset, bytes) in &self.patches {
                let patch_end = offset + 4;
                let overlap_start = offset.max(start);
                let overlap_end = patch_end.min(end);
                if overlap_start < overlap_end {
                    let src = (overlap_start - offset) as usize;
                    let dst = (overlap_start - start) as usize;
                    let len = (overlap_end - overlap_start) as usize;
                    buf[dst..dst + len].copy_from_slice(&bytes[src..src + len]);
                }
            }
        }
        Ok(count)
    }
}

impl Seek for PatchedHeaderSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl MediaSource for PatchedHeaderSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

/// Probe only the audio codec identity of `path` (no decode), for
/// batch discovery's `.m4a` sniff. `None` means the file could not be
/// probed at all; callers decide how to treat unknown codecs.
/// Probe only the audio codec identity of `path` (no decode), for batch
/// discovery's `.m4a` sniff.
pub(crate) fn probe_audio_codec(path: &Path) -> Option<AudioCodecId> {
    match probe_hazard(path) {
        Some(ProbeHazard::WavPcmChannelOverflow) => return None,
        Some(ProbeHazard::AiffPcmChannelOverflow {
            bits_per_sample, ..
        }) => {
            return Some(match bits_per_sample {
                8 => CODEC_ID_PCM_S8,
                16 => CODEC_ID_PCM_S16BE,
                24 => CODEC_ID_PCM_S24BE,
                _ => CODEC_ID_PCM_S32BE,
            });
        }
        None => {}
    }
    let file = File::open(path).ok()?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = hint_for_path(path) {
        hint.with_extension(extension);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let params = track.codec_params.as_ref()?.audio()?;
    Some(params.codec)
}

/// Whether `codec` is ALAC — the batch `.m4a` admission test.
pub(crate) fn is_alac_codec(codec: AudioCodecId) -> bool {
    codec == CODEC_ID_ALAC
}

/// A validated FLAC, WAV, AIFF or ALAC-in-M4A stream and its decoder,
/// producing interleaved normalized `f64` PCM.
pub(crate) struct AudioSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    properties: AudioProperties,
    is_float: bool,
}

impl AudioSource {
    /// Open a source, admitting rates the selected resampling policy can
    /// satisfy and mono/stereo layouts only.
    pub(crate) fn open(path: &Path, resample: ResampleMode) -> Result<Self, ConvertError> {
        let mut file =
            File::open(path).map_err(|err| ConvertError::InputOpen(path.to_path_buf(), err))?;
        let metadata = file
            .metadata()
            .map_err(|err| ConvertError::InputOpen(path.to_path_buf(), err))?;
        if !metadata.is_file() {
            return Err(ConvertError::InputNotFile(path.to_path_buf()));
        }
        match probe_hazard(path) {
            Some(ProbeHazard::WavPcmChannelOverflow) => {
                return Err(ConvertError::UnsupportedInput(path.to_path_buf()));
            }
            Some(ProbeHazard::AiffPcmChannelOverflow { channels, .. }) => {
                return Err(ConvertError::UnsupportedChannels(u32::from(channels)));
            }
            None => {}
        }

        let source = match streamed_wav_patches(&mut file, metadata.len()) {
            Some(patches) if !patches.is_empty() => MediaSourceStream::new(
                Box::new(PatchedHeaderSource {
                    inner: file,
                    len: metadata.len(),
                    patches,
                }),
                Default::default(),
            ),
            _ => MediaSourceStream::new(Box::new(file), Default::default()),
        };
        let mut hint = Hint::new();
        if let Some(extension) = hint_for_path(path) {
            hint.with_extension(extension);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|_| ConvertError::UnsupportedInput(path.to_path_buf()))?;

        let (track_id, properties, is_float, decoder) = {
            let track = format
                .default_track(TrackType::Audio)
                .ok_or(ConvertError::MissingAudioTrack)?;
            let params = track
                .codec_params
                .as_ref()
                .and_then(|params| params.audio())
                .ok_or(ConvertError::MissingAudioProperties)?;

            let sample_rate = params
                .sample_rate
                .ok_or(ConvertError::MissingAudioProperties)?;
            let channels = params
                .channels
                .as_ref()
                .map(|channels| channels.count())
                .ok_or(ConvertError::MissingAudioProperties)?;
            let channels =
                u32::try_from(channels).map_err(|_| ConvertError::MissingAudioProperties)?;
            if !is_admitted_codec(params.codec) {
                return Err(ConvertError::UnsupportedInput(path.to_path_buf()));
            }
            let bits_per_sample = params
                .bits_per_sample
                .or_else(|| float_pcm_bits(params.codec))
                .or_else(|| alac_cookie_bits(params.codec, &params.extra_data))
                .ok_or(ConvertError::MissingAudioProperties)?;
            let properties = AudioProperties {
                sample_rate,
                channels,
                bits_per_sample,
            };
            properties.validate(resample)?;

            let mut options = AudioDecoderOptions::default();
            options.verify = true;
            let decoder = symphonia::default::get_codecs()
                .make_audio_decoder(params, &options)
                .map_err(|_| ConvertError::UnsupportedInput(path.to_path_buf()))?;

            (
                track.id,
                properties,
                float_pcm_bits(params.codec).is_some(),
                decoder,
            )
        };

        Ok(Self {
            format,
            decoder,
            track_id,
            properties,
            is_float,
        })
    }

    pub(crate) fn properties(&self) -> AudioProperties {
        self.properties
    }

    pub(crate) fn is_float(&self) -> bool {
        self.is_float
    }

    /// Source width for diagnostics.
    pub(crate) fn depth_label(&self) -> &'static str {
        match (self.properties.bits_per_sample, self.is_float) {
            (16, _) => "16-bit",
            (24, _) => "24-bit",
            (32, true) => "32-bit float",
            (32, false) => "32-bit integer",
            _ => "unsupported-depth",
        }
    }

    /// Decode the next audio packet into interleaved normalized `f64` PCM.
    /// Returns `false` at end of stream.
    pub(crate) fn next_pcm(&mut self, pcm: &mut Vec<f64>) -> Result<bool, ConvertError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(false),
                Err(_) => return Err(ConvertError::DecodeFailed),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let decoded = self
                .decoder
                .decode(&packet)
                .map_err(|_| ConvertError::DecodeFailed)?;
            if decoded.spec().rate() != self.properties.sample_rate
                || decoded.spec().channels().count() != self.properties.channels as usize
            {
                return Err(ConvertError::DecodeFailed);
            }
            decoded.copy_to_vec_interleaved::<f64>(pcm);
            return Ok(true);
        }
    }

    /// Run decoder end-of-stream verification (FLAC MD5).
    pub(crate) fn verify(&mut self) -> Result<(), ConvertError> {
        if self.decoder.finalize().verify_ok == Some(false) {
            return Err(ConvertError::DecodeFailed);
        }
        Ok(())
    }
}

/// Probe one input for planning without decoding.
pub(crate) fn probe_input(
    path: &Path,
    resample: ResampleMode,
) -> Result<(AudioProperties, Option<u32>), ConvertError> {
    let source = AudioSource::open(path, resample)?;
    let properties = source.properties();
    let target = resample.target_rate(properties.sample_rate);
    if let Some(target_rate) = target {
        StreamResampler::new(properties.sample_rate, target_rate, properties.channels)?;
    }
    Ok((properties, target))
}
