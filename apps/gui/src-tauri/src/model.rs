//! Serializable GUI settings and translation into `mpc-convert`'s shared
//! UI-neutral settings model.

use mpc_convert::batch::{BatchOptions, default_jobs};
use mpc_convert::settings::{
    DEFAULT_COVER_ART, DEFAULT_DITHER, DEFAULT_QUALITY, DEFAULT_RECURSIVE, DEFAULT_RESAMPLE,
    DEFAULT_SKIP_EXISTING, DEFAULT_WRITE_TAGS, EncodingRequest, ResolvedEncoding, resolve_encoding,
    validate_jobs,
};
use mpc_convert::{ConvertOptions, CoverArtMode, DitherMode, ResampleMode};
use serde::{Deserialize, Serialize};

/// Cover-art handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoverArtDto {
    /// Embed in the APEv2 tag.
    Embedded,
    /// Write beside the audio file.
    External,
    /// Embed and write beside the audio file.
    Both,
}

impl CoverArtDto {
    pub fn to_mode(self) -> CoverArtMode {
        match self {
            Self::Embedded => CoverArtMode::Embedded,
            Self::External => CoverArtMode::External,
            Self::Both => CoverArtMode::Both,
        }
    }
}

/// Dither / quantization policy for float and resampled samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DitherDto {
    /// Deterministic TPDF dither.
    Tpdf,
    /// Plain truncation.
    None,
}

impl DitherDto {
    pub fn to_mode(self) -> DitherMode {
        match self {
            Self::Tpdf => DitherMode::Tpdf,
            Self::None => DitherMode::None,
        }
    }
}

/// Resampling policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResampleDto {
    /// Reject non-native rates.
    #[serde(rename = "off")]
    Off,
    /// Keep native rates, map Hi-Res to the nearest family target.
    #[serde(rename = "auto")]
    Auto,
    /// Resample everything not already at 32 kHz.
    #[serde(rename = "32000")]
    Rate32000,
    /// Resample everything not already at 37.8 kHz.
    #[serde(rename = "37800")]
    Rate37800,
    /// Resample everything not already at 44.1 kHz.
    #[serde(rename = "44100")]
    Rate44100,
    /// Resample everything not already at 48 kHz.
    #[serde(rename = "48000")]
    Rate48000,
}

impl ResampleDto {
    pub fn to_mode(self) -> ResampleMode {
        match self {
            Self::Off => ResampleMode::Off,
            Self::Auto => ResampleMode::Auto,
            Self::Rate32000 => ResampleMode::Fixed(32_000),
            Self::Rate37800 => ResampleMode::Fixed(37_800),
            Self::Rate44100 => ResampleMode::Fixed(44_100),
            Self::Rate48000 => ResampleMode::Fixed(48_000),
        }
    }
}

/// Parallel conversion worker selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobsModeDto {
    /// Use the detected logical CPU count.
    Auto,
    /// Use the explicit positive worker count.
    Custom,
}

/// Amount of detail shown in the activity log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogDetailDto {
    /// Human summary and failures.
    Normal,
    /// Every pipeline event, including preparation detail.
    Detailed,
    /// Failures only.
    Quiet,
}

/// Everything the settings inspector can change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSettings {
    pub quality: f32,
    pub write_tags: bool,
    /// Measure 4×-oversampled true peaks for ReplayGain peak tags and
    /// clipping protection instead of sample peaks.
    #[serde(default)]
    pub true_peak: bool,
    pub cover_art: CoverArtDto,
    pub dither: DitherDto,
    pub resample: ResampleDto,
    pub recursive: bool,
    pub skip_existing: bool,
    pub jobs_mode: JobsModeDto,
    pub jobs: u32,
    pub log_detail: LogDetailDto,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            quality: DEFAULT_QUALITY,
            write_tags: DEFAULT_WRITE_TAGS,
            true_peak: false,
            cover_art: match DEFAULT_COVER_ART {
                CoverArtMode::External => CoverArtDto::External,
                CoverArtMode::Both => CoverArtDto::Both,
                _ => CoverArtDto::Embedded,
            },
            dither: match DEFAULT_DITHER {
                DitherMode::None => DitherDto::None,
                _ => DitherDto::Tpdf,
            },
            resample: match DEFAULT_RESAMPLE {
                ResampleMode::Auto => ResampleDto::Auto,
                ResampleMode::Fixed(32_000) => ResampleDto::Rate32000,
                ResampleMode::Fixed(37_800) => ResampleDto::Rate37800,
                ResampleMode::Fixed(44_100) => ResampleDto::Rate44100,
                ResampleMode::Fixed(48_000) => ResampleDto::Rate48000,
                _ => ResampleDto::Off,
            },
            recursive: DEFAULT_RECURSIVE,
            skip_existing: DEFAULT_SKIP_EXISTING,
            jobs_mode: JobsModeDto::Auto,
            jobs: u32::try_from(default_jobs()).unwrap_or(u32::MAX),
            log_detail: LogDetailDto::Normal,
        }
    }
}

impl GuiSettings {
    /// Resolve, validate, and translate UI state through the shared settings.
    pub fn resolve(&self) -> Result<ResolvedGuiSettings, String> {
        let encoding = resolve_encoding(EncodingRequest {
            quality: self.quality,
            dither: self.dither.to_mode(),
            resample: self.resample.to_mode(),
        })
        .map_err(|err| err.to_string())?;

        let jobs = match self.jobs_mode {
            JobsModeDto::Auto => default_jobs(),
            JobsModeDto::Custom => {
                let jobs =
                    usize::try_from(self.jobs).map_err(|_| "invalid worker count".to_string())?;
                validate_jobs(jobs).map_err(|err| err.to_string())?;
                jobs
            }
        };

        Ok(ResolvedGuiSettings {
            encoding,
            write_tags: self.write_tags,
            true_peak: self.true_peak,
            cover_art: self.cover_art.to_mode(),
            recursive: self.recursive,
            skip_existing: self.skip_existing,
            jobs,
        })
    }
}

/// Concrete validated settings passed to conversion jobs.
#[derive(Debug, Clone)]
pub struct ResolvedGuiSettings {
    pub encoding: ResolvedEncoding,
    pub write_tags: bool,
    pub true_peak: bool,
    pub cover_art: CoverArtMode,
    pub recursive: bool,
    pub skip_existing: bool,
    pub jobs: usize,
}

impl ResolvedGuiSettings {
    pub fn convert_options(&self) -> ConvertOptions {
        ConvertOptions {
            write_tags: self.write_tags,
            cover_art: self.cover_art,
            quality: self.encoding.quality,
            dither: self.encoding.dither,
            resample: self.encoding.resample,
            true_peak: self.true_peak,
        }
    }

    pub fn batch_options(&self) -> BatchOptions {
        BatchOptions {
            dry_run: false,
            skip_existing: self.skip_existing,
            write_tags: self.write_tags,
            cover_art: self.cover_art,
            jobs: self.jobs,
            quality: self.encoding.quality,
            dither: self.encoding.dither,
            resample: self.encoding.resample,
            true_peak: self.true_peak,
        }
    }
}

/// Validate persisted settings and keep only a usable destination string.
pub fn validate_destination(destination: &Option<String>) -> Result<Option<String>, String> {
    match destination {
        None => Ok(None),
        Some(value) if value.trim().is_empty() => Ok(None),
        Some(value) => Ok(Some(value.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpc_convert::batch::default_jobs;

    #[test]
    fn defaults_match_the_cli() {
        let settings = GuiSettings::default();
        assert_eq!(settings.quality, 5.0);
        assert!(settings.write_tags);
        assert!(!settings.true_peak);
        assert_eq!(settings.cover_art, CoverArtDto::Embedded);
        assert_eq!(settings.dither, DitherDto::Tpdf);
        assert_eq!(settings.resample, ResampleDto::Auto);
        assert!(settings.recursive);
        assert!(!settings.skip_existing);
        assert_eq!(settings.jobs_mode, JobsModeDto::Auto);
        assert_eq!(settings.jobs as usize, default_jobs());

        let resolved = settings.resolve().unwrap();
        assert_eq!(resolved.encoding.quality, 5.0);
        assert_eq!(resolved.encoding.dither, DitherMode::Tpdf);
        assert_eq!(resolved.encoding.resample, ResampleMode::Auto);
        assert_eq!(resolved.jobs, default_jobs());
        let options = resolved.convert_options();
        assert_eq!(options.quality, 5.0);
        assert_eq!(options.cover_art, CoverArtMode::Embedded);
        assert!(!options.true_peak);
        assert!(!resolved.batch_options().true_peak);
    }

    #[test]
    fn true_peak_option_reaches_single_and_batch_conversion() {
        let settings = GuiSettings {
            true_peak: true,
            ..GuiSettings::default()
        };
        let resolved = settings.resolve().unwrap();
        assert!(resolved.true_peak);
        assert!(resolved.convert_options().true_peak);
        assert!(resolved.batch_options().true_peak);
    }

    #[test]
    fn quality_and_custom_jobs_are_validated() {
        let ok = GuiSettings {
            quality: 6.5,
            jobs_mode: JobsModeDto::Custom,
            jobs: 3,
            ..GuiSettings::default()
        };
        let resolved = ok.resolve().unwrap();
        assert_eq!(resolved.encoding.quality, 6.5);
        assert_eq!(resolved.jobs, 3);

        assert!(
            GuiSettings {
                quality: 11.0,
                ..GuiSettings::default()
            }
            .resolve()
            .is_err()
        );
        assert!(
            GuiSettings {
                quality: f32::NAN,
                ..GuiSettings::default()
            }
            .resolve()
            .is_err()
        );
        assert!(
            GuiSettings {
                jobs_mode: JobsModeDto::Custom,
                jobs: 0,
                ..GuiSettings::default()
            }
            .resolve()
            .is_err()
        );
    }

    #[test]
    fn resample_variants_map_to_library_modes() {
        for (dto, expected) in [
            (ResampleDto::Off, ResampleMode::Off),
            (ResampleDto::Auto, ResampleMode::Auto),
            (ResampleDto::Rate32000, ResampleMode::Fixed(32_000)),
            (ResampleDto::Rate37800, ResampleMode::Fixed(37_800)),
            (ResampleDto::Rate44100, ResampleMode::Fixed(44_100)),
            (ResampleDto::Rate48000, ResampleMode::Fixed(48_000)),
        ] {
            assert_eq!(dto.to_mode(), expected);
        }
    }
}
