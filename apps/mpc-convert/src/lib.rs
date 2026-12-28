//! FLAC/WAV/AIFF/ALAC to Musepack SV8 conversion.
//!
//! A thin application around `musepack-encoder` and `musepack-rs`:
//! `AudioSource` decodes FLAC, WAV, AIFF and ALAC-in-M4A to normalized
//! `f64`, optional resampling and deterministic wide-PCM quantization feed
//! `MusepackEncoder::encode_s32`, and user metadata, cover art and ReplayGain
//! are written as a trailing APEv2 tag (read back by `musepack_rs::apev2`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod artwork;
mod audio;
pub mod batch;
mod dither;
mod loudness;
pub(crate) mod meta;
mod output;
mod parallel;
pub mod progress;
mod resample;
pub mod settings;

pub use dither::DitherMode;
pub use resample::ResampleMode;

use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use musepack_encoder::encoder::{EncoderConfig, MusepackEncoder};
use musepack_encoder::error::EncoderError;
use musepack_rs::apev2::{self, TagItem, TagValue};

/// Default Musepack encoder quality for CLI and GUI.
pub const DEFAULT_QUALITY: f32 = 5.0;
/// Minimum accepted quality.
pub const MIN_QUALITY: f32 = 0.0;
/// Maximum accepted quality.
pub const MAX_QUALITY: f32 = 10.0;

/// Standard sample rate for the encoder.
pub(crate) const MSEPACK_EXTENSION: &str = "mpc";
pub(crate) const ENCODER_IDENTITY: &str = concat!(
    "mpc-convert ",
    env!("CARGO_PKG_VERSION"),
    " (musepack-encoder)"
);

/// Cover-art handling requested by the CLI or library caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum CoverArtMode {
    /// Embed selected artwork in the APEv2 front-cover item (default).
    #[default]
    Embedded,
    /// Do not embed artwork; write `cover.jpg`/`cover.png`/`cover.webp` externally.
    External,
    /// Embed and write the same selected artwork externally.
    Both,
}

impl CoverArtMode {
    /// True when selected artwork is embedded.
    pub fn embeds(self) -> bool {
        matches!(self, Self::Embedded | Self::Both)
    }

    /// True when selected artwork is written beside the audio output.
    pub fn extracts(self) -> bool {
        matches!(self, Self::External | Self::Both)
    }
}

impl fmt::Display for CoverArtMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Embedded => "embedded",
            Self::External => "external",
            Self::Both => "both",
        })
    }
}

impl std::str::FromStr for CoverArtMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "embedded" => Ok(Self::Embedded),
            "external" => Ok(Self::External),
            "both" => Ok(Self::Both),
            _ => Err(format!(
                "invalid cover-art mode: {value} (expected embedded, external, or both)"
            )),
        }
    }
}

/// What happened while publishing one external cover-art file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CoverArtAction {
    /// The image was published atomically under a new name.
    Written,
    /// A file already existed at the destination and was left untouched.
    Existing,
    /// Different tracks in one output directory selected different images.
    Conflicted,
    /// External artwork publication failed; audio conversion is unaffected.
    Failed {
        /// User-facing detail.
        message: String,
    },
}

/// One external cover-art outcome for an output directory.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CoverArtReport {
    /// Target directory.
    pub directory: PathBuf,
    /// Intended file name, or `None` for a conflict.
    pub file_name: Option<String>,
    /// What happened.
    pub action: CoverArtAction,
}

/// Pre-resolved album artwork supplied to one file conversion.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedCover {
    pub(crate) cover: Option<meta::CoverArt>,
    pub(crate) warnings: Vec<String>,
}

/// Properties of the supported input or encoded output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioProperties {
    /// Sample rate in Hz (target rate for resampled conversions).
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u32,
    /// Source bits per sample.
    pub bits_per_sample: u32,
}

/// Result of a successful single-file conversion.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct ConversionSummary {
    /// Properties used for encoding (target sample rate when resampled).
    pub properties: AudioProperties,
    /// Encoder quality used.
    pub quality: f32,
    /// Number of target-rate PCM frames encoded.
    pub encoded_frames: u64,
    /// Number of bytes written to the output file (audio + APEv2 tag).
    pub output_bytes: u64,
}

/// Per-file metadata diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TagDiagnostics {
    /// Number of mapped APEv2 text items written (excluding ENCODER, cover,
    /// and loudness items).
    pub mapped: usize,
    /// Additional APEv2 keys written that were not part of the canonical set.
    pub freeform: Vec<String>,
    /// Distinct source keys not written in any form, lowercased and sorted.
    pub unmapped: Vec<String>,
    /// Per-file warnings (notices first, then tag/cover/loudness warnings).
    pub warnings: Vec<String>,
}

/// Everything one conversion can be asked to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConvertOptions {
    /// Write user metadata, cover art, and loudness into the APEv2 tag.
    pub write_tags: bool,
    /// Cover-art handling.
    pub cover_art: CoverArtMode,
    /// Musepack encoder quality (`0.0..=10.0`, default 5.0).
    pub quality: f32,
    /// Dither policy for floating-point and resampled samples.
    pub dither: DitherMode,
    /// Resampling policy.
    pub resample: ResampleMode,
    /// Measure 4×-oversampled true peaks for ReplayGain peak tags and
    /// clipping protection instead of sample peaks (default `false`).
    pub true_peak: bool,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            write_tags: true,
            cover_art: CoverArtMode::Embedded,
            quality: DEFAULT_QUALITY,
            dither: DitherMode::default(),
            resample: ResampleMode::default(),
            true_peak: false,
        }
    }
}

/// Failure of a single-file conversion.
#[derive(Debug)]
#[non_exhaustive]
pub enum ConvertError {
    /// The input could not be opened or inspected.
    InputOpen(PathBuf, io::Error),
    /// The input exists but is not a regular file.
    InputNotFile(PathBuf),
    /// The input is not a readable FLAC, WAV, AIFF, or ALAC-in-M4A stream.
    UnsupportedInput(PathBuf),
    /// No audio track was present.
    MissingAudioTrack,
    /// Sample rate, channels, or bit depth was absent.
    MissingAudioProperties,
    /// The sample rate cannot be handled under the selected resample policy.
    UnsupportedSampleRate(u32),
    /// The channel count is outside the supported mono/stereo range.
    UnsupportedChannels(u32),
    /// The bit depth is outside 16, 24, or 32 bits.
    UnsupportedBitDepth(u32),
    /// The encoder quality is not finite or outside 0..=10.
    InvalidQuality(f32),
    /// Resampling failed.
    ResampleFailed(&'static str),
    /// Decoding or source-integrity verification failed.
    DecodeFailed,
    /// Input and output resolve to the same file.
    SamePath(PathBuf),
    /// The output path already exists.
    OutputExists(PathBuf),
    /// The output directory does not exist.
    OutputDirectoryMissing(PathBuf),
    /// The output path could not be inspected.
    OutputInspect(PathBuf, io::Error),
    /// A temporary output file could not be created.
    TempCreate(PathBuf, io::Error),
    /// A temporary output file could not be written.
    TempWrite(PathBuf, io::Error),
    /// The encoder configuration was rejected.
    EncoderConfig(EncoderError),
    /// The encoder failed while processing audio.
    Encoder(EncoderError),
    /// Metadata could not be read or serialized.
    Metadata(&'static str),
    /// The temporary file could not be flushed or synced.
    Finalize(PathBuf, io::Error),
    /// The destination could not be published without replacing an existing file.
    Publish(PathBuf, io::Error),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputOpen(path, err) => {
                write!(f, "could not open input file: {} ({err})", path.display())
            }
            Self::InputNotFile(path) => {
                write!(f, "input is not a regular file: {}", path.display())
            }
            Self::UnsupportedInput(path) => write!(
                f,
                "input is not a supported FLAC, WAV, AIFF, or ALAC-in-M4A file: {}",
                path.display()
            ),
            Self::MissingAudioTrack => write!(f, "input contains no audio track"),
            Self::MissingAudioProperties => {
                write!(f, "could not determine sample rate, channels, or bit depth")
            }
            Self::UnsupportedSampleRate(rate) => write!(
                f,
                "unsupported sample rate {rate} Hz; native rates are 32000, 37800, 44100, and 48000 Hz \
                 (use --resample auto for input above 48 kHz, or --resample 32000|37800|44100|48000 \
                 for any rate)"
            ),
            Self::UnsupportedChannels(channels) => write!(
                f,
                "unsupported channel count {channels}; Musepack conversion supports mono and stereo (1-2 channels)"
            ),
            Self::UnsupportedBitDepth(bits) => write!(
                f,
                "unsupported bit depth {bits}; only 16-bit, 24-bit, and 32-bit (integer or float) input is supported"
            ),
            Self::InvalidQuality(quality) => write!(
                f,
                "invalid quality {quality}; expected a finite number in 0.0..=10.0"
            ),
            Self::ResampleFailed(reason) => {
                write!(
                    f,
                    "resampling failed ({reason}); no output file was published"
                )
            }
            Self::DecodeFailed => write!(
                f,
                "could not decode the input; the file may be corrupt or use unsupported features"
            ),
            Self::SamePath(path) => write!(
                f,
                "input and output refer to the same file: {}",
                path.display()
            ),
            Self::OutputExists(path) => write!(
                f,
                "output file already exists: {} (overwriting is not supported)",
                path.display()
            ),
            Self::OutputDirectoryMissing(path) => {
                write!(f, "output directory does not exist: {}", path.display())
            }
            Self::OutputInspect(path, err) => {
                write!(
                    f,
                    "could not inspect output path: {} ({err})",
                    path.display()
                )
            }
            Self::TempCreate(path, err) => write!(
                f,
                "could not create a temporary output file in the destination directory: {} ({err})",
                path.display()
            ),
            Self::TempWrite(path, err) => {
                write!(
                    f,
                    "could not write the temporary output file: {} ({err})",
                    path.display()
                )
            }
            Self::EncoderConfig(err) => write!(f, "encoder configuration rejected: {err}"),
            Self::Encoder(err) => write!(
                f,
                "Musepack encoding failed: {err}; the temporary output was discarded and no output file was published"
            ),
            Self::Metadata(reason) => write!(f, "could not write APEv2 metadata ({reason})"),
            Self::Finalize(path, err) => {
                write!(
                    f,
                    "could not finalize the output file: {} ({err})",
                    path.display()
                )
            }
            Self::Publish(path, err) => write!(
                f,
                "could not publish the output file without replacing an existing file: {} ({err}); \
                 the destination filesystem may not support hard links",
                path.display()
            ),
        }
    }
}

impl StdError for ConvertError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::InputOpen(_, err)
            | Self::OutputInspect(_, err)
            | Self::TempCreate(_, err)
            | Self::TempWrite(_, err)
            | Self::Finalize(_, err)
            | Self::Publish(_, err) => Some(err),
            Self::EncoderConfig(err) | Self::Encoder(err) => Some(err),
            _ => None,
        }
    }
}

impl AudioProperties {
    /// Validate the input envelope under the selected resampling policy.
    pub(crate) fn validate(self, resample: ResampleMode) -> Result<(), ConvertError> {
        if !(1..=2).contains(&self.channels) {
            return Err(ConvertError::UnsupportedChannels(self.channels));
        }
        if !resample.admits(self.sample_rate) {
            return Err(ConvertError::UnsupportedSampleRate(self.sample_rate));
        }
        if !matches!(self.bits_per_sample, 16 | 24 | 32) {
            return Err(ConvertError::UnsupportedBitDepth(self.bits_per_sample));
        }
        Ok(())
    }
}

/// Convert one input file with defaults.
pub fn convert_file(input: &Path, output: &Path) -> Result<ConversionSummary, ConvertError> {
    convert_file_with_options(input, output, &ConvertOptions::default())
        .map(|(summary, _, _)| summary)
}

/// Convert one input file with full options and loudness analysis enabled.
pub fn convert_file_with_options(
    input: &Path,
    output: &Path,
    options: &ConvertOptions,
) -> Result<(ConversionSummary, TagDiagnostics, Vec<CoverArtReport>), ConvertError> {
    convert_file_with_options_and_loudness(input, output, options, true)
}

/// Convert one input file with explicit loudness control.
pub fn convert_file_with_options_and_loudness(
    input: &Path,
    output: &Path,
    options: &ConvertOptions,
    write_loudness: bool,
) -> Result<(ConversionSummary, TagDiagnostics, Vec<CoverArtReport>), ConvertError> {
    validate_quality(options.quality)?;
    let interesting = options.write_tags;
    let extract = interesting && options.cover_art.extracts();
    let embed = interesting && options.cover_art.embeds();

    let existing = if interesting {
        let directory = input
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        artwork::discover(directory)
    } else {
        None
    };
    let existing_cover = existing.as_ref().and_then(|found| match found.format {
        artwork::ArtworkFormat::Jpeg | artwork::ArtworkFormat::Png => Some(meta::CoverArt {
            format: if found.format == artwork::ArtworkFormat::Jpeg {
                meta::CoverFormat::Jpeg
            } else {
                meta::CoverFormat::Png
            },
            data: found.data.clone(),
        }),
        artwork::ArtworkFormat::Webp => None,
    });
    let source_pixels = existing_cover
        .as_ref()
        .and_then(|cover| meta::cover_pixel_count(cover.format, &cover.data));
    let mut external: Option<(String, Vec<u8>)> = None;
    let mut conversion_cover: Option<ResolvedCover> = None;
    if let Some(found) = &existing {
        match found.format {
            artwork::ArtworkFormat::Jpeg | artwork::ArtworkFormat::Png => {
                let source = existing_cover
                    .as_ref()
                    .expect("JPEG/PNG existing artwork builds a cover candidate");
                let embedded_winner =
                    source_pixels.and_then(|source_pixels| match meta::read_cover(input) {
                        Ok((Some(cover), warnings))
                            if meta::cover_pixel_count(cover.format, &cover.data)
                                .is_some_and(|pixels| pixels > source_pixels) =>
                        {
                            Some((cover, warnings))
                        }
                        _ => None,
                    });
                if let Some((cover, warnings)) = embedded_winner {
                    if extract {
                        external = Some((cover.file_name(), cover.data.clone()));
                    }
                    conversion_cover = Some(ResolvedCover {
                        cover: embed.then_some(cover),
                        warnings,
                    });
                } else {
                    if extract {
                        external = Some((source.file_name(), source.data.clone()));
                    }
                    conversion_cover = Some(ResolvedCover {
                        cover: embed.then_some(source.clone()),
                        warnings: Vec::new(),
                    });
                }
            }
            artwork::ArtworkFormat::Webp => {
                if extract {
                    external = Some((
                        artwork::ArtworkFormat::Webp
                            .external_file_name()
                            .to_string(),
                        found.data.clone(),
                    ));
                }
                if !embed && extract {
                    conversion_cover = Some(ResolvedCover {
                        cover: None,
                        warnings: Vec::new(),
                    });
                }
            }
        }
    } else if extract {
        if let Ok((cover, warnings)) = meta::read_cover(input) {
            if let Some(selected) = &cover {
                external = Some((selected.file_name(), selected.data.clone()));
            }
            conversion_cover = Some(ResolvedCover {
                cover: if embed { cover } else { None },
                warnings,
            });
        }
    }

    let (summary, diagnostics) = convert_inner(
        input,
        output,
        options.write_tags,
        embed,
        conversion_cover,
        None,
        options.quality,
        options.dither,
        options.resample,
        options.write_tags && write_loudness,
        interesting && write_loudness,
        options.true_peak,
    )?;
    let mut reports = Vec::new();
    if let Some((file_name, bytes)) = external {
        reports.push(publish_single_external_bytes(output, file_name, &bytes));
    }
    Ok((summary, diagnostics, reports))
}

/// Batch-internal conversion with pre-resolved cover art and loudness.
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_file_resolved(
    input: &Path,
    output: &Path,
    write_tags: bool,
    write_loudness: bool,
    embed_cover: bool,
    resolved_cover: Option<ResolvedCover>,
    loudness: Option<&loudness::FileLoudness>,
    quality: f32,
    dither: DitherMode,
    resample: ResampleMode,
    true_peak: bool,
) -> Result<(ConversionSummary, TagDiagnostics), ConvertError> {
    validate_quality(quality)?;
    convert_inner(
        input,
        output,
        write_tags,
        embed_cover,
        resolved_cover,
        loudness,
        quality,
        dither,
        resample,
        write_loudness,
        false,
        true_peak,
    )
}

fn validate_quality(quality: f32) -> Result<(), ConvertError> {
    if !quality.is_finite() || !(MIN_QUALITY..=MAX_QUALITY).contains(&quality) {
        return Err(ConvertError::InvalidQuality(quality));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn convert_inner(
    input: &Path,
    output: &Path,
    write_tags: bool,
    embed_cover: bool,
    resolved_cover: Option<ResolvedCover>,
    loudness: Option<&loudness::FileLoudness>,
    quality: f32,
    dither: DitherMode,
    resample: ResampleMode,
    loudness_written: bool,
    analyze_live: bool,
    true_peak: bool,
) -> Result<(ConversionSummary, TagDiagnostics), ConvertError> {
    let paths = output::resolve_paths(input, output)?;
    let mut source = audio::AudioSource::open(&paths.input, resample)?;
    let source_properties = source.properties();
    let resample_target = resample.target_rate(source_properties.sample_rate);
    let properties = match resample_target {
        Some(sample_rate) => AudioProperties {
            sample_rate,
            ..source_properties
        },
        None => source_properties,
    };

    let config = EncoderConfig::new(quality, properties.sample_rate, properties.channels);
    let mut encoder = MusepackEncoder::new(config).map_err(ConvertError::EncoderConfig)?;

    let use_dither = resample_target.is_some() || source.is_float();
    let mut quantizer = if use_dither {
        dither::PcmQuantizer::new(dither)
    } else {
        dither::PcmQuantizer::exact()
    };
    let mut resampler = match resample_target {
        Some(target) => Some(resample::StreamResampler::new(
            source_properties.sample_rate,
            target,
            properties.channels,
        )?),
        None => None,
    };

    let mut decoded = Vec::new();
    let mut resampled = Vec::new();
    let mut quantized = Vec::new();
    let mut pcm: Vec<i32> = Vec::new();
    let channels = properties.channels as usize;
    let relative = paths
        .input
        .file_name()
        .map_or_else(|| paths.input.clone(), PathBuf::from);
    // Single-file conversion analyzes loudness from the same decoded/resampled
    // stream the encoder receives, on a bounded worker so the analysis overlaps
    // decoding and encoding without changing the tag values or warnings.
    let mut live_loudness = analyze_live.then(|| {
        loudness::LiveLoudnessHandle::start(
            properties.channels,
            properties.sample_rate,
            true_peak,
            relative,
        )
    });

    loop {
        if !source.next_pcm(&mut decoded)? {
            break;
        }
        if let Some(stream) = resampler.as_mut() {
            resampled.clear();
            stream.push(&decoded, &mut resampled)?;
            if let Some(live) = live_loudness.as_mut() {
                live.add_frames(&resampled);
            }
            quantizer.reduce(&resampled, &mut quantized);
            pcm.extend_from_slice(&quantized);
        } else {
            if let Some(live) = live_loudness.as_mut() {
                live.add_frames(&decoded);
            }
            quantizer.reduce(&decoded, &mut quantized);
            pcm.extend_from_slice(&quantized);
        }
    }
    if let Some(stream) = resampler.as_mut() {
        resampled.clear();
        stream.flush(&mut resampled)?;
        if let Some(live) = live_loudness.as_mut() {
            live.add_frames(&resampled);
        }
        quantizer.reduce(&resampled, &mut quantized);
        pcm.extend_from_slice(&quantized);
    }
    source.verify()?;

    let encoded = encoder.encode_s32(&pcm).map_err(ConvertError::Encoder);
    let live_result = live_loudness.map(loudness::LiveLoudnessHandle::finish);
    let loudness = live_result.as_ref().or(loudness);
    let audio_bytes = encoded?;

    let (tag_bytes, mut diagnostics) = build_tags(
        &paths.input,
        write_tags,
        embed_cover,
        resolved_cover,
        loudness,
        loudness_written,
    )?;

    // Per-file notices precede tag warnings.
    let mut notices = Vec::new();
    if let Some(target) = resample_target {
        notices.push(resample::notice(source_properties.sample_rate, target));
    }
    if use_dither {
        notices.push(dither::precision_notice(
            source.depth_label(),
            dither,
            resample_target.is_some(),
        ));
    }
    let clip_warning = {
        let mut stats = quantizer.clip_stats();
        if let Some(stream) = resampler.as_ref() {
            stats = stats.merged(stream.clip_stats());
        }
        stats.warning()
    };
    if let Some(warning) = clip_warning {
        notices.push(warning);
    }
    if !notices.is_empty() {
        diagnostics.warnings.splice(0..0, notices);
    }

    let mut temp = output::TempOutput::create(&paths.output)?;
    temp.write_all(&audio_bytes)?;
    temp.write_all(&tag_bytes)?;
    let output_bytes = (audio_bytes.len() + tag_bytes.len()) as u64;
    temp.publish(&paths.output)?;

    Ok((
        ConversionSummary {
            properties,
            quality,
            encoded_frames: (pcm.len() / channels) as u64,
            output_bytes,
        },
        diagnostics,
    ))
}

/// Build the complete trailing APEv2 tag bytes and diagnostics.
fn build_tags(
    input: &Path,
    write_tags: bool,
    embed_cover: bool,
    resolved_cover: Option<ResolvedCover>,
    loudness: Option<&loudness::FileLoudness>,
    loudness_written: bool,
) -> Result<(Vec<u8>, TagDiagnostics), ConvertError> {
    let mut owned: Vec<(String, OwnedValue)> = Vec::new();
    let mut diagnostics = TagDiagnostics::default();
    let mut cover: Option<meta::CoverArt> = None;

    if write_tags {
        let mut set = match resolved_cover {
            Some(resolved) => {
                let mut set = meta::read_tags(input, false)?;
                if embed_cover {
                    set.cover = resolved.cover.clone();
                }
                set.warnings.extend(resolved.warnings);
                set
            }
            None => meta::read_tags(input, true)?,
        };
        let not_copied = set.not_copied_warnings(loudness_written);
        set.warnings.extend(not_copied);
        diagnostics = TagDiagnostics {
            mapped: set.mapped_count(),
            freeform: set.extra_names(),
            unmapped: set.unmapped(),
            warnings: set.warnings.clone(),
        };
        if embed_cover {
            cover = set.cover.take();
        }
        for (key, value) in set.text_items() {
            owned.push((key, OwnedValue::Text(value)));
        }
        if let Some(loudness) = loudness {
            for (key, value) in &loudness.tags {
                owned.push((key.clone(), OwnedValue::Text(value.clone())));
            }
            diagnostics
                .warnings
                .extend(loudness.warnings.iter().cloned());
        }
    } else {
        let set = meta::read_tags(input, false).unwrap_or_default();
        diagnostics.unmapped = set.unmapped();
    }

    // Technical encoder identity always accompanies the tag (even --no-tags).
    owned.push((
        "ENCODER".to_string(),
        OwnedValue::Text(ENCODER_IDENTITY.to_string()),
    ));
    if let Some(cover) = cover {
        let payload = apev2::encode_cover_art(&cover.file_name(), &cover.data)
            .map_err(|_| ConvertError::Metadata("cover art exceeds APEv2 limits"))?;
        owned.push(("Cover Art (Front)".to_string(), OwnedValue::Binary(payload)));
    }

    let mut items = Vec::with_capacity(owned.len());
    for (key, value) in &owned {
        items.push(TagItem {
            key,
            value: match value {
                OwnedValue::Text(text) => TagValue::Text(text),
                OwnedValue::Binary(bytes) => TagValue::Binary(bytes),
            },
        });
    }
    let tag = apev2::encode_tag(&items)
        .map_err(|_| ConvertError::Metadata("tag fields exceed APEv2 limits"))?;
    Ok((tag, diagnostics))
}

enum OwnedValue {
    Text(String),
    Binary(Vec<u8>),
}

fn publish_single_external_bytes(output: &Path, file_name: String, bytes: &[u8]) -> CoverArtReport {
    let resolved = output
        .canonicalize()
        .unwrap_or_else(|_| output.to_path_buf());
    let directory = resolved
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let action = publish_cover_file(&directory.join(&file_name), bytes);
    CoverArtReport {
        directory,
        file_name: Some(file_name),
        action,
    }
}

/// Atomically publish a cover file without replacing an existing path.
pub(crate) fn publish_cover_file(destination: &Path, bytes: &[u8]) -> CoverArtAction {
    match fs::symlink_metadata(destination) {
        Ok(_) => CoverArtAction::Existing,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match output::publish_bytes(destination, bytes) {
                Ok(()) => CoverArtAction::Written,
                Err(ConvertError::OutputExists(_)) => CoverArtAction::Existing,
                Err(err) => CoverArtAction::Failed {
                    message: err.to_string(),
                },
            }
        }
        Err(err) => CoverArtAction::Failed {
            message: format!("could not inspect cover destination: {err}"),
        },
    }
}
