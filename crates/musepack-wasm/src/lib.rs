//! `musepack-wasm`: thin `wasm-bindgen` bindings over the native-Rust
//! [`musepack_rs`] Musepack SV8 decoder.
//!
//! The plain-Rust ownership, seek and error logic lives in [`core_impl`] and
//! is unit-tested natively. The `#[wasm_bindgen]` surface in [`wasm`] is a
//! thin conversion layer (`Uint8Array`/`&[u8]` input, `Float32Array` output,
//! JS `Error` mapping).
//!
//! This crate is decoder-only and byte-backed: the whole `.mpc` input must be
//! resident in memory before decoding. There is no async streaming across
//! the FFI boundary, and seeking reopens the owned bytes and decodes/discards
//! frames in bounded chunks (O(n) in the skipped sample count).
//!
//! Encoder and container tools are library-only and are not exposed here.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// Plain-Rust logic behind the wasm bindings (natively testable).
pub mod core_impl {
    use std::io::Cursor;

    use musepack_rs::{MpcDecoder, MusepackInfo};

    /// Frames decoded per chunk by [`Decoder::decode_all`].
    pub const DECODE_CHUNK_FRAMES: usize = 4096;
    /// Frames decoded per discard chunk by [`Decoder::seek_sample`].
    pub const SEEK_CHUNK_FRAMES: usize = 4096;

    /// An owned-bytes Musepack SV8 decoder session.
    ///
    /// The input bytes are copied at open so that [`Self::seek_sample`] can
    /// reopen a fresh [`MpcDecoder`] over the same stream without keeping a
    /// seekable native decoder. All methods are synchronous.
    pub struct Decoder {
        bytes: Vec<u8>,
        info: MusepackInfo,
        decoder: Option<MpcDecoder>,
        position: u64,
    }

    impl Decoder {
        /// Copies `bytes` and opens a Musepack SV8 decoder over them.
        ///
        /// Invalid or truncated headers return a descriptive error string.
        pub fn open(bytes: &[u8]) -> Result<Self, String> {
            let owned = bytes.to_vec();
            let decoder = Self::open_decoder(&owned)?;
            let info = decoder.info().clone();
            Ok(Self {
                bytes: owned,
                info,
                decoder: Some(decoder),
                position: 0,
            })
        }

        fn open_decoder(bytes: &[u8]) -> Result<MpcDecoder, String> {
            MpcDecoder::from_reader(Box::new(Cursor::new(bytes.to_vec())))
                .map_err(|e| format!("failed to open Musepack SV8 stream: {e}"))
        }

        fn active(&self) -> Result<&MpcDecoder, String> {
            self.decoder
                .as_ref()
                .ok_or_else(|| "decoder is closed".to_string())
        }

        fn active_mut(&mut self) -> Result<&mut MpcDecoder, String> {
            self.decoder
                .as_mut()
                .ok_or_else(|| "decoder is closed".to_string())
        }

        /// The parsed SV8 stream facts; errors after [`Self::close`].
        pub fn info(&self) -> Result<&MusepackInfo, String> {
            self.active()?;
            Ok(&self.info)
        }

        /// Sample rate in Hz.
        pub fn sample_rate(&self) -> Result<u32, String> {
            Ok(self.info()?.sample_rate)
        }

        /// Channel count (1 or 2 for Musepack SV8).
        pub fn channels(&self) -> Result<u8, String> {
            Ok(self.info()?.channels)
        }

        /// SV8 stream version (8 for this decoder).
        pub fn stream_version(&self) -> Result<u8, String> {
            Ok(self.info()?.stream_version)
        }

        /// Playable sample-frames (`samples - beg_silence`).
        pub fn length_samples(&self) -> Result<u64, String> {
            Ok(self.info()?.length_samples())
        }

        /// Declared total sample-frames including decoder delay/beg silence.
        pub fn total_samples(&self) -> Result<u64, String> {
            Ok(self.info()?.samples)
        }

        /// Leading sample-frames discarded as `beg_silence`.
        pub fn beg_silence(&self) -> Result<u64, String> {
            Ok(self.info()?.beg_silence)
        }

        /// Playable duration in seconds.
        pub fn duration_seconds(&self) -> Result<f64, String> {
            Ok(self.info()?.length_seconds())
        }

        /// Frames returned since open or the last [`Self::seek_sample`].
        pub fn position(&self) -> Result<u64, String> {
            self.active()?;
            Ok(self.position)
        }

        /// Decodes up to `max_frames` interleaved `f32` sample-frames.
        ///
        /// Returns a newly allocated `Vec<f32>` of length
        /// `frames_written * channels`; an empty vector means end of stream
        /// (or `max_frames == 0`). Allocation is fallible via `try_reserve`
        /// so an absurd request errors instead of aborting.
        pub fn read_frames(&mut self, max_frames: usize) -> Result<Vec<f32>, String> {
            if self.decoder.is_none() {
                return Err("decoder is closed".to_string());
            }
            if max_frames == 0 {
                return Ok(Vec::new());
            }
            let channels = self.info.channels as usize;
            let samples = max_frames
                .checked_mul(channels)
                .ok_or_else(|| "frame count overflows the sample buffer".to_string())?;
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(samples)
                .map_err(|_| format!("cannot allocate {samples} samples"))?;
            pcm.resize(samples, 0.0);
            let frames = self
                .active_mut()?
                .read_f32(&mut pcm)
                .map_err(|e| format!("decode failed: {e}"))?;
            pcm.truncate(frames * channels);
            self.position += frames as u64;
            Ok(pcm)
        }

        /// Decodes the rest of the stream into one interleaved `Vec<f32>`.
        ///
        /// Convenience over bounded [`Self::read_frames`] calls.
        pub fn decode_all(&mut self) -> Result<Vec<f32>, String> {
            self.active()?;
            let mut all = Vec::new();
            loop {
                let chunk = self.read_frames(DECODE_CHUNK_FRAMES)?;
                if chunk.is_empty() {
                    break;
                }
                all.try_reserve(chunk.len())
                    .map_err(|_| "cannot allocate decoded PCM buffer".to_string())?;
                all.extend_from_slice(&chunk);
            }
            Ok(all)
        }

        /// Seeks to `sample` frames from the start of the stream.
        ///
        /// There is no native seek: this reopens a fresh decoder over the
        /// owned input bytes and decodes/discards frames in
        /// [`SEEK_CHUNK_FRAMES`] chunks, then reports the resulting position.
        /// Samples at or beyond the end clamp to EOF (position equals the
        /// playable length) like the legacy C API. Cost is O(n) decoding work
        /// in the skipped frames; no network I/O occurs because the bytes are
        /// already resident.
        pub fn seek_sample(&mut self, sample: u64) -> Result<u64, String> {
            if self.decoder.is_none() {
                return Err("decoder is closed".to_string());
            }
            let decoder = Self::open_decoder(&self.bytes)?;
            self.decoder = Some(decoder);
            self.position = 0;

            let channels = self.info.channels as usize;
            let chunk_frames = SEEK_CHUNK_FRAMES;
            let mut buffer = vec![0.0f32; chunk_frames * channels];
            let mut skipped = 0u64;
            while skipped < sample {
                let want_frames = (sample - skipped).min(chunk_frames as u64) as usize;
                let want_samples = want_frames * channels;
                let frames = self
                    .active_mut()?
                    .read_f32(&mut buffer[..want_samples])
                    .map_err(|e| format!("seek decode failed: {e}"))?;
                if frames == 0 {
                    break;
                }
                skipped += frames as u64;
                self.position += frames as u64;
            }
            Ok(self.position)
        }

        /// Drops the inner decoder and releases the owned input bytes.
        ///
        /// Idempotent; every other method errors afterwards.
        pub fn close(&mut self) {
            self.decoder = None;
            self.bytes = Vec::new();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn fixture() -> Vec<u8> {
            let path = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/musepack/sine44-q5.mpc"
            );
            std::fs::read(path).expect("sine44-q5.mpc fixture")
        }

        #[test]
        fn info_reports_stream_facts() {
            let decoder = Decoder::open(&fixture()).expect("open fixture");
            assert_eq!(decoder.sample_rate().unwrap(), 44_100);
            assert_eq!(decoder.channels().unwrap(), 2);
            assert_eq!(decoder.stream_version().unwrap(), 8);
            assert_eq!(decoder.length_samples().unwrap(), 44_100);
            let total = decoder.total_samples().unwrap();
            let beg_silence = decoder.beg_silence().unwrap();
            assert_eq!(beg_silence, 0);
            assert_eq!(total, 44_100);
            assert_eq!(total - beg_silence, 44_100);
            assert_eq!(decoder.duration_seconds().unwrap(), 1.0);
            assert_eq!(decoder.position().unwrap(), 0);
            assert_eq!(decoder.info().unwrap().channels, 2);
        }

        #[test]
        fn chunked_reads_match_decode_all() {
            let bytes = fixture();

            let mut whole_decoder = Decoder::open(&bytes).unwrap();
            let whole = whole_decoder.decode_all().unwrap();
            assert_eq!(whole.len(), 44_100 * 2);
            assert!(whole.iter().all(|s| s.is_finite()));
            assert!(whole.iter().any(|s| s.abs() > 0.01));
            assert_eq!(whole_decoder.position().unwrap(), 44_100);
            assert!(whole_decoder.read_frames(16).unwrap().is_empty());
            assert_eq!(whole_decoder.position().unwrap(), 44_100);

            let mut chunked_decoder = Decoder::open(&bytes).unwrap();
            // A zero-frame read succeeds without consuming anything.
            assert!(chunked_decoder.read_frames(0).unwrap().is_empty());
            assert_eq!(chunked_decoder.position().unwrap(), 0);

            let chunk_sizes = [1usize, 37, 1152, 4096, 500];
            let mut collected = Vec::new();
            let mut total_frames = 0usize;
            let mut idx = 0usize;
            loop {
                let frames = chunk_sizes[idx % chunk_sizes.len()];
                idx += 1;
                let pcm = chunked_decoder.read_frames(frames).unwrap();
                if pcm.is_empty() {
                    break;
                }
                assert_eq!(pcm.len() % 2, 0);
                let got_frames = pcm.len() / 2;
                assert!(got_frames <= frames);
                total_frames += got_frames;
                assert_eq!(chunked_decoder.position().unwrap(), total_frames as u64);
                collected.extend_from_slice(&pcm);
            }
            assert_eq!(total_frames, 44_100);
            assert_eq!(collected, whole);
            assert_eq!(chunked_decoder.position().unwrap(), 44_100);
            // Repeated reads at EOF stay empty.
            assert!(chunked_decoder.read_frames(1152).unwrap().is_empty());
            assert_eq!(chunked_decoder.position().unwrap(), 44_100);
        }

        #[test]
        fn seek_skips_match_decode_all_slice_and_clamp_past_end() {
            let bytes = fixture();
            let reference = Decoder::open(&bytes).unwrap().decode_all().unwrap();
            let channels = 2usize;

            let mut decoder = Decoder::open(&bytes).unwrap();
            let target = 22_050u64;
            assert_eq!(decoder.seek_sample(target).unwrap(), target);
            assert_eq!(decoder.position().unwrap(), target);
            let partial = decoder.read_frames(300).unwrap();
            let start = target as usize * channels;
            assert_eq!(partial, reference[start..start + 300 * channels].to_vec());
            assert_eq!(decoder.position().unwrap(), target + 300);

            // Backward seek reopens from the owned bytes.
            assert_eq!(decoder.seek_sample(1_000).unwrap(), 1_000);
            let partial = decoder.read_frames(17).unwrap();
            assert_eq!(
                partial,
                reference[1_000 * channels..(1_000 + 17) * channels]
            );

            // Seek to zero matches the start of decode_all.
            assert_eq!(decoder.seek_sample(0).unwrap(), 0);
            let partial = decoder.read_frames(64).unwrap();
            assert_eq!(partial, reference[..64 * channels]);

            // Seeking past the end clamps to EOF.
            let length = decoder.length_samples().unwrap();
            assert_eq!(decoder.seek_sample(10_000_000).unwrap(), length);
            assert_eq!(decoder.position().unwrap(), length);
            assert!(decoder.read_frames(8).unwrap().is_empty());
            assert_eq!(decoder.seek_sample(length).unwrap(), length);
            assert!(decoder.read_frames(1).unwrap().is_empty());
            assert_eq!(decoder.seek_sample(0).unwrap(), 0);
            assert_eq!(decoder.read_frames(4).unwrap().len(), 4 * channels);

            assert_eq!(reference.len(), 44_100 * channels);
        }

        #[test]
        fn invalid_and_truncated_inputs_error() {
            assert!(Decoder::open(&[]).is_err());
            assert!(Decoder::open(b"not a musepack stream").is_err());
            assert!(Decoder::open(b"MPCK").is_err());
            let mut junk = b"MPCK".to_vec();
            junk.extend_from_slice(&[0xff; 64]);
            assert!(Decoder::open(&junk).is_err());

            let full = fixture();
            let header_truncated = &full[..32];
            assert!(Decoder::open(header_truncated).is_err());

            // Truncating mid-stream after the header opens, then fails cleanly
            // while decoding instead of panicking or silently succeeding.
            let mid = &full[..full.len() / 2];
            let mut decoder = Decoder::open(mid).expect("header intact");
            assert!(
                decoder.decode_all().is_err(),
                "mid-stream truncation must surface as an error"
            );
        }

        #[test]
        fn use_after_close_errors() {
            let mut decoder = Decoder::open(&fixture()).unwrap();
            assert_eq!(decoder.read_frames(10).unwrap().len(), 20);
            decoder.close();
            assert!(decoder.read_frames(1).is_err());
            assert!(decoder.decode_all().is_err());
            assert!(decoder.seek_sample(0).is_err());
            assert!(decoder.position().is_err());
            assert!(decoder.info().is_err());
            assert!(decoder.sample_rate().is_err());
            assert!(decoder.channels().is_err());
            assert!(decoder.stream_version().is_err());
            assert!(decoder.length_samples().is_err());
            assert!(decoder.total_samples().is_err());
            assert!(decoder.beg_silence().is_err());
            assert!(decoder.duration_seconds().is_err());
            // Closing twice is harmless.
            decoder.close();
        }
    }
}

// ---- wasm-bindgen surface (thin conversions only) -------------------------

#[cfg(target_arch = "wasm32")]
mod wasm {
    use js_sys::{Error, Float32Array};
    use wasm_bindgen::JsValue;
    use wasm_bindgen::prelude::*;

    use super::core_impl;

    fn err(message: impl Into<String>) -> JsValue {
        Error::new(&message.into()).into()
    }

    fn frame_count(value: f64) -> Result<usize, String> {
        if !value.is_finite() || value < 0.0 {
            return Err("maxFrames must be a finite non-negative number".to_string());
        }
        let frames = value.trunc();
        if frames > usize::MAX as f64 {
            return Err("maxFrames is too large".to_string());
        }
        Ok(frames as usize)
    }

    fn sample_index(value: f64) -> Result<u64, String> {
        if !value.is_finite() || value < 0.0 {
            return Err("sample must be a finite non-negative number".to_string());
        }
        let sample = value.trunc();
        if sample > u64::MAX as f64 {
            return Err("sample is too large".to_string());
        }
        Ok(sample as u64)
    }

    /// A synchronous, byte-backed Musepack SV8 decoder over owned bytes.
    ///
    /// Constructed from a `Uint8Array` (all bytes are copied into WASM linear
    /// memory once). PCM is returned as newly allocated `Float32Array`s.
    #[wasm_bindgen]
    pub struct Decoder {
        inner: core_impl::Decoder,
    }

    #[wasm_bindgen]
    impl Decoder {
        /// Opens a decoder over complete `.mpc` stream bytes.
        #[wasm_bindgen(constructor)]
        pub fn new(bytes: &[u8]) -> Result<Decoder, JsValue> {
            core_impl::Decoder::open(bytes)
                .map(|inner| Decoder { inner })
                .map_err(err)
        }

        /// Sample rate in Hz.
        pub fn sample_rate(&self) -> Result<u32, JsValue> {
            self.inner.sample_rate().map_err(err)
        }

        /// Channel count.
        pub fn channels(&self) -> Result<u32, JsValue> {
            self.inner.channels().map(u32::from).map_err(err)
        }

        /// SV8 stream version.
        pub fn stream_version(&self) -> Result<u32, JsValue> {
            self.inner.stream_version().map(u32::from).map_err(err)
        }

        /// Playable sample-frames (`samples - beg_silence`).
        pub fn length_samples(&self) -> Result<f64, JsValue> {
            self.inner.length_samples().map(|v| v as f64).map_err(err)
        }

        /// Declared total sample-frames including leading silence.
        pub fn total_samples(&self) -> Result<f64, JsValue> {
            self.inner.total_samples().map(|v| v as f64).map_err(err)
        }

        /// Leading sample-frames discarded as `beg_silence`.
        pub fn beg_silence(&self) -> Result<f64, JsValue> {
            self.inner.beg_silence().map(|v| v as f64).map_err(err)
        }

        /// Playable duration in seconds.
        pub fn duration_seconds(&self) -> Result<f64, JsValue> {
            self.inner.duration_seconds().map_err(err)
        }

        /// Frames returned since open or the last [`Self::seek_sample`].
        pub fn position(&self) -> Result<f64, JsValue> {
            self.inner.position().map(|v| v as f64).map_err(err)
        }

        /// Decodes up to `max_frames` interleaved frames as a fresh
        /// `Float32Array`; empty at EOF. Frames cross as a copy out of WASM
        /// memory (no zero-copy/transfer claim).
        pub fn read_frames(&mut self, max_frames: f64) -> Result<Float32Array, JsValue> {
            let frames = frame_count(max_frames).map_err(err)?;
            let pcm = self.inner.read_frames(frames).map_err(err)?;
            Ok(Float32Array::from(&pcm[..]))
        }

        /// Decodes the remaining stream into one `Float32Array`.
        pub fn decode_all(&mut self) -> Result<Float32Array, JsValue> {
            let pcm = self.inner.decode_all().map_err(err)?;
            Ok(Float32Array::from(&pcm[..]))
        }

        /// Seeks to `sample` frames from the start, reopening from the owned
        /// bytes and decoding/discarding frames in bounded chunks (O(n) skip
        /// cost). Samples past the end clamp to EOF. Returns the resulting
        /// position.
        pub fn seek_sample(&mut self, sample: f64) -> Result<f64, JsValue> {
            let target = sample_index(sample).map_err(err)?;
            self.inner
                .seek_sample(target)
                .map(|v| v as f64)
                .map_err(err)
        }

        /// Drops the inner decoder; subsequent calls throw.
        pub fn close(&mut self) {
            self.inner.close();
        }
    }
}
