# musepack-rs

A standalone, native-Rust **Musepack SV8** workspace containing a safe-Rust
decoder, encoder and container tools.

There is no C, hand-written FFI, `build.rs`, `unsafe` production code, or
external codec subprocess at build or runtime. The decoder, encoder
and tools crates are `std`-only; every crate keeps hand-written code under
`#![forbid(unsafe_code)]` and is `wasm32-unknown-unknown`-clean. Only the thin
`musepack-wasm` binding crate crosses into JavaScript via
`wasm-bindgen`/`js-sys`.

## Crates

| Path | Package | License | Contents |
|---|---|---|---|
| `.` | `musepack-rs` (lib `musepack_rs`) | BSD-3-Clause | Root decoder crate: streaming SV8 audio decoder (`MpcDecoder`), `MusepackDecoder` + minimal `AudioDecoder` trait shape, SV8 container/metadata parser, APEv2 tag reader/writer |
| `crates/musepack-encoder` | `musepack-encoder` | LGPL-2.1-or-later | Safe-Rust `PCM → SV8` encoder (`MusepackEncoder`, `encode`/`encode_s32`), analysis filterbank, coding layers, scalar psychoacoustic model, SV8 block writers |
| `crates/musepack-tools` | `musepack-tools` | LGPL-2.1-or-later | `mpccut`-equivalent SV8 container surgery (`cut`) on top of the encoder's block writers and the decoder's SV8 parser |
| `crates/musepack-wasm` | `musepack-wasm` | BSD-3-Clause | Decoder-only `wasm-bindgen` bindings over root `musepack-rs` (`Decoder` class over owned bytes; info, chunked reads, reopen+skip seek) plus ESM wrapper/smoke under `wasm/` |
| `apps/mpc-convert` | `mpc-convert` | MIT OR Apache-2.0 (app), links LGPL encoder | CLI + library: FLAC/WAV/AIFF/ALAC → Musepack SV8 with APEv2 tags, cover art, ReplayGain, resampling, dithering, batch/skip/parallel conversion. Standalone workspace excluded from core workspace; see `apps/mpc-convert/README.md` |
| `apps/gui` | `mpc-convert-gui` | MIT OR Apache-2.0 (app) | Tauri v2 + React desktop GUI over `mpc-convert` (same options/defaults as the CLI). Standalone project; see `apps/gui/README.md` |

The `apps/` projects are standalone Cargo projects excluded from the core
workspace (the core crates stay `std`-only and `wasm32-unknown-unknown`-clean).
They may use the reviewed converter dependencies listed in
`apps/mpc-convert/THIRD-PARTY-NOTICES.md` and the GUI notices; they are not
published as part of the core crates.io release train.

### Applications (`apps/`)

`mpc-convert` provides the command-line converter/library and `apps/gui` the
desktop app. Both use the native Rust `musepack-encoder` and the root
`musepack-rs` APEv2 reader/writer. Multichannel input is intentionally
unsupported (mono/stereo only); M4A/ADTS output, VBR/CBR bitrate modes and iTunNORM
gapless metadata are AAC-specific and are not part of the Musepack converter.
The CLI supports `--quality 0..10` (default 5.0), `--dither`, `--resample`,
`--cover-art`, `--no-tags`, `--no-loudness`, `--dry-run`, `--skip-existing`,
`--jobs`, recursive directories and stdin/stdout piping.

```sh
cargo test --manifest-path apps/mpc-convert/Cargo.toml
cargo clippy --manifest-path apps/mpc-convert/Cargo.toml --all-targets --locked -- -D warnings

cd apps/gui
npm ci
npm test
npm run build
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib
```

### Decoder (`musepack-rs`)

```rust
use musepack_rs::{MpcDecoder, sv8};

let info = sv8::parse(&bytes)?;
let mut decoder = MpcDecoder::from_reader(Box::new(std::io::Cursor::new(bytes)))?;
let mut pcm = vec![0.0f32; 1152 * info.channels as usize];
let frames = decoder.read_f32(&mut pcm)?;
```

* `MpcDecoder::from_reader` consumes the compressed member incrementally from a
  `Box<dyn Read>`; it reads the header blocks at open and afterwards streams
  SV8 `AP` audio payloads on demand in bounded `AP_CHUNK_BYTES` (4352-byte,
  matching the reference `MAX_FRAME_SIZE`) chunks, so decoder memory is
  independent of the `AP` payload size. Non-audio/header blocks remain bounded
  by `MAX_BLOCK_BYTES` (`(65536 - 4352) - 11` = 61,173 bytes); declared `AP`
  payloads are validated against the reference `INT32_MAX / 8` bound
  (`MAX_AP_BYTES`) before any bytes are read.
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

The encoder is a safe-Rust Musepack SV8 encoder. It reproduces the frozen
reference corpus byte-for-byte: the 21 whole-encoder streams, the
44-configuration integer quality matrix (plus mono and long multi-block
cases), the fractional-quality corpus, the 11-row wide-PCM (24/32-bit)
corpus, and all committed filterbank/coding/psychoacoustic
oracles. The encoder never invokes C at build or test time.

The frozen fixtures and manifests under
`crates/musepack-encoder/tests/data/` are a **permanent compatibility
boundary**: do not edit or regenerate them to make a Rust result pass.

### Tools (`musepack-tools`)

`cut(input, start_sample, end_sample)` performs byte-preserving SV8
sample-range cutting: new `SH` counts, zeroed `RG`, verbatim `EI`/`AP` copies,
rebuilt seek table, then `ST`/`SE`. It replays the 12 committed reference
`mpccut` outputs byte-for-byte. `mpc2sv8` / SV7 decoding and the other CLIs
(`mpcgain`, `mpcchap`, file-level `mpcdec`/`mpcenc`) are not included.

### WASM bindings and JS wrapper (`musepack-wasm`)

`crates/musepack-wasm` exposes the generic root SV8 decoder over
`wasm-bindgen` (no MusicPack domain, player, MPAK or encoder/tools code). The
generated glue/wasm build output goes to gitignored `dist/wasm/` and is never
committed. Build and test with Node >= 18:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.128 --locked

./scripts/build-wasm.sh
node wasm/smoke.mjs
```

Browser/worker usage (the wrapper lives at `wasm/musepack.js`):

```js
import { init, MusepackDecoder, decodeUrl } from './wasm/musepack.js';

await init(); // browser URL/fetch; Node: await init(wasmBytes)
const decoder = await decodeUrl('/track.mpc'); // whole plain file acquired first
console.log(decoder.info); // { sampleRate, channels, streamVersion, lengthSamples, totalSamples, begSilence, durationSeconds }
const pcm = decoder.decodeAll(); // newly allocated Float32Array (interleaved f32)
const chunk = decoder.readFrames(1152); // Float32Array; empty at EOF
decoder.seekSample(44100); // returns resulting position; O(n) reopen+skip
decoder.close();

// Raw bytes: new MusepackDecoder(mpcUint8Array)
```

* `wasm/range.mjs` provides generic plain-file acquisition:
  `fetchBytes(url, { chunkSize, headers, signal, fetch })` assembles a file with
  HTTP `Range` requests when the server returns `206` and a usable
  `Content-Range` total, and falls back to a plain fetch on `200` or an unusable
  range response. `decodeUrl` uses it (or `{ plain: true }` for one plain GET).
* **Whole-buffer / acquire-then-decode:** the Rust decoder is synchronous over
  `Read`; all `.mpc` bytes must be resident in WASM memory before decoding, and
  `decodeUrl` only acquires/assembles that buffer. There is no async streaming
  across the wasm-bindgen FFI.
* **Seek is CPU O(n):** native `MpcDecoder` has no seek, so `seekSample`
  reopens a fresh decoder from the owned bytes and decodes/discards frames in
  bounded 4096-frame chunks; samples past the end clamp to EOF (position =
  playable length). No network refetch occurs.
* PCM crosses as a copied `Float32Array` (no zero-copy/transfer claim).
  Encoder and tools remain library-only; this crate is intentionally unpublished
  (`publish = false`), though it tracks the 0.2.0 workspace version.

## Licensing boundaries

* Root `musepack-rs` is **BSD-3-Clause**; see root `LICENSE`.
* `crates/musepack-wasm` is **BSD-3-Clause** (see its `LICENSE`), binding only
  the root decoder; it must not depend on the LGPL encoder/tools crates.
* `crates/musepack-encoder` and `crates/musepack-tools` are
  **LGPL-2.1-or-later**, source-derived from the LGPL-2.1-or-later Musepack
  reference encoder and `mpccut`; each crate carries its own `LICENSE`, and
  existing attribution is preserved.
* Source-derived encoder/tools logic must never be moved into the
  permissively-licensed root crate. The root decoder does not depend on the
  encoder; `musepack-tools` is the only crate that depends on both.
* This licensing treatment is the repository's chosen engineering boundary,
  not a legal conclusion. Open questions (derivative-work status, static-link
  and WASM obligations, generated-table status) remain for counsel. No
  clean-room process is claimed.

## Scope

Included: native-Rust Musepack SV8 decoding, encoding, container cutting,
decoder-only WASM bindings + ESM wrapper, and the minimum supporting APEv2/PCM
seam.

Not included:

* `.mpack`/MPAK containers, manifests, identity, validation, storage, lyrics,
  player, policy, engine/host, server, web and authoring applications. The
  WASM package is a generic decoder over plain `.mpc` bytes only.
* WAV/FLAC decoders, loudness metering, waveform accumulation and package
  tooling **in the core workspace crates** (the standalone `apps/mpc-convert`
  converter deliberately uses external decoder/loudness crates for its
  application layer, isolated from the core crates).
* Player/engine/policy bindings for package formats.

## Publishing (crates.io)

The native crates publish in **lockstep at 0.2.0**: `musepack-rs`
(BSD-3-Clause), `musepack-encoder` and `musepack-tools` (LGPL-2.1-or-later),
in dependency order `musepack-rs` → `musepack-encoder` → `musepack-tools`.
`musepack-wasm` stays `publish = false` and is intentionally unpublished at
this stage (it still tracks the 0.2.0 workspace version).

* **Why 0.2.0, not 0.1.0:** version 0.1.0 under the `musepack-rs` name was an
  earlier C-wrapper crate, now yanked and not reusable, so this workspace
  starts at 0.2.0.
* **Encoder package contents:** `musepack-encoder`'s `include` allowlist ships
  only `Cargo.toml`, `README.md`, `LICENSE` and `src/**/*.rs`; the ~9.6 MB
  frozen `tests/data/` compatibility corpus stays in the repository and is not
  in the `.crate`.
* **Trusted Publishing:** `.github/workflows/release.yml` runs only on `v*` tag
  pushes, checks that the tag equals the root `Cargo.toml` version, obtains a
  short-lived crates.io token with `rust-lang/crates-io-auth-action@v1`
  (job permissions `contents: read` + `id-token: write`), and publishes the
  three crates in dependency order. Before each publish it queries the
  crates.io API and skips any crate/version that already exists, so re-running
  a tag is idempotent. It never publishes `musepack-wasm`.
* **Trusted Publishing configuration:** owner `whepper`, repository
  `musepack-rs`, workflow `release.yml`, no environment.
* **Bootstrap and future releases:** the 0.2.0 release is bootstrapped from a
  maintainer checkout via local `cargo login` (the crates must exist before
  Trusted Publishing can be attached to this repository). For later releases,
  bump the version in all four manifests and `Cargo.lock` in lockstep, commit,
  tag the commit `vX.Y.Z`, and push the tag; the release workflow publishes.

## Build and test

```sh
cargo build --workspace --all-targets --locked
cargo test --workspace --locked
cargo test --workspace --doc --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# WASM workspace check (all crates, including the bindings crate)
cargo check --workspace --target wasm32-unknown-unknown --locked
cargo clippy --workspace --target wasm32-unknown-unknown --locked -- -D warnings

# WASM bindings build + Node smoke test (wasm-bindgen CLI 0.2.128, Node >= 18)
./scripts/build-wasm.sh
node wasm/smoke.mjs
```

`Cargo.lock` is committed for reproducible CI. The full workspace test suite
includes the frozen encoder corpus and takes noticeably longer than the
decoder/tools tests; targeted runs (`cargo test -p musepack-rs`, etc.) are fine
during iteration.

CI (`.github/workflows/ci.yml`) runs format, clippy, build, tests, doc tests,
the wasm32 check/clippy, and the pinned wasm-bindgen build + Node smoke test
(Node 22) on pushes to `main` and pull requests. The separate app workflow
(`.github/workflows/apps.yml`) tests `apps/mpc-convert` and the GUI frontend /
Tauri shell. Releases are published by `.github/workflows/release.yml` on `v*`
tag pushes (see Publishing above).
