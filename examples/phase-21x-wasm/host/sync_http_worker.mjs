/**
 * Long-lived HTTP Worker: accepts many jobs via postMessage.
 * Each job supplies its own SharedArrayBuffer (`sab`) so one pooled worker
 * serves many SABs. Layout of SAB (Int32):
 *   [0] state: 0=idle/pending, 1=done, 2=error
 *   [1] http status (or 0 on error)
 *   [2] body length
 *   [3] header JSON length (bytes follow body)
 * Body bytes at offset 16; optional header JSON immediately after body.
 *
 * Control messages:
 *   { op: 'cancel' }   — abort in-flight request
 *   { op: 'shutdown' } — exit the message loop
 *
 * Networking note: Node `fetch`/`http` inside a Worker does not complete while
 * the parent is blocked in `Atomics.wait` (event-loop coupling). Real HTTP
 * uses `curl` via `spawnSync` (true OS subprocess I/O). `data:` URLs are
 * decoded in-process.
 */
import { parentPort, workerData } from 'worker_threads';
import { spawnSync } from 'child_process';
import fs from 'fs';
import os from 'os';
import path from 'path';

const defaultStream = !!(workerData && workerData.stream);
const MAX =
  typeof workerData?.maxBody === 'number' ? workerData.maxBody : 8 * 1024 * 1024;

let cancelled = false;
let shuttingDown = false;
/** @type {number | null} */
let currentPid = null;

function signalError(sab, err) {
  const i32 = new Int32Array(sab);
  const bytes = new Uint8Array(sab);
  const msgBytes = new TextEncoder().encode(String(err && err.message ? err.message : err));
  const max = bytes.length - 16;
  const n = Math.min(msgBytes.length, max);
  bytes.set(msgBytes.subarray(0, n), 16);
  Atomics.store(i32, 1, 0);
  Atomics.store(i32, 2, n | 0);
  Atomics.store(i32, 3, 0);
  Atomics.store(i32, 0, 2);
  Atomics.notify(i32, 0);
}

function decodeDataUrl(url) {
  const comma = url.indexOf(',');
  if (comma < 0) throw new Error('invalid data url');
  const meta = url.slice(5, comma); // after "data:"
  const data = url.slice(comma + 1);
  const isBase64 = /;base64/i.test(meta);
  const body = isBase64
    ? Buffer.from(data, 'base64')
    : Buffer.from(decodeURIComponent(data), 'utf8');
  return { status: 200, body, headers: { 'content-type': meta.split(';')[0] || 'text/plain' } };
}

function curlRequest({ url, method, headers, body, timeoutMs }) {
  const hdrFile = path.join(
    os.tmpdir(),
    `adesh_http_hdr_${process.pid}_${Date.now()}_${Math.random().toString(16).slice(2)}.txt`
  );
  const args = [
    '-s',
    '-S',
    '-L',
    '--http1.1',
    '--noproxy',
    '127.0.0.1,localhost,::1',
    '-X',
    method || 'GET',
    '-D',
    hdrFile,
    '-o',
    '-',
    '--max-time',
    String(Math.max(1, Math.ceil((timeoutMs || 30000) / 1000))),
  ];
  if (headers && typeof headers === 'object') {
    for (const [k, v] of Object.entries(headers)) {
      args.push('-H', `${k}: ${v}`);
    }
  }
  let bodyFile = null;
  if (body != null && method && method !== 'GET' && method !== 'HEAD') {
    bodyFile = path.join(
      os.tmpdir(),
      `adesh_http_body_${process.pid}_${Date.now()}_${Math.random().toString(16).slice(2)}.bin`
    );
    fs.writeFileSync(bodyFile, Buffer.from(String(body)));
    args.push('--data-binary', `@${bodyFile}`);
  }
  args.push(url);

  const result = spawnSync('curl', args, {
    encoding: 'buffer',
    maxBuffer: MAX + 1024 * 1024,
    timeout: (timeoutMs || 30000) + 1000,
  });
  currentPid = result.pid || null;

  try {
    if (cancelled) throw new Error('cancelled');
    if (result.error) throw result.error;
    if (result.status !== 0 && (!result.stdout || result.stdout.length === 0)) {
      const errText = (result.stderr && result.stderr.toString('utf8')) || `curl exit ${result.status}`;
      throw new Error(errText);
    }
    let status = 0;
    const headerObj = {};
    try {
      const rawHdr = fs.readFileSync(hdrFile, 'utf8');
      const blocks = rawHdr.split(/\r?\n\r?\n/).filter(Boolean);
      const last = blocks[blocks.length - 1] || '';
      const lines = last.split(/\r?\n/);
      const statusLine = lines[0] || '';
      const m = statusLine.match(/HTTP\/\S+\s+(\d+)/);
      status = m ? Number(m[1]) : 0;
      for (let i = 1; i < lines.length; i++) {
        const line = lines[i];
        const idx = line.indexOf(':');
        if (idx > 0) {
          headerObj[line.slice(0, idx).trim().toLowerCase()] = line.slice(idx + 1).trim();
        }
      }
    } catch (_) {}
    const bodyBuf = Buffer.isBuffer(result.stdout) ? result.stdout : Buffer.from(result.stdout || []);
    return { status, body: bodyBuf, headers: headerObj };
  } finally {
    currentPid = null;
    try {
      fs.unlinkSync(hdrFile);
    } catch (_) {}
    if (bodyFile) {
      try {
        fs.unlinkSync(bodyFile);
      } catch (_) {}
    }
  }
}

parentPort.on('message', async (msg) => {
  if (!msg) return;
  if (msg.op === 'shutdown') {
    shuttingDown = true;
    cancelled = true;
    if (currentPid) {
      try {
        process.kill(currentPid, 'SIGTERM');
      } catch (_) {}
    }
    try {
      parentPort.close();
    } catch (_) {}
    return;
  }
  if (msg.op === 'cancel') {
    cancelled = true;
    if (currentPid) {
      try {
        process.kill(currentPid, 'SIGTERM');
      } catch (_) {}
    }
    return;
  }
  if (shuttingDown) return;

  const sab = msg.sab;
  let i32;
  let bytes;
  try {
    i32 = new Int32Array(sab);
    bytes = new Uint8Array(sab);
  } catch (_) {
    return;
  }
  if (!sab || typeof sab.byteLength !== 'number' || sab.byteLength < 16) {
    return;
  }
  cancelled = false;
  void defaultStream;

  try {
    const { url, method, headers, body, timeoutMs } = msg;
    let res;
    if (String(url || '').startsWith('data:')) {
      res = decodeDataUrl(url);
    } else {
      res = curlRequest({
        url,
        method,
        headers,
        body,
        timeoutMs,
      });
    }
    if (cancelled) throw new Error('cancelled');
    const src = res.body instanceof Uint8Array ? res.body : Buffer.from(res.body || []);
    if (src.length > MAX) throw new Error(`response body exceeds max ${MAX} bytes`);
    const headerObj = res.headers || {};
    const hdrBytes = new TextEncoder().encode(JSON.stringify(headerObj));
    const maxBodySpace = Math.max(0, bytes.length - 16 - hdrBytes.length);
    const n = Math.min(src.length, maxBodySpace, MAX);
    bytes.set(src.subarray(0, n), 16);
    const hdrN = Math.min(hdrBytes.length, bytes.length - 16 - n);
    if (hdrN > 0) bytes.set(hdrBytes.subarray(0, hdrN), 16 + n);
    Atomics.store(i32, 1, (res.status | 0) || 0);
    Atomics.store(i32, 2, n | 0);
    Atomics.store(i32, 3, hdrN | 0);
    Atomics.store(i32, 0, 1);
    Atomics.notify(i32, 0);
  } catch (e) {
    signalError(sab, e);
  }
  // Ready for the next job — do not exit; pool reuses this worker.
});
