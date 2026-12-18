// SPDX-License-Identifier: BSD-3-Clause
// Generic plain-file HTTP byte acquisition helpers for the Musepack WASM
// decoder. No container/member ("MPAK") semantics live here: these helpers
// fetch a single whole `.mpc` resource.
//
// The Rust decoder is synchronous over an owned byte slice, so acquisition is
// acquire-then-decode: every byte is assembled in JS memory before the decoder
// is constructed. There is no async streaming across the wasm-bindgen FFI.

const DEFAULT_CHUNK_SIZE = 1 << 20;

function resolveFetch(options) {
  const fetchImpl = options.fetch ?? globalThis.fetch;
  if (typeof fetchImpl !== 'function') {
    throw new Error('no fetch implementation available; pass options.fetch');
  }
  return fetchImpl;
}

function makeHeaders(base) {
  return base === undefined ? new Headers() : new Headers(base);
}

function chunkSizeOf(options) {
  const chunkSize = options.chunkSize ?? DEFAULT_CHUNK_SIZE;
  if (!Number.isSafeInteger(chunkSize) || chunkSize <= 0) {
    throw new Error(`chunkSize must be a positive integer, got ${chunkSize}`);
  }
  return chunkSize;
}

function parseContentRange(value) {
  if (typeof value !== 'string') return null;
  const match = /^bytes\s+(\d+)-(\d+)\/(\d+|\*)$/i.exec(value.trim());
  if (!match) return null;
  const start = Number(match[1]);
  const end = Number(match[2]);
  const total = match[3] === '*' ? null : Number(match[3]);
  if (
    !Number.isSafeInteger(start) ||
    !Number.isSafeInteger(end) ||
    end < start ||
    (total !== null && (!Number.isSafeInteger(total) || total < 0))
  ) {
    return null;
  }
  return { start, end, total };
}

async function cancelBody(response) {
  try {
    if (response.body && typeof response.body.cancel === 'function') {
      await response.body.cancel();
    }
  } catch {
    // Body cancellation is best-effort; the fallback fetch does not need it.
  }
}

function httpError(url, response) {
  const statusText = response.statusText ? ` ${response.statusText}` : '';
  return new Error(`fetch ${url} failed: HTTP ${response.status}${statusText}`.trim());
}

/**
 * Fetches a resource with a plain GET and returns all bytes as a Uint8Array.
 *
 * @param {string|URL|Request} url
 * @param {{ fetch?: typeof fetch, headers?: HeadersInit, signal?: AbortSignal }} [options]
 * @returns {Promise<Uint8Array>}
 */
export async function fetchPlainBytes(url, options = {}) {
  const fetchImpl = resolveFetch(options);
  const response = await fetchImpl(url, {
    headers: options.headers === undefined ? undefined : makeHeaders(options.headers),
    signal: options.signal,
  });
  if (!response.ok) {
    await cancelBody(response);
    throw httpError(url, response);
  }
  return new Uint8Array(await response.arrayBuffer());
}

/**
 * Acquires all bytes of a plain file, preferring HTTP Range requests when the
 * server advertises a total length via a 206 `Content-Range` response.
 *
 * The first request asks for `bytes=0-(chunkSize-1)`:
 * - `206` with a usable `Content-Range` total: remaining chunks are fetched
 *   with `Range` and assembled into one `Uint8Array` of that total length.
 * - `200`: the server ignored `Range`; that full response body is used.
 * - `206` without a usable total (`*`/missing/malformed `Content-Range`), or
 *   a range-related rejection (`400`/`405`/`416`): falls back to one plain GET.
 * - Other non-OK statuses throw an `Error`.
 *
 * This is a small generic plain-file helper adapted from the legacy synchronous
 * in-memory range-reader contract; it is not an async streaming decoder.
 *
 * @param {string|URL|Request} url
 * @param {{
 *   fetch?: typeof fetch,
 *   headers?: HeadersInit,
 *   signal?: AbortSignal,
 *   chunkSize?: number,
 * }} [options]
 * @returns {Promise<Uint8Array>}
 */
export async function fetchBytes(url, options = {}) {
  const fetchImpl = resolveFetch(options);
  const chunkSize = chunkSizeOf(options);
  const baseHeaders = options.headers;
  const signal = options.signal;

  const rangeHeaders = makeHeaders(baseHeaders);
  rangeHeaders.set('Range', `bytes=0-${chunkSize - 1}`);
  const first = await fetchImpl(url, { headers: rangeHeaders, signal });

  if (first.status === 200) {
    return new Uint8Array(await first.arrayBuffer());
  }

  if (first.status === 206) {
    const contentRange = parseContentRange(first.headers.get('Content-Range'));
    if (
      !contentRange ||
      contentRange.start !== 0 ||
      contentRange.total === null ||
      contentRange.total === 0 ||
      contentRange.end >= contentRange.total
    ) {
      await cancelBody(first);
      return await fetchPlainBytes(url, options);
    }

    const total = contentRange.total;
    const firstChunk = new Uint8Array(await first.arrayBuffer());
    if (firstChunk.length !== contentRange.end - contentRange.start + 1) {
      return await fetchPlainBytes(url, options);
    }
    const out = new Uint8Array(total);
    out.set(firstChunk, 0);
    let offset = firstChunk.length;

    while (offset < total) {
      const end = Math.min(offset + chunkSize - 1, total - 1);
      const headers = makeHeaders(baseHeaders);
      headers.set('Range', `bytes=${offset}-${end}`);
      const response = await fetchImpl(url, { headers, signal });

      if (response.status === 200) {
        // The server stopped honoring Range part-way through: use its full body.
        return new Uint8Array(await response.arrayBuffer());
      }
      if (response.status !== 206) {
        await cancelBody(response);
        if (response.status === 400 || response.status === 405 || response.status === 416) {
          return await fetchPlainBytes(url, options);
        }
        throw httpError(url, response);
      }

      const range = parseContentRange(response.headers.get('Content-Range'));
      if (
        !range ||
        range.start !== offset ||
        range.end !== end ||
        range.total !== total
      ) {
        await cancelBody(response);
        return await fetchPlainBytes(url, options);
      }
      const chunk = new Uint8Array(await response.arrayBuffer());
      if (chunk.length !== end - offset + 1) {
        return await fetchPlainBytes(url, options);
      }
      out.set(chunk, offset);
      offset += chunk.length;
    }
    return out;
  }

  await cancelBody(first);
  if (first.status === 400 || first.status === 405 || first.status === 416) {
    return await fetchPlainBytes(url, options);
  }
  if (!first.ok) {
    throw httpError(url, first);
  }
  return new Uint8Array(await first.arrayBuffer());
}
