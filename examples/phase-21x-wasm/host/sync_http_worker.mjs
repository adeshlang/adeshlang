/**
 * Worker thread that performs fetch() and signals completion via SharedArrayBuffer.
 * Layout of SAB (Int32):
 *   [0] state: 0=idle/pending, 1=done, 2=error
 *   [1] http status (or 0 on error)
 *   [2] body length
 *   [3] header JSON length (bytes follow body)
 * Body bytes at offset 16; optional header JSON immediately after body.
 * Caps body at maxBody (default 8 MiB).
 * When stream=true, reads via getReader() chunk aggregation.
 */
import { parentPort, workerData } from 'worker_threads';

const { sab, stream, maxBody } = workerData;
const i32 = new Int32Array(sab);
const bytes = new Uint8Array(sab);
const MAX = typeof maxBody === 'number' ? maxBody : 8 * 1024 * 1024;
let cancelled = false;

async function readBody(res) {
  if (!stream || !res.body || typeof res.body.getReader !== 'function') {
    const ab = await res.arrayBuffer();
    return new Uint8Array(ab);
  }
  const reader = res.body.getReader();
  const chunks = [];
  let total = 0;
  while (!cancelled) {
    const { done, value } = await reader.read();
    if (done) break;
    if (!value || !value.length) continue;
    total += value.length;
    if (total > MAX) {
      try {
        await reader.cancel();
      } catch (_) {}
      throw new Error(`response body exceeds max ${MAX} bytes`);
    }
    chunks.push(value);
  }
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}

parentPort.on('message', async (msg) => {
  if (msg && msg.op === 'cancel') {
    cancelled = true;
    return;
  }
  try {
    const { url, method, headers, body } = msg;
    const init = { method: method || 'GET', headers: headers || {} };
    if (body != null && init.method !== 'GET' && init.method !== 'HEAD') init.body = body;
    const ctrl = typeof AbortController !== 'undefined' ? new AbortController() : null;
    if (ctrl) init.signal = ctrl.signal;
    const res = await fetch(url, init);
    if (cancelled) {
      if (ctrl) ctrl.abort();
      throw new Error('cancelled');
    }
    const src = await readBody(res);
    const headerObj = {};
    try {
      res.headers.forEach((v, k) => {
        headerObj[k] = v;
      });
    } catch (_) {}
    const hdrBytes = new TextEncoder().encode(JSON.stringify(headerObj));
    const maxBodySpace = Math.max(0, bytes.length - 16 - hdrBytes.length);
    const n = Math.min(src.length, maxBodySpace, MAX);
    bytes.set(src.subarray(0, n), 16);
    const hdrN = Math.min(hdrBytes.length, bytes.length - 16 - n);
    if (hdrN > 0) bytes.set(hdrBytes.subarray(0, hdrN), 16 + n);
    Atomics.store(i32, 1, res.status | 0);
    Atomics.store(i32, 2, n | 0);
    Atomics.store(i32, 3, hdrN | 0);
    Atomics.store(i32, 0, 1);
    Atomics.notify(i32, 0);
  } catch (e) {
    const msgBytes = new TextEncoder().encode(String(e && e.message ? e.message : e));
    const max = bytes.length - 16;
    const n = Math.min(msgBytes.length, max);
    bytes.set(msgBytes.subarray(0, n), 16);
    Atomics.store(i32, 1, 0);
    Atomics.store(i32, 2, n | 0);
    Atomics.store(i32, 3, 0);
    Atomics.store(i32, 0, 2);
    Atomics.notify(i32, 0);
  }
});
