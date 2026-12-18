//! Minimal audio decoding seam: PCM contract and decoder abstraction.
//!
//! This is the small subset of `musicpack-core`'s audio module needed by the
//! Musepack decoder. It keeps the caller-owned-buffer PCM contract and the
//! [`AudioDecoder`] trait shape without bringing WAV, FLAC, loudness or
//! waveform code.
//!
//! # PCM contract
//!
//! Decoders write into **caller-owned** slices; the core allocates nothing
//! from an untrusted audio length.
//!
//! - [`AudioDecoder::read_f32`] produces interleaved IEEE-754 `f32`.
//! - [`AudioDecoder::read_s32`] would produce interleaved left-aligned 32-bit
//!   integer PCM; Musepack is codec-native float, so its implementation
//!   returns [`Error::Unsupported`].
//! - Both methods return the number of **frames** (not samples) written.
//!   `Ok(0)` means clean end of stream; a short read is a success, and only a
//!   source or malformed-stream failure is an [`Error`].

use std::io::{Cursor, Read};

use crate::{Error, Result};

pub mod musepack;

/// Maximum channel count the decoder seam accepts.
pub const MAX_CHANNELS: u8 = 8;

/// The container/codec a decoder reads.
///
/// The enum is `#[non_exhaustive]` so adding codecs is not a breaking change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Codec {
    /// Musepack SV8 (`bits_per_sample == 0`, codec-native float).
    Musepack,
}

/// Stream properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInfo {
    /// Sample rate in Hz (never zero for an accepted stream).
    pub sample_rate: u32,
    /// Channel count, 1..=8.
    pub channels: u8,
    /// Bits per sample. Zero is reserved for codec-native float formats
    /// (Musepack).
    pub bits_per_sample: u8,
    /// Declared total sample-frames, or `None` when unknown.
    pub total_frames: Option<u64>,
    /// The codec this stream was opened as.
    pub codec: Codec,
    /// `true` for codec-native float streams.
    pub is_float: bool,
}

/// A decoding session over an owned byte stream.
///
/// Implementors own their source reader; callers drive decoding by repeatedly
/// handing in a buffer until `Ok(0)`.
pub trait AudioDecoder {
    /// Returns the stream's format facts.
    fn info(&self) -> &AudioInfo;

    /// Decodes up to `interleaved.len() / channels` frames of interleaved
    /// `f32` PCM.
    ///
    /// `interleaved.len()` must be a multiple of the channel count. Returns
    /// the number of frames written; `Ok(0)` is clean end of stream.
    fn read_f32(&mut self, interleaved: &mut [f32]) -> Result<usize>;

    /// Decodes up to `interleaved.len() / channels` frames of interleaved
    /// **left-aligned** 32-bit integer PCM.
    ///
    /// Returns [`Error::Unsupported`] (with no frames produced) for sources
    /// that have no integer representation.
    fn read_s32(&mut self, interleaved: &mut [i32]) -> Result<usize>;
}

/// Opens an audio source by sniffing its magic bytes.
///
/// `MPCK` selects the Musepack SV8 reader. Any other content is
/// [`Error::Invalid`].
pub fn open(mut source: Box<dyn Read>) -> Result<Box<dyn AudioDecoder>> {
    let mut magic = [0u8; 4];
    if read_full(&mut *source, &mut magic)? != 4 {
        return Err(invalid(
            "audio stream shorter than a 4-byte container magic",
        ));
    }
    // Replay the sniffed bytes to the decoder: `Cursor::chain` keeps the
    // stream positioned at byte zero without seeking or buffering it whole.
    let prefixed: Box<dyn Read> = Box::new(Cursor::new(magic).chain(source));
    match &magic {
        b"MPCK" => Ok(Box::new(musepack::MusepackDecoder::new(prefixed)?)),
        _ => Err(invalid(
            "unrecognized audio container (expected Musepack SV8)",
        )),
    }
}

/// Reads until `buf` is full or the source reaches EOF.
pub(crate) fn read_full(reader: &mut dyn Read, buf: &mut [u8]) -> Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Error::Io {
                    detail: e.to_string(),
                });
            }
        }
    }
    Ok(total)
}

/// Builds an [`Error::Invalid`] with a fixed message.
#[inline]
pub(crate) fn invalid(detail: &str) -> Error {
    Error::Invalid {
        detail: detail.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_rejects_short_and_unknown_magic() {
        let short = open(Box::new(Cursor::new(b"RIF".to_vec())));
        assert!(matches!(short, Err(Error::Invalid { .. })));
        let unknown = open(Box::new(Cursor::new(b"\x00\x01\x02\x03rest".to_vec())));
        assert!(matches!(unknown, Err(Error::Invalid { .. })));
    }
}
