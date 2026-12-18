# musepack-wasm

Decoder-only `wasm-bindgen` bindings over the native-Rust `musepack-rs` SV8
decoder, plus the small ESM wrapper and Node smoke test under the repository
root's `wasm/` directory.

This crate is **BSD-3-Clause** (see `LICENSE`), depends only on the root
`musepack-rs` crate, and contains no MusicPack domain, player, container
(MPAK) or encoder/tools code. The encoder and container tools remain
library-only. Hand-written Rust stays under `#![forbid(unsafe_code)]`; only the
pinned `wasm-bindgen`/`js-sys` dependencies are allowed here.

## Rust API (`crates/musepack-wasm/src/lib.rs`)

The plain-Rust logic lives in `core_impl::Decoder` and is unit-tested
natively. The `#[wasm_bindgen]` surface is a thin conversion layer exposing a
`Decoder` class when compiled for `wasm32-unknown-unknown`:

```js
const raw = new Decoder(uint8ArrayBytes); // Uint8Array; invalid/truncated throws Error
raw.sample_rate();      // Hz
raw.channels();         // 1 or 2
raw.stream_version();   // 8
raw.length_samples();   // playable frames (samples - beg_silence)
raw.total_samples();    // declared total frames
raw.beg_silence();      // leading frames discarded
raw.duration_seconds(); // playable seconds
raw.position();         // frames since open/seek (throws after close)
raw.read_frames(1152);  // newly allocated Float32Array, empty at EOF
raw.decode_all();       // newly allocated Float32Array of remaining PCM
raw.seek_sample(22050); // returns resulting position (clamped to EOF)
raw.close();            // drops inner decoder + owned bytes; later calls throw
```

* Input is copied from the JS `Uint8Array` into owned bytes and decoded through
  `MpcDecoder::from_reader` over a `Cursor<Vec<u8>>`.
* PCM is interleaved `f32` copied once out of WASM memory into a fresh
  `Float32Array` (no zero-copy/transfer claim).
* Errors map to JS `Error` instances. After `close()`, every operation
  (including info/position) throws `decoder is closed`.
* `read_frames(max_frames)` validates the frame count and uses fallible
  allocation (`try_reserve`) so an absurd request errors instead of aborting.

## JS wrapper (`wasm/musepack.js`)

```js
import { init, MusepackDecoder, decodeUrl, fetchBytes, fetchPlainBytes } from './wasm/musepack.js';

await init(); // browser URL/fetch; Node: await init(wasmBytes)
const decoder = new MusepackDecoder(mpcBytes);
decoder.info; // { sampleRate, channels, streamVersion, lengthSamples, totalSamples, begSilence, durationSeconds }
decoder.position();
const pcm = decoder.decodeAll();
const chunk = decoder.readFrames(1152);
decoder.seekSample(22050); // returns resulting position; throws after close
decoder.close();

const fromUrl = await decodeUrl('/track.mpc', { chunkSize: 1 << 20 });
```

* `init(moduleOrPath?)` is a pass-through over the generated web-target init:
  browsers/workers can call `await init()` (loads the adjacent `.wasm` via
  `import.meta.url`) or pass a URL/Request/Response; Node has no `file://`
  fetch, so pass the `.wasm` bytes (`new Uint8Array(fs.readFileSync(...))`) or a
  `WebAssembly.Module`.
* `decodeUrl(url, options)` acquires the whole plain `.mpc` file into a
  `Uint8Array` and then opens a `MusepackDecoder`. It is **acquire-then-decode**:
  the Rust decoder is synchronous over `Read`, so no async streaming can cross
  the wasm-bindgen FFI. Pass `{ plain: true }` to force a single plain GET;
  otherwise `wasm/range.mjs` sends HTTP `Range` requests and assembles the file
  when the server responds `206` with a usable `Content-Range` total. Servers
  that ignore `Range` (`200`) or return a `206` without a usable total fall back
  to a plain fetch (a `200` body is reused directly).

### Range helper (`wasm/range.mjs`)

Generic plain-file helper only (no container/member semantics):

* `fetchBytes(url, { fetch, headers, signal, chunkSize = 1 MiB })`: requests
  `bytes=0-(chunkSize-1)`; if the server returns `206` with
  `Content-Range: bytes start-end/total` it fetches the remaining chunks and
  returns one `Uint8Array(total)`. On `200`, returns that full body; on an
  unusable `206` total (e.g. `/*`) or range rejection (`400`/`405`/`416`), falls
  back to `fetchPlainBytes`. Other non-OK statuses throw an `Error`.
* `fetchPlainBytes(url, { fetch, headers, signal })`: one plain GET; throws an
  `Error` on non-2xx.

The legacy `musepack-c-rs/wasm/range_library.js` was an Emscripten synchronous
byte-import shim, not an HTTP acquire helper; this module adapts its generic
plain-file range-reader intent without any MPAK/member coupling.

## Build and test

Requires the `wasm32-unknown-unknown` target, Node >= 18 (ESM), and the exact
`wasm-bindgen` CLI matching the crate dependency (`=0.2.128`):

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.128 --locked

# Native unit tests for core logic
cargo test -p musepack-wasm

# Build generated dist/wasm/{musepack_wasm.js,musepack_wasm_bg.wasm,...}
./scripts/build-wasm.sh

# Node smoke test (decoder + local HTTP Range/plain server)
node wasm/smoke.mjs
```

`scripts/build-wasm.sh` runs:

```sh
cargo build -p musepack-wasm --target wasm32-unknown-unknown --release --locked
wasm-bindgen --target web --out-dir dist/wasm \
  target/wasm32-unknown-unknown/release/musepack_wasm.wasm
```

The script fails with an install hint if `wasm-bindgen` is missing or its
version differs from `0.2.128`. Generated `dist/` is gitignored and never
committed. The web target is used so the same generated glue can be initialized
in browsers/workers (URL/fetch default) and Node (explicit bytes/module passed
to `init`).

## Limitations

* **Whole-buffer input / acquire-then-decode.** The complete compressed `.mpc`
  must be resident in WASM memory before decoding; `decodeUrl` does not stream
  decoded PCM while downloading.
* **Seek cost is O(n).** There is no native seek in `MpcDecoder`; `seekSample`
  reopens a fresh decoder over the owned bytes and decodes/discards frames in
  bounded chunks (4096-frame default internals). Samples at or beyond the end
  clamp to EOF (position = playable length). No extra network fetch occurs.
* PCM crosses as a copied `Float32Array`; no zero-copy or buffer transfer is
  claimed.
* Decoder only: no encoder, container tools, player, AudioContext, async
  runtime, threads or MusicPack/MPAK code. Intentionally unpublished at this
  stage (`publish = false`) while tracking the 0.2.0 workspace version.
