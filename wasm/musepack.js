// SPDX-License-Identifier: BSD-3-Clause
// Small ESM wrapper around the generated wasm-bindgen web-target bindings in
// ../dist/wasm (built by scripts/build-wasm.sh).
//
// Decoder-only Musepack SV8 WASM. The Rust decoder is synchronous over an
// owned byte slice: the complete `.mpc` bytes must be resident in WASM memory
// before decoding. `decodeUrl` therefore acquires the whole file first
// (range-assembled when supported, plain fetch fallback); there is no async
// streaming across the FFI boundary. Seeking reopens the owned bytes and
// decodes/discards frames in bounded chunks (O(n) CPU skip cost, no network).

import initWasm, { Decoder as WasmDecoder } from '../dist/wasm/musepack_wasm.js';
import { fetchBytes, fetchPlainBytes } from './range.mjs';

export { fetchBytes, fetchPlainBytes };

/**
 * Initializes the generated wasm module (pass-through to wasm-bindgen's web
 * init with a single object argument).
 *
 * Browser/worker:
 *   await init();                 // loads ../dist/wasm/musepack_wasm_bg.wasm via URL/fetch
 *   await init(wasmUrl);          // or a URL/Request/Response
 * Node >= 18 (no file:// fetch):
 *   await init(new Uint8Array(fs.readFileSync('dist/wasm/musepack_wasm_bg.wasm')));
 *
 * @param {URL|string|Request|Response|Uint8Array|WebAssembly.Module} [moduleOrPath]
 */
export async function init(moduleOrPath) {
  if (moduleOrPath === undefined) {
    return await initWasm();
  }
  return await initWasm({ module_or_path: moduleOrPath });
}

function toBytes(input) {
  if (input instanceof Uint8Array) return input;
  if (input instanceof ArrayBuffer) return new Uint8Array(input);
  if (ArrayBuffer.isView(input)) {
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  }
  throw new TypeError('expected a Uint8Array, ArrayBuffer, or ArrayBufferView');
}

/**
 * JavaScript-facing wrappers over the wasm `Decoder` class.
 *
 * Construct with complete `.mpc` bytes (the bytes are copied into WASM memory
 * once). Invalid or truncated inputs throw a JS `Error`. After `close()`,
 * decoding/seek/position calls throw.
 */
export class MusepackDecoder {
  #raw;
  #info;

  /**
   * @param {Uint8Array|ArrayBuffer|ArrayBufferView} bytes Complete `.mpc` stream bytes.
   */
  constructor(bytes) {
    this.#raw = new WasmDecoder(toBytes(bytes));
    const raw = this.#raw;
    this.#info = Object.freeze({
      sampleRate: raw.sample_rate(),
      channels: raw.channels(),
      streamVersion: raw.stream_version(),
      lengthSamples: raw.length_samples(),
      totalSamples: raw.total_samples(),
      begSilence: raw.beg_silence(),
      durationSeconds: raw.duration_seconds(),
    });
  }

  /** Frozen stream facts object: `{ sampleRate, channels, streamVersion, lengthSamples, totalSamples, begSilence, durationSeconds }`. */
  get info() {
    return this.#info;
  }

  /** Frames returned since open or the last `seekSample`. Throws after `close`. */
  position() {
    return this.#raw.position();
  }

  /**
   * Decodes up to `maxFrames` interleaved frames into a newly allocated
   * `Float32Array` (length `frames * channels`); empty at EOF. Throws after
   * `close`.
   * @param {number} maxFrames
   * @returns {Float32Array}
   */
  readFrames(maxFrames) {
    return this.#raw.read_frames(maxFrames);
  }

  /** Decodes the remaining stream into one newly allocated `Float32Array`. */
  decodeAll() {
    return this.#raw.decode_all();
  }

  /**
   * Seeks to `sample` frames from the start. Implemented by reopening the
   * owned bytes and decoding/discarding frames in bounded chunks (O(n) skip
   * cost). Samples past the end clamp to EOF. Returns the resulting position.
   * @param {number} sample
   * @returns {number}
   */
  seekSample(sample) {
    return this.#raw.seek_sample(sample);
  }

  /** Drops the inner Rust decoder (and its byte copy); later calls throw. */
  close() {
    this.#raw.close();
  }
}

/**
 * Acquires all bytes for a plain `.mpc` URL and returns an open
 * `MusepackDecoder`. This is acquire-then-decode: range requests (when the
 * server supports them) only assemble the whole resident byte buffer; the
 * Rust decoder never streams asynchronously across FFI.
 *
 * Options are forwarded to `fetchBytes` (`chunkSize`, `headers`, `signal`,
 * `fetch`); set `plain: true` to skip Range requests and use one plain GET.
 *
 * @param {string|URL|Request} url
 * @param {{
 *   plain?: boolean,
 *   chunkSize?: number,
 *   headers?: HeadersInit,
 *   signal?: AbortSignal,
 *   fetch?: typeof fetch,
 * }} [options]
 * @returns {Promise<MusepackDecoder>}
 */
export async function decodeUrl(url, options = {}) {
  const bytes =
    options.plain === true
      ? await fetchPlainBytes(url, options)
      : await fetchBytes(url, options);
  return new MusepackDecoder(bytes);
}
