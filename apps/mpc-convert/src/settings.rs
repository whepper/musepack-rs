//! UI-neutral conversion defaults, validation, and resolution shared by the
//! CLI and desktop GUI.

use std::fmt;

use crate::{CoverArtMode, DitherMode, ResampleMode};

/// Default Musepack encoder quality.
pub const DEFAULT_QUALITY: f32 = crate::DEFAULT_QUALITY;
/// Minimum accepted quality.
pub const MIN_QUALITY: f32 = crate::MIN_QUALITY;
/// Maximum accepted quality.
pub const MAX_QUALITY: f32 = crate::MAX_QUALITY;
/// Default cover-art handling.
pub const DEFAULT_COVER_ART: CoverArtMode = CoverArtMode::Embedded;
/// Default dither policy for floating-point and resampled samples.
pub const DEFAULT_DITHER: DitherMode = DitherMode::Tpdf;
/// Default resampling policy.
pub const DEFAULT_RESAMPLE: ResampleMode = ResampleMode::Auto;
/// Default for writing user metadata.
pub const DEFAULT_WRITE_TAGS: bool = true;
/// Default for descending into subdirectories in directory mode.
pub const DEFAULT_RECURSIVE: bool = true;
/// Default for treating existing destinations as skips.
pub const DEFAULT_SKIP_EXISTING: bool = false;
/// Batch output extension.
pub const OUTPUT_EXTENSION: &str = "mpc";

/// A rejected settings request with a user-facing explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(String);

impl SettingsError {
    /// User-facing explanation.
    pub fn message(&self) -> &str {
        &self.0
    }

    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SettingsError {}

/// Complete encoding request before validation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodingRequest {
    /// Musepack encoder quality (`0.0..=10.0`).
    pub quality: f32,
    /// Dither policy.
    pub dither: DitherMode,
    /// Resampling policy.
    pub resample: ResampleMode,
}

impl Default for EncodingRequest {
    fn default() -> Self {
        Self {
            quality: DEFAULT_QUALITY,
            dither: DEFAULT_DITHER,
            resample: DEFAULT_RESAMPLE,
        }
    }
}

/// Validated encoding settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedEncoding {
    /// Validated quality.
    pub quality: f32,
    /// Dither policy.
    pub dither: DitherMode,
    /// Resampling policy.
    pub resample: ResampleMode,
}

/// Validate a Musepack encoder quality.
pub fn validate_quality(quality: f32) -> Result<(), SettingsError> {
    if !quality.is_finite() || !(MIN_QUALITY..=MAX_QUALITY).contains(&quality) {
        return Err(SettingsError::new(format!(
            "invalid quality: {quality} (expected a finite number in {MIN_QUALITY}..={MAX_QUALITY})"
        )));
    }
    Ok(())
}

/// Validate an explicit worker count.
pub fn validate_jobs(jobs: usize) -> Result<(), SettingsError> {
    if jobs == 0 {
        return Err(SettingsError::new(
            "invalid worker count: 0 (expected a positive integer)",
        ));
    }
    Ok(())
}

/// Resolve an encoding request into concrete settings.
pub fn resolve_encoding(request: EncodingRequest) -> Result<ResolvedEncoding, SettingsError> {
    validate_quality(request.quality)?;
    Ok(ResolvedEncoding {
        quality: request.quality,
        dither: request.dither,
        resample: request.resample,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_quality5_tpdf_auto() {
        let resolved = resolve_encoding(EncodingRequest::default()).unwrap();
        assert_eq!(resolved.quality, 5.0);
        assert_eq!(resolved.dither, DitherMode::Tpdf);
        assert_eq!(resolved.resample, ResampleMode::Auto);
    }

    #[test]
    fn quality_range_is_enforced() {
        assert!(validate_quality(0.0).is_ok());
        assert!(validate_quality(5.0).is_ok());
        assert!(validate_quality(10.0).is_ok());
        assert!(validate_quality(-0.1).is_err());
        assert!(validate_quality(10.1).is_err());
        assert!(validate_quality(f32::NAN).is_err());
        assert!(validate_quality(f32::INFINITY).is_err());
    }

    #[test]
    fn jobs_must_be_positive() {
        assert!(validate_jobs(1).is_ok());
        assert!(validate_jobs(0).is_err());
    }
}
