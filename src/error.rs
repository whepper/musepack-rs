//! Minimal error taxonomy for the high-level decoder and APEv2 seam.
//!
//! The streaming decoder and SV8 parser report their own
//! [`MusepackError`](crate::MusepackError); this type covers the small
//! [`AudioDecoder`](crate::audio::AudioDecoder) wrapper and the best-effort
//! APEv2 reader.

use std::fmt;

/// The result type used by the high-level decoder and APEv2 APIs.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors produced by the high-level Musepack decoder seam.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Malformed content or an invalid argument.
    Invalid {
        /// What was invalid and why.
        detail: String,
    },
    /// Backing storage or transport failure.
    Io {
        /// I/O failure description.
        detail: String,
    },
    /// A well-formed but unsupported operation (for example integer PCM from
    /// a codec-native float stream).
    Unsupported {
        /// What is unsupported.
        what: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid { detail } => write!(f, "invalid: {detail}"),
            Error::Io { detail } => write!(f, "I/O failure: {detail}"),
            Error::Unsupported { what } => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for Error {}
