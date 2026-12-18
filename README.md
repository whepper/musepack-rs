# musepack-rs

A standalone, native-Rust **Musepack SV8** workspace containing the safe-Rust
decoder, encoder and container tools extracted from
[`whepper/musicpack-core`](https://github.com/whepper/musicpack-core) at commit
`fec4caca7a4aabf40793fe449b16e225a484c40d`.

There is no C, FFI, `build.rs`, `unsafe` production code, or runtime
dependency on the legacy MusicPack C repository. Every crate is
`std`-only, `#![forbid(unsafe_code)]`, and `wasm32-unknown-unknown`-clean.

## Crates

| Path | Package | License | Contents |
|---|---|---|---|
| `.` | `musepack-rs` (lib `musepack_rs`) | BSD-3-Clause | Root decoder crate: streaming SV8 audio decoder (`MpcDecoder`), `MusepackDecoder` + minimal `AudioDecoder` trait shape, SV8 container/metadata parser, APEv2 tag reader |
| `crates/musepack-encoder` | `musepack-encoder` | LGPL-2.1-or-later | Safe-Rust `PCM → SV8` encoder (`MusepackEncoder`, `encode`/`encode_s32`), analysis filterbank, coding layers, scalar psychoacoustic model, SV8 block writers |
| `crates/musepack-tools` | `musepack-tools` | LGPL-2.1-or-later | `mpccut`-equivalent SV8 container surgery (`cut`) on top of the encoder's block writers and the decoder's SV8 parser |

### Decoder (`musepack-rs`)

```rust
use musepack_rs::{MpcDecoder, sv8};

let info = sv8::parse(&bytes)?;
let mut decoder = MpcDecoder::from_reader(Box::new(std::io::Cursor::new(bytes)))?;
let mut pcm = vec![0.0f32; 1152 * info.channels as usize];
let frames = decoder.read_f32(&mut pcm)?;
```

* `MpcDecoder::from_reader` consumes the compressed member incrementally from a
  `Box<dyn Read>`; it reads the header blocks at open and buffers at most one
  bounded SV8 `AP` block payload (`MAX_BLOCK_BYTES`) afterwards.
* `MpcDecoder::read_f32` writes caller-owned interleaved `f32` PCM and returns
  frames written (`Ok(0)` = clean EOF). Decoded PCM is bit-identical to the
  reference `libmpcdec` oracle across all six committed fixtures, including
  arbitrary stream chunk sizes.
* `MusepackDecoder` wraps `MpcDecoder` behind the minimal `AudioDecoder` trait
  and `audio::open` sniffs `MPCK`. Musepack is codec-native float, so integer
  PCM reads return `Error::Unsupported`.
* Output length is gapless: `samples - beg_silence` playable frames.
* `sv8` exposes `MusepackInfo`, `parse`, `audio_blocks`, `crc32` and
  `MusepackError`; `apev2` provides narrow trailing APEv2 text-tag and front
  cover-art reading.

### Encoder (`musepack-encoder`)

The encoder is the safe-Rust replacement for the legacy scalar C Musepack
encoder. It reproduces the frozen reference corpus byte-for-byte: the 21
whole-encoder streams, the 44-configuration integer quality matrix (plus mono
and long multi-block cases), the fractional-quality corpus, the 11-row
wide-PCM (24/32-bit) corpus, and all committed filterbank/coding/psychoacoustic
oracles. The encoder never invokes C at build or test time.

The frozen fixtures and manifests under
`crates/musepack-encoder/tests/data/` are a **permanent compatibility
boundary**: do not edit or regenerate them to make a Rust result pass.

### Tools (`musepack-tools`)

`cut(input, start_sample, end_sample)` performs byte-preserving SV8
sample-range cutting: new `SH` counts, zeroed `RG`, verbatim `EI`/`AP` copies,
rebuilt seek table, then `ST`/`SE`. It replays the 12 committed reference
`mpccut` outputs byte-for-byte. `mpc2sv8` / SV7 decoding and the other legacy
CLIs (`mpcgain`, `mpcchap`, file-level `mpcdec`/`mpcenc`) are intentionally not
ported.

## Provenance

* **Extraction source:** `whepper/musicpack-core` at
  `fec4caca7a4aabf40793fe449b16e225a484c40d`. The decoder was adapted from
  `src/audio/musepack/`; the encoder and tools crates came from
  `crates/musicpack-musepack-encoder/` and `crates/musicpack-mpc-tools/`.
* **Legacy C reference:** [`whepper/musicpack`](https://github.com/whepper/musicpack)
  (the immutable historical C Musepack encoder/tool sources). It is not
  vendored, built or invoked here. The legacy C `.c` oracle extractor tools
  were removed during extraction; committed test data and manifests retain
  their generation provenance.
* **Oracle fixtures:** the decoder's `tests/fixtures/musepack/*.mpc` and
  `tests/data/musepack_oracle.jsonl` are copied unchanged from
  `musicpack-core`; the encoder/tools fixtures and frozen manifests are copied
  unchanged too. The legacy repository and the upstream generation scripts are
  provenance only.

## Licensing boundaries

* Root `musepack-rs` is **BSD-3-Clause**; see root `LICENSE`.
* `crates/musepack-encoder` and `crates/musepack-tools` are
  **LGPL-2.1-or-later**, source-derived from the legacy LGPL-2.1-or-later C
  encoder and `mpccut`; each crate carries its own `LICENSE`, and existing
  attribution is preserved.
* Source-derived encoder/tools logic must never be moved into the
  permissively-licensed root crate. The root decoder does not depend on the
  encoder; `musepack-tools` is the only crate that depends on both.
* This licensing treatment is the repository's chosen engineering boundary,
  not a legal conclusion. Open questions (derivative-work status, static-link
  and WASM obligations, generated-table status) remain for counsel. No
  clean-room process is claimed.

## Scope and exclusions

In scope: native-Rust Musepack SV8 decoding, encoding, container cutting and
the minimum supporting APEv2/PCM seam.

Out of scope (left behind during extraction):

* All MusicPack domain code: `.mpack`/MPAK containers, manifests, identity,
  validation, storage, lyrics, player, policy, engine/host, server, web and
  authoring applications.
* WAV/FLAC decoders, loudness metering, waveform accumulation and package
  tooling from the old core.
* The MusicPack-coupled `musicpack-wasm` crate. The extracted crates are
  WASM-compilation-clean, but no new WASM binding/wrapper package is included
  yet (follow-up).
* Publishing, Trusted Publishing or release workflows.

## Build and test

```sh
cargo build --workspace --all-targets --locked
cargo test --workspace --locked
cargo test --workspace --doc --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# WASM compilation check (no bindings; library targets only)
cargo check --workspace --target wasm32-unknown-unknown --locked
cargo clippy --workspace --target wasm32-unknown-unknown --locked -- -D warnings
```

`Cargo.lock` is committed for reproducible CI. The full workspace test suite
includes the frozen encoder corpus and takes noticeably longer than the
decoder/tools tests; targeted runs (`cargo test -p musepack-rs`, etc.) are fine
during iteration.

CI (`.github/workflows/ci.yml`) runs format, clippy, build, tests, doc tests
and the wasm32 check on pushes to `main` and pull requests.
