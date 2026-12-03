/**
 * CommonJS wrapper around the Phase 21.x net ABI for generated loaders.
 */
'use strict';

const { Worker } = require('worker_threads');
const path = require('path');

let nextHandle = 1;
const httpHandles = new Map();
const wsHandles = new Map();

function decode(mem, ptr, len) {
  if (!len) return '';
  return new TextDecoder('utf-8').decode(new Uint8Array(mem.buffer, ptr >>> 0, len >>> 0));
}

function syncFetch(req) {
  const sab = new SharedArrayBuffer(Math.max(262144, 65536));
  const i32 = new Int32Array(sab);
  Atomics.store(i32, 0, 0);
  const worker = new Worker(path.join(__dirname, 'sync_http_worker.mjs'), {
    workerData: { sab },
  });
  worker.postMessage(req);
  const wait = Atomics.wait(i32, 0, 0, req.timeoutMs || 30000);
  worker.terminate();
  const state = Atomics.load(i32, 0);
  const status = Atomics.load(i32, 1) | 0;
  const bodyLen = Atomics.load(i32, 2) >>> 0;
  const body = new Uint8Array(sab, 16, bodyLen).slice();
  if (wait === 'timed-out' || state !== 1) {
    const errMsg = new TextDecoder().decode(body);
    throw new Error(`[WASM-NET-E004] sync fetch failed: ${errMsg || wait}`);
  }
  return { status, body };
}

function parseHeaders(headerText) {
  const headers = {};
  if (!headerText) return headers;
  for (const line of String(headerText).split(/\r?\n/)) {
    const i = line.indexOf(':');
    if (i <= 0) continue;
    const k = line.slice(0, i).trim();
    const v = line.slice(i + 1).trim();
    if (k) headers[k] = v;
  }
  return headers;
}

function createNetImports(getMemory) {
  const ensureMemory = (ptr, len) => {
    const mem = getMemory();
    const need = (ptr >>> 0) + (len >>> 0);
    if (need > mem.buffer.byteLength) {
      mem.grow(Math.ceil((need - mem.buffer.byteLength) / 65536));
    }
    return mem;
  };

  return {
    adesh_http_request: (
      methodPtr,
      methodLen,
      urlPtr,
      urlLen,
      hdrPtr,
      hdrLen,
      bodyPtr,
      bodyLen,
      timeoutMs
    ) => {
      const mem = getMemory();
      const method = decode(mem, methodPtr, methodLen) || 'GET';
      const url = decode(mem, urlPtr, urlLen);
      const headerText = decode(mem, hdrPtr, hdrLen);
      const body =
        bodyLen > 0
          ? new TextDecoder().decode(new Uint8Array(mem.buffer, bodyPtr >>> 0, bodyLen >>> 0))
          : null;
      const res = syncFetch({
        url,
        method,
        headers: parseHeaders(headerText),
        body,
        timeoutMs: timeoutMs | 0,
      });
      const h = nextHandle++;
      httpHandles.set(h, { status: res.status, headers: {}, body: res.body });
      return h | 0;
    },
    adesh_http_status: (handle) => {
      const rec = httpHandles.get(handle | 0);
      return rec ? rec.status | 0 : -1;
    },
    adesh_http_body_len: (handle) => {
      const rec = httpHandles.get(handle | 0);
      return rec ? rec.body.length | 0 : -1;
    },
    adesh_http_read_body: (handle, outPtr, outCap, offset) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      const off = offset >>> 0;
      const cap = outCap >>> 0;
      if (off >= rec.body.length) return 0;
      const n = Math.min(cap, rec.body.length - off);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(rec.body.subarray(off, off + n));
      return n | 0;
    },
    adesh_http_header_get: (handle, namePtr, nameLen, outPtr, outCap) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      const mem = getMemory();
      const name = decode(mem, namePtr, nameLen).toLowerCase();
      const val = rec.headers[name] || '';
      const bytes = new TextEncoder().encode(val);
      const n = Math.min(outCap >>> 0, bytes.length);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(bytes.subarray(0, n));
      return n | 0;
    },
    adesh_http_free: (handle) => {
      httpHandles.delete(handle | 0);
    },
    adesh_http_cancel: (handle) => {
      httpHandles.delete(handle | 0);
    },
    adesh_ws_connect: (urlPtr, urlLen) => {
      const mem = getMemory();
      const url = decode(mem, urlPtr, urlLen);
      const sab = new SharedArrayBuffer(262144);
      const i32 = new Int32Array(sab);
      Atomics.store(i32, 0, 0);
      const worker = new Worker(path.join(__dirname, 'sync_ws_worker.mjs'), {
        workerData: { sab, url },
      });
      const wait = Atomics.wait(i32, 0, 0, 30000);
      if (wait === 'timed-out' || Atomics.load(i32, 0) !== 1) {
        worker.terminate();
        throw new Error('[WASM-NET-E004] WebSocket connect failed/timed out');
      }
      const h = nextHandle++;
      wsHandles.set(h, { worker, sab, i32 });
      return h | 0;
    },
    adesh_ws_send_text: (handle, ptr, len) => {
      const rec = wsHandles.get(handle | 0);
      if (!rec) return -1;
      const text = decode(getMemory(), ptr, len);
      rec.worker.postMessage({ op: 'send', text });
      return 0;
    },
    adesh_ws_recv_text: (handle, outPtr, outCap) => {
      const rec = wsHandles.get(handle | 0);
      if (!rec) return -1;
      Atomics.store(rec.i32, 0, 0);
      rec.worker.postMessage({ op: 'recv' });
      const wait = Atomics.wait(rec.i32, 0, 0, 30000);
      if (wait === 'timed-out' || Atomics.load(rec.i32, 0) !== 1) {
        throw new Error('[WASM-NET-E004] WebSocket recv failed/timed out');
      }
      const n = Atomics.load(rec.i32, 1) >>> 0;
      const bytes = new Uint8Array(rec.sab, 16, n);
      const copy = Math.min(outCap >>> 0, n);
      ensureMemory(outPtr, copy);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, copy).set(bytes.subarray(0, copy));
      return copy | 0;
    },
    adesh_ws_close: (handle, code) => {
      const rec = wsHandles.get(handle | 0);
      if (!rec) return;
      try {
        rec.worker.postMessage({ op: 'close', code: code | 0 });
      } catch (_) {}
      rec.worker.terminate();
      wsHandles.delete(handle | 0);
    },
  };
}

module.exports = { createNetImports };
