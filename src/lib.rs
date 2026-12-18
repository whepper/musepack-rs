//! # musepack-rs
//!
//! Native-Rust, safe-only **Musepack SV8** decoding: container/stream-info
//! parsing, the streaming audio decoder and the trailing APEv2 tag reader.
//!
//! This crate is the BSD-3-Clause decoder half of the `musepack-rs`
//! workspace; the LGPL-2.1-or-later encoder and container tools live in
//! `crates/musepack-encoder` and `crates/musepack-tools`. It was extracted
//! from [`whepper/musicpack-core`](https://github.com/whepper/musicpack-core)
//! at commit `fec4caca7a4aabf40793fe449b16e225a484c40d`; see `README.md` for
//! provenance and scope.
//!
//! ## Modules
//!
//! | Module | Responsibility |
//! |--------|----------------|
//! | [`audio`] | PCM seam: [`AudioDecoder`](audio::AudioDecoder), [`AudioInfo`](audio::AudioInfo), [`Codec`](audio::Codec), container sniffing |
//! | [`audio::musepack::sv8`] | `MPCK` block stream, `SH`/`RG`/`EI` metadata and block offsets |
//! | [`audio::musepack::decoder`] | incremental `Read`-based SV8 audio decoder (`MpcDecoder`) |
//! | [`audio::musepack::apev2`] | narrow trailing APEv2 text-tag and front-cover reader |
//! | [`error`] | minimal error type for the high-level decoder/APEv2 seam |
//!
//! ## Design rules
//!
//! * `#![forbid(unsafe_code)]`, no FFI, no C dependencies, no `build.rs`.
//! * `std`-only and `wasm32-unknown-unknown`-clean.
//! * Streaming input: non-audio SV8 blocks are bounded by `MAX_BLOCK_BYTES`;
//!   audio (`AP`) payloads stream through a bounded `AP_CHUNK_BYTES` window.
//! * No MusicPack domain, container-format policy or storage code lives here.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod audio;
pub mod error;

pub use audio::musepack::{MpcDecoder, MusepackDecoder, MusepackError, MusepackInfo};
pub use audio::musepack::{apev2, decoder, sv8};
pub use error::{Error, Result};
