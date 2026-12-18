// SPDX-License-Identifier: BSD-3-Clause
// Node >= 18 ESM smoke test for the musepack-wasm build.
//
// Prerequisite: ./scripts/build-wasm.sh has produced dist/wasm/*.
// Run:          node wasm/smoke.mjs
//
// Exercises init, decoder info, decodeAll, chunked reads, seek equivalence and
// clamping, use-after-close, invalid/truncated errors, and the generic HTTP
// Range/plain-fetch helpers against a local node:http server on an ephemeral
// port.

import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { init, MusepackDecoder, decodeUrl } from './musepack.js';
import { fetchBytes, fetchPlainBytes } from './range.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');
const fixturePath = path.join(root, 'tests/fixtures/musepack/sine44-q5.mpc');
const wasmPath = path.join(root, 'dist/wasm/musepack_wasm_bg.wasm');

let passed = 0;
const failures = [];

function check(name, condition, detail = '') {
  if (condition) {
    passed += 1;
    console.log(`ok   ${name}`);
  } else {
    failures.push(name);
    console.error(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
  }
}

function throwsError(fn) {
  try {
    fn();
    return null;
  } catch (error) {
    return error;
  }
}

function bytesEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function float32Equal(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

async function main() {
  const fixture = fs.readFileSync(fixturePath);
  const bytes = new Uint8Array(fixture);
  const wasmBytes = new Uint8Array(fs.readFileSync(wasmPath));

  const wasm = await init(wasmBytes);
  check('init loads the wasm module', wasm !== undefined && wasm !== null);

  // ---- info + decodeAll ----------------------------------------------------
  const whole = new MusepackDecoder(bytes);
  const info = whole.info;
  check('info.sampleRate is 44100', info.sampleRate === 44100, String(info.sampleRate));
  check('info.channels is 2', info.channels === 2, String(info.channels));
  check('info.streamVersion is 8', info.streamVersion === 8, String(info.streamVersion));
  check('info.lengthSamples is 44100', info.lengthSamples === 44100, String(info.lengthSamples));
  check(
    'info total/beg-silence length relation',
    info.begSilence === 0 && info.totalSamples - info.begSilence === info.lengthSamples,
    JSON.stringify(info),
  );
  check(
    'info.durationSeconds is 1',
    Math.abs(info.durationSeconds - 1) < 1e-9,
    String(info.durationSeconds),
  );
  check('initial position is 0', whole.position() === 0);

  const pcm = whole.decodeAll();
  check('decodeAll returns Float32Array', pcm instanceof Float32Array);
  check('decodeAll returns 88200 samples', pcm.length === 88200, String(pcm.length));
  check('decodeAll samples are finite', pcm.every(Number.isFinite));
  check('decodeAll PCM is non-silent', pcm.some((s) => Math.abs(s) > 0.01));
  check('position after decodeAll is 44100', whole.position() === 44100, String(whole.position()));
  const eofRead = whole.readFrames(16);
  check(
    'readFrames at EOF is empty',
    eofRead instanceof Float32Array && eofRead.length === 0 && whole.position() === 44100,
    String(eofRead.length),
  );
  whole.close();

  // ---- chunked reads -------------------------------------------------------
  const chunked = new MusepackDecoder(bytes);
  const zeroRead = chunked.readFrames(0);
  check(
    'readFrames(0) is empty without advancing',
    zeroRead instanceof Float32Array && zeroRead.length === 0 && chunked.position() === 0,
  );
  const chunkSizes = [1, 37, 1152, 4096, 500];
  const chunks = [];
  let totalFrames = 0;
  let chunkIndex = 0;
  for (;;) {
    const size = chunkSizes[chunkIndex % chunkSizes.length];
    chunkIndex += 1;
    const chunk = chunked.readFrames(size);
    if (!(chunk instanceof Float32Array)) {
      check('chunked read returns Float32Array', false, String(chunk));
      break;
    }
    if (chunk.length === 0) break;
    if (chunk.length % 2 !== 0 || chunk.length > size * 2) {
      check('chunked read has valid sample count', false, `size=${size} len=${chunk.length}`);
    }
    chunks.push(chunk);
    totalFrames += chunk.length / 2;
  }
  let chunkedAll = new Float32Array(totalFrames * 2);
  let writeOffset = 0;
  for (const chunk of chunks) {
    chunkedAll.set(chunk, writeOffset);
    writeOffset += chunk.length;
  }
  check('chunked reads total 44100 frames', totalFrames === 44100, String(totalFrames));
  check('chunked reads equal decodeAll exactly', float32Equal(chunkedAll, pcm));
  check('chunked final position is 44100', chunked.position() === 44100);
  check('repeated EOF read stays empty', chunked.readFrames(8).length === 0);
  chunked.close();

  // ---- seek / clamp --------------------------------------------------------
  const seeker = new MusepackDecoder(bytes);
  const target = 22050;
  const seekPosition = seeker.seekSample(target);
  check(
    'seekSample(22050) reports position 22050',
    seekPosition === target && seeker.position() === target,
    `${seekPosition}/${seeker.position()}`,
  );
  const afterSeek = seeker.readFrames(300);
  let seekSliceEqual = afterSeek.length === 300 * 2;
  for (let i = 0; seekSliceEqual && i < afterSeek.length; i += 1) {
    if (afterSeek[i] !== pcm[target * 2 + i]) seekSliceEqual = false;
  }
  check('read after seek equals decodeAll slice', seekSliceEqual);
  check('position after seek read is 22350', seeker.position() === 22350);
  const clamped = seeker.seekSample(10_000_000);
  check(
    'seek past end clamps to EOF position',
    clamped === 44100 && seeker.position() === 44100,
    `${clamped}/${seeker.position()}`,
  );
  check('read after clamped seek is empty', seeker.readFrames(8).length === 0);
  seeker.seekSample(0);
  const fromStart = seeker.readFrames(32);
  check(
    'seek back to 0 restarts the stream',
    fromStart.length === 64 && fromStart.every((v, i) => v === pcm[i]),
  );
  seeker.close();

  // ---- close / errors ------------------------------------------------------
  const closed = new MusepackDecoder(bytes);
  closed.close();
  const closedRead = throwsError(() => closed.readFrames(1));
  check(
    'readFrames after close throws Error',
    closedRead instanceof Error && /closed/.test(closedRead.message),
    closedRead?.message,
  );
  const closedDecode = throwsError(() => closed.decodeAll());
  check('decodeAll after close throws Error', closedDecode instanceof Error);
  const closedSeek = throwsError(() => closed.seekSample(0));
  check('seekSample after close throws Error', closedSeek instanceof Error);
  const closedPosition = throwsError(() => closed.position());
  check('position after close throws Error', closedPosition instanceof Error);
  closed.close();
  check('close is idempotent', true);

  const invalid = throwsError(() => new MusepackDecoder(new Uint8Array([1, 2, 3, 4])));
  check('invalid bytes throw Error', invalid instanceof Error && invalid.message.length > 0, invalid?.message);
  const empty = throwsError(() => new MusepackDecoder(new Uint8Array()));
  check('empty bytes throw Error', empty instanceof Error);
  const truncatedHeader = throwsError(() => new MusepackDecoder(bytes.subarray(0, 32)));
  check('truncated header throws Error', truncatedHeader instanceof Error);

  let truncatedStreamError = null;
  let truncatedStream = null;
  try {
    truncatedStream = new MusepackDecoder(bytes.subarray(0, bytes.length >> 1));
    truncatedStream.decodeAll();
  } catch (error) {
    truncatedStreamError = error;
  } finally {
    try {
      truncatedStream?.close();
    } catch {
      // ignore cleanup errors
    }
  }
  check('mid-stream truncation throws Error', truncatedStreamError instanceof Error);

  const negativeMax = throwsError(() => {
    const decoder = new MusepackDecoder(bytes);
    try {
      decoder.readFrames(-1);
    } finally {
      decoder.close();
    }
  });
  check('negative maxFrames throws Error', negativeMax instanceof Error);
  const negativeSeek = throwsError(() => {
    const decoder = new MusepackDecoder(bytes);
    try {
      decoder.seekSample(-1);
    } finally {
      decoder.close();
    }
  });
  check('negative seek sample throws Error', negativeSeek instanceof Error);

  // ---- HTTP Range / plain fetch helpers against a local server ------------
  const requests = [];
  const fixtureLength = fixture.length;
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;
    const rangeHeader = req.headers.range;
    requests.push({ path: pathname, range: rangeHeader ?? null });

    if (pathname === '/missing.mpc') {
      res.writeHead(404, { 'Content-Type': 'text/plain', 'Content-Length': 9 });
      res.end('not found');
      return;
    }
    if (pathname === '/plain.mpc') {
      res.writeHead(200, {
        'Content-Type': 'audio/x-musepack',
        'Content-Length': fixtureLength,
      });
      res.end(fixture);
      return;
    }
    const isRangeEndpoint = pathname === '/sine44-q5.mpc';
    const isStarEndpoint = pathname === '/star.mpc';
    if (!isRangeEndpoint && !isStarEndpoint) {
      res.writeHead(404, { 'Content-Type': 'text/plain' });
      res.end('not found');
      return;
    }
    if (rangeHeader) {
      const match = /^bytes=(\d+)-(\d*)$/.exec(rangeHeader);
      if (match) {
        const start = Number(match[1]);
        const requestedEnd = match[2] === '' ? fixtureLength - 1 : Number(match[2]);
        if (start >= 0 && start < fixtureLength && requestedEnd >= start) {
          const end = Math.min(requestedEnd, fixtureLength - 1);
          const chunk = fixture.subarray(start, end + 1);
          res.writeHead(206, {
            'Content-Type': 'audio/x-musepack',
            'Content-Length': chunk.length,
            'Content-Range': `bytes ${start}-${end}/${isStarEndpoint ? '*' : fixtureLength}`,
          });
          res.end(chunk);
          return;
        }
      }
      res.writeHead(416);
      res.end();
      return;
    }
    res.writeHead(200, {
      'Content-Type': 'audio/x-musepack',
      'Content-Length': fixtureLength,
      'Accept-Ranges': 'bytes',
    });
    res.end(fixture);
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  const base = `http://127.0.0.1:${address.port}`;

  try {
    const chunkSize = 4096;
    const expectedRequests = Math.ceil(bytes.length / chunkSize);

    requests.length = 0;
    const viaRange = await fetchBytes(`${base}/sine44-q5.mpc`, { chunkSize });
    check('range fetch assembles exact fixture bytes', bytesEqual(viaRange, bytes));
    check(
      'range fetch used multiple 206 requests',
      requests.length === expectedRequests && requests.length > 1,
      `${requests.length} != ${expectedRequests}`,
    );
    check(
      'range fetch sent Range headers on every request',
      requests.every((r) => r.path === '/sine44-q5.mpc' && r.range !== null),
    );

    requests.length = 0;
    const viaPlainStatus = await fetchBytes(`${base}/plain.mpc`, { chunkSize });
    check('HTTP 200 Range fallback returns exact bytes', bytesEqual(viaPlainStatus, bytes));
    check(
      'HTTP 200 fallback used the single response body',
      requests.length === 1 && requests[0].path === '/plain.mpc' && requests[0].range !== null,
      JSON.stringify(requests),
    );

    requests.length = 0;
    const viaPlain = await fetchPlainBytes(`${base}/plain.mpc`);
    check('fetchPlainBytes returns exact bytes', bytesEqual(viaPlain, bytes));
    check(
      'fetchPlainBytes sends no Range header',
      requests.length === 1 && requests[0].range === null,
    );

    requests.length = 0;
    const viaStar = await fetchBytes(`${base}/star.mpc`, { chunkSize });
    check('unknown-total 206 falls back to plain fetch', bytesEqual(viaStar, bytes));
    check(
      'unknown-total fallback made a Range request then a plain GET',
      requests.length === 2 && requests[0].range !== null && requests[1].range === null,
      JSON.stringify(requests),
    );

    requests.length = 0;
    const urlDecoder = await decodeUrl(`${base}/sine44-q5.mpc`, { chunkSize });
    const urlInfo = urlDecoder.info;
    const urlPcm = urlDecoder.decodeAll();
    check(
      'decodeUrl range decoder info matches fixture',
      urlInfo.sampleRate === 44100 &&
        urlInfo.channels === 2 &&
        urlInfo.streamVersion === 8 &&
        urlInfo.lengthSamples === 44100,
    );
    check('decodeUrl range PCM equals direct decodeAll', float32Equal(urlPcm, pcm));
    check(
      'decodeUrl range used Range requests',
      requests.length === expectedRequests && requests.every((r) => r.range !== null),
    );
    urlDecoder.close();

    requests.length = 0;
    const plainDecoder = await decodeUrl(`${base}/plain.mpc`, { chunkSize });
    const plainPcm = plainDecoder.decodeAll();
    check('decodeUrl plain fallback PCM equals direct decodeAll', float32Equal(plainPcm, pcm));
    check('decodeUrl plain fallback used one request', requests.length === 1);
    plainDecoder.close();

    let missingError = null;
    try {
      await decodeUrl(`${base}/missing.mpc`);
    } catch (error) {
      missingError = error;
    }
    check(
      'decodeUrl missing resource rejects with HTTP Error',
      missingError instanceof Error && /404/.test(missingError.message),
      missingError?.message,
    );
  } finally {
    await new Promise((resolve) => {
      server.close(resolve);
      if (typeof server.closeAllConnections === 'function') {
        server.closeAllConnections();
      }
    });
  }

  if (failures.length > 0) {
    console.error(`\n${failures.length} WASM smoke check(s) failed: ${failures.join(', ')}`);
    process.exit(1);
  }
  console.log(
    `\nWASM smoke ok: ${passed}/${passed} checks passed; rate=44100 ch=2 sv=8 frames=44100 ` +
      `range=ok plain=ok`,
  );
}

main().catch((error) => {
  console.error('FAIL:', error);
  process.exit(1);
});
