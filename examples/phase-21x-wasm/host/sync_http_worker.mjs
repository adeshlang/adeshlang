/**
 * Worker thread that performs fetch() and signals completion via SharedArrayBuffer.
 * Layout of SAB (Int32):
 *   [0] state: 0=idle/pending, 1=done, 2=error
 *   [1] http status (or 0 on error)
 *   [2] body length
 *   [3] unused
 * Body bytes follow at byte offset 16 (up to sab.byteLength - 16).
 */
import { parentPort, workerData } from 'worker_threads';

const { sab } = workerData;
const i32 = new Int32Array(sab);
const bytes = new Uint8Array(sab);

parentPort.on('message', async (msg) => {
  try {
    const { url, method, headers, body } = msg;
    const init = { method: method || 'GET', headers: headers || {} };
    if (body != null && init.method !== 'GET' && init.method !== 'HEAD') init.body = body;
    const res = await fetch(url, init);
    const ab = await res.arrayBuffer();
    const src = new Uint8Array(ab);
    const max = bytes.length - 16;
    const n = Math.min(src.length, max);
    bytes.set(src.subarray(0, n), 16);
    Atomics.store(i32, 1, res.status | 0);
    Atomics.store(i32, 2, n | 0);
    Atomics.store(i32, 0, 1);
    Atomics.notify(i32, 0);
  } catch (e) {
    const msgBytes = new TextEncoder().encode(String(e && e.message ? e.message : e));
    const max = bytes.length - 16;
    const n = Math.min(msgBytes.length, max);
    bytes.set(msgBytes.subarray(0, n), 16);
    Atomics.store(i32, 1, 0);
    Atomics.store(i32, 2, n | 0);
    Atomics.store(i32, 0, 2);
    Atomics.notify(i32, 0);
  }
});
