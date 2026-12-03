/**
 * CommonJS wrapper around the Phase 21.x net ABI for generated loaders.
 * Mirrors adesh_net_abi.mjs: long-lived Worker pool + SAB-per-job, request_start/poll, read_chunk.
 */
'use strict';

const { Worker } = require('worker_threads');
const path = require('path');

const MAX_HTTP_BODY_BYTES = 8 * 1024 * 1024;

let nextHandle = 1;
const httpHandles = new Map();
const wsHandles = new Map();

function jspiAvailable() {
  return (
    typeof WebAssembly !== 'undefined' &&
    typeof WebAssembly.Suspending === 'function' &&
    typeof WebAssembly.promising === 'function'
  );
}

function poolSize() {
  const n = Number(process.env.ADESH_HTTP_WORKER_POOL || 4);
  return Number.isFinite(n) && n > 0 ? Math.min(64, Math.floor(n)) : 4;
}

class HttpWorkerPool {
  constructor(size) {
    this.size = size;
    this.all = [];
    this.idle = [];
    this._workerPath = path.join(__dirname, 'sync_http_worker.mjs');
    for (let i = 0; i < size; i++) this._spawn(false);
  }

  _spawn(ephemeral) {
    const worker = new Worker(this._workerPath, {
      workerData: { stream: true, maxBody: MAX_HTTP_BODY_BYTES },
    });
    if (typeof worker.unref === 'function') worker.unref();
    const slot = { worker, poisoned: false, ephemeral: !!ephemeral };
    worker.on('error', () => {
      slot.poisoned = true;
    });
    worker.on('exit', () => {
      slot.poisoned = true;
    });
    if (!ephemeral) {
      this.all.push(slot);
      this.idle.push(slot);
    }
    return slot;
  }

  acquire() {
    while (this.idle.length) {
      const slot = this.idle.pop();
      if (!slot.poisoned) return slot;
      this._replacePoisoned(slot);
    }
    return this._spawn(true);
  }

  release(slot) {
    if (!slot) return;
    if (slot.ephemeral || slot.poisoned) {
      this._retire(slot);
      if (!slot.ephemeral) this._replacePoisoned(slot);
      return;
    }
    this.idle.push(slot);
  }

  poison(slot) {
    if (slot) slot.poisoned = true;
  }

  _retire(slot) {
    try {
      slot.worker.postMessage({ op: 'shutdown' });
    } catch (_) {}
    try {
      slot.worker.terminate();
    } catch (_) {}
    const ix = this.all.indexOf(slot);
    if (ix >= 0) this.all.splice(ix, 1);
    const idleIx = this.idle.indexOf(slot);
    if (idleIx >= 0) this.idle.splice(idleIx, 1);
  }

  _replacePoisoned(slot) {
    const ix = this.all.indexOf(slot);
    if (ix >= 0) this.all.splice(ix, 1);
    const idleIx = this.idle.indexOf(slot);
    if (idleIx >= 0) this.idle.splice(idleIx, 1);
    if (!slot.ephemeral && this.all.length < this.size) this._spawn(false);
  }

  shutdown() {
    for (const slot of [...this.all]) this._retire(slot);
    this.all = [];
    this.idle = [];
  }
}

let httpPool = null;

function getHttpPool() {
  if (!httpPool) httpPool = new HttpWorkerPool(poolSize());
  return httpPool;
}

function decode(mem, ptr, len) {
  if (!len) return '';
  return new TextDecoder('utf-8').decode(new Uint8Array(mem.buffer, ptr >>> 0, len >>> 0));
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

function headersFromWorker(raw) {
  const out = {};
  if (!raw) return out;
  try {
    const parsed = JSON.parse(raw);
    for (const [k, v] of Object.entries(parsed)) out[String(k).toLowerCase()] = String(v);
    return out;
  } catch (_) {
    return parseHeaders(raw);
  }
}

function allocSab(req) {
  const expect = Math.min(
    MAX_HTTP_BODY_BYTES + 64 * 1024,
    Math.max(1024 * 1024 + 16, 16 + (req.expectBody || 1024 * 1024))
  );
  const sab = new SharedArrayBuffer(expect);
  const i32 = new Int32Array(sab);
  Atomics.store(i32, 0, 0);
  return { sab, i32 };
}

function syncFetch(req) {
  const { sab, i32 } = allocSab(req);
  const pool = getHttpPool();
  const slot = pool.acquire();
  try {
    slot.worker.postMessage({ ...req, sab, stream: true });
    const wait = Atomics.wait(i32, 0, 0, req.timeoutMs || 30000);
    const state = Atomics.load(i32, 0);
    const status = Atomics.load(i32, 1) | 0;
    const bodyLen = Atomics.load(i32, 2) >>> 0;
    const hdrLen = Atomics.load(i32, 3) >>> 0;
    const body = new Uint8Array(sab, 16, bodyLen).slice();
    let headerText = '';
    if (hdrLen > 0 && 16 + bodyLen + hdrLen <= sab.byteLength) {
      headerText = new TextDecoder().decode(new Uint8Array(sab, 16 + bodyLen, hdrLen));
    }
    if (wait === 'timed-out' || state !== 1) {
      pool.poison(slot);
      const errMsg = new TextDecoder().decode(body);
      throw new Error(`[WASM-NET-E004] sync fetch failed: ${errMsg || wait}`);
    }
    return { status, body, headers: headersFromWorker(headerText) };
  } finally {
    pool.release(slot);
  }
}

function startFetchAsync(req) {
  const { sab, i32 } = allocSab(req);
  const pool = getHttpPool();
  const slot = pool.acquire();
  slot.worker.postMessage({ ...req, sab, stream: true });
  return { sab, i32, worker: slot.worker, slot, pool };
}

function finalizeAsyncHandle(rec) {
  if (rec.ready) return;
  const state = Atomics.load(rec.i32, 0);
  if (state === 0) return;
  const status = Atomics.load(rec.i32, 1) | 0;
  const bodyLen = Atomics.load(rec.i32, 2) >>> 0;
  const hdrLen = Atomics.load(rec.i32, 3) >>> 0;
  const body = new Uint8Array(rec.sab, 16, bodyLen).slice();
  let headerText = '';
  if (hdrLen > 0 && 16 + bodyLen + hdrLen <= rec.sab.byteLength) {
    headerText = new TextDecoder().decode(new Uint8Array(rec.sab, 16 + bodyLen, hdrLen));
  }
  if (rec.pool && rec.slot) {
    rec.pool.release(rec.slot);
    rec.slot = null;
  }
  rec.worker = null;
  if (state !== 1) {
    rec.ready = true;
    rec.pollCode = -4;
    return;
  }
  rec.status = status;
  rec.body = body;
  rec.headers = headersFromWorker(headerText);
  rec.chunkOffset = 0;
  rec.ready = true;
  rec.pollCode = 1;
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

  const decodeReq = (methodPtr, methodLen, urlPtr, urlLen, hdrPtr, hdrLen, bodyPtr, bodyLen, timeoutMs) => {
    const mem = getMemory();
    return {
      method: decode(mem, methodPtr, methodLen) || 'GET',
      url: decode(mem, urlPtr, urlLen),
      headers: parseHeaders(decode(mem, hdrPtr, hdrLen)),
      body:
        bodyLen > 0
          ? new TextDecoder().decode(new Uint8Array(mem.buffer, bodyPtr >>> 0, bodyLen >>> 0))
          : null,
      timeoutMs: timeoutMs | 0,
      expectBody: 65536,
    };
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
      const req = decodeReq(
        methodPtr,
        methodLen,
        urlPtr,
        urlLen,
        hdrPtr,
        hdrLen,
        bodyPtr,
        bodyLen,
        timeoutMs
      );
      const res = syncFetch(req);
      const h = nextHandle++;
      httpHandles.set(h, {
        status: res.status,
        headers: res.headers || {},
        body: res.body,
        chunkOffset: 0,
        ready: true,
        pollCode: 1,
      });
      return h | 0;
    },
    adesh_http_request_start: (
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
      const req = decodeReq(
        methodPtr,
        methodLen,
        urlPtr,
        urlLen,
        hdrPtr,
        hdrLen,
        bodyPtr,
        bodyLen,
        timeoutMs
      );
      const pending = startFetchAsync(req);
      const h = nextHandle++;
      httpHandles.set(h, {
        status: 0,
        headers: {},
        body: new Uint8Array(0),
        chunkOffset: 0,
        ready: false,
        pollCode: 0,
        sab: pending.sab,
        i32: pending.i32,
        worker: pending.worker,
        slot: pending.slot,
        pool: pending.pool,
        abort: false,
      });
      return h | 0;
    },
    adesh_http_poll: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (rec.abort) return -2;
      if (rec.ready) return rec.pollCode | 0;
      if (Atomics.load(rec.i32, 0) === 0) Atomics.wait(rec.i32, 0, 0, 5);
      finalizeAsyncHandle(rec);
      return rec.ready ? rec.pollCode | 0 : 0;
    },
    adesh_http_status: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      return rec.ready ? rec.status | 0 : -1;
    },
    adesh_http_body_len: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      return rec.ready && rec.body ? rec.body.length | 0 : -1;
    },
    adesh_http_read_body: (handle, outPtr, outCap, offset) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      if (!rec.ready || !rec.body) return -1;
      const off = offset >>> 0;
      const cap = outCap >>> 0;
      if (off >= rec.body.length) return 0;
      const n = Math.min(cap, rec.body.length - off);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(rec.body.subarray(off, off + n));
      return n | 0;
    },
    adesh_http_read_chunk: (handle, outPtr, outCap) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      if (!rec.ready || !rec.body) return -1;
      const cap = outCap >>> 0;
      const off = rec.chunkOffset >>> 0;
      if (off >= rec.body.length) return 0;
      const n = Math.min(cap, rec.body.length - off);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(rec.body.subarray(off, off + n));
      rec.chunkOffset = off + n;
      return n | 0;
    },
    adesh_http_header_get: (handle, namePtr, nameLen, outPtr, outCap) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      if (!rec.ready) return -1;
      const name = decode(getMemory(), namePtr, nameLen).toLowerCase();
      const val = rec.headers[name] || '';
      const bytes = new TextEncoder().encode(val);
      const n = Math.min(outCap >>> 0, bytes.length);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(bytes.subarray(0, n));
      return n | 0;
    },
    adesh_http_free: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (rec && rec.pool && rec.slot) {
        rec.pool.release(rec.slot);
        rec.slot = null;
      }
      httpHandles.delete(handle | 0);
    },
    adesh_http_cancel: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return;
      rec.abort = true;
      if (rec.slot && rec.pool) {
        try {
          rec.slot.worker.postMessage({ op: 'cancel' });
        } catch (_) {}
        rec.pool.poison(rec.slot);
        rec.pool.release(rec.slot);
        rec.slot = null;
      } else if (rec.worker) {
        try {
          rec.worker.postMessage({ op: 'cancel' });
          rec.worker.terminate();
        } catch (_) {}
      }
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
    __jspiAvailable: jspiAvailable(),
  };
}

function resetNetHandles() {
  for (const rec of wsHandles.values()) {
    try {
      rec.worker.terminate();
    } catch (_) {}
  }
  for (const rec of httpHandles.values()) {
    if (rec && rec.pool && rec.slot) {
      try {
        rec.pool.poison(rec.slot);
        rec.pool.release(rec.slot);
      } catch (_) {}
    } else if (rec && rec.worker) {
      try {
        rec.worker.terminate();
      } catch (_) {}
    }
  }
  httpHandles.clear();
  wsHandles.clear();
  nextHandle = 1;
  if (httpPool) {
    httpPool.shutdown();
    httpPool = null;
  }
}

module.exports = {
  createNetImports,
  jspiAvailable,
  MAX_HTTP_BODY_BYTES,
  resetNetHandles,
  getHttpPool,
  HttpWorkerPool,
};
