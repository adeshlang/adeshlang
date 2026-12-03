/**
 * Phase 21.x host networking ABI — handle table + Worker sync Fetch/WebSocket
 * + async/poll path + streaming chunks.
 *
 * Implements env.adesh_http_* and env.adesh_ws_* for WASM Env / WASI-hybrid.
 * Bodies are stored on the host and copied into caller-provided WASM buffers
 * (no fixed scratch region). Max body size: 8 MiB.
 *
 * Async:
 *   - adesh_http_request_start → non-blocking Worker fetch; poll until ready
 *   - JSPI (WebAssembly.Suspending / promising) feature-detected for optional
 *     Promise host imports; Worker+SAB remains the default sync path
 *
 * Streaming:
 *   - Worker may use getReader(); adesh_http_read_chunk drains buffered chunks
 */
import { Worker } from 'worker_threads';
import path from 'path';
import { fileURLToPath } from 'url';
import { createRequire } from 'module';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const BrowserNet = require('./adesh_browser_net.js');

export const MAX_HTTP_BODY_BYTES = 8 * 1024 * 1024;

let nextHandle = 1;
/** @type {Map<number, any>} */
const httpHandles = new Map();
/** @type {Map<number, any>} */
const wsHandles = new Map();

/** Feature-detect JSPI (optional; Node/browsers rarely expose it yet). */
export function jspiAvailable() {
  return (
    typeof WebAssembly !== 'undefined' &&
    typeof WebAssembly.Suspending === 'function' &&
    typeof WebAssembly.promising === 'function'
  );
}

function decode(mem, ptr, len) {
  if (!len) return '';
  return new TextDecoder('utf-8', { fatal: false }).decode(
    new Uint8Array(mem.buffer, ptr >>> 0, len >>> 0)
  );
}

function decodeUtf8Strict(bytes) {
  return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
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
  if (typeof raw === 'string') {
    try {
      const parsed = JSON.parse(raw);
      for (const [k, v] of Object.entries(parsed)) out[String(k).toLowerCase()] = String(v);
      return out;
    } catch (_) {
      return parseHeaders(raw);
    }
  }
  for (const [k, v] of Object.entries(raw)) out[String(k).toLowerCase()] = String(v);
  return out;
}

/**
 * Blocking Fetch via Worker + SharedArrayBuffer (default sync path).
 * @param {object} req
 * @param {{ stream?: boolean }} [opts]
 */
function syncFetch(req, opts = {}) {
  // Default SAB large enough for Part E large-body benches (≤ max body).
  const expect = Math.min(
    MAX_HTTP_BODY_BYTES + 64 * 1024,
    Math.max(1024 * 1024 + 16, 16 + (req.expectBody || 1024 * 1024))
  );
  const sab = new SharedArrayBuffer(expect);
  const i32 = new Int32Array(sab);
  Atomics.store(i32, 0, 0);
  const worker = new Worker(path.join(__dirname, 'sync_http_worker.mjs'), {
    workerData: { sab, stream: !!opts.stream, maxBody: MAX_HTTP_BODY_BYTES },
  });
  worker.postMessage(req);
  const wait = Atomics.wait(i32, 0, 0, req.timeoutMs || 30000);
  worker.terminate();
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
    const errMsg = new TextDecoder().decode(body);
    const err = new Error(`[WASM-NET-E004] sync fetch failed: ${errMsg || wait}`);
    err.code = 'WASM-NET-E004';
    throw err;
  }
  return { status, body, headers: headersFromWorker(headerText) };
}

/**
 * Start a Worker fetch without blocking; poll() completes it.
 */
function startFetchAsync(req) {
  const expect = Math.min(
    MAX_HTTP_BODY_BYTES + 64 * 1024,
    Math.max(1024 * 1024 + 16, 16 + (req.expectBody || 1024 * 1024))
  );
  const sab = new SharedArrayBuffer(expect);
  const i32 = new Int32Array(sab);
  Atomics.store(i32, 0, 0);
  const worker = new Worker(path.join(__dirname, 'sync_http_worker.mjs'), {
    workerData: { sab, stream: true, maxBody: MAX_HTTP_BODY_BYTES },
  });
  worker.postMessage(req);
  return { sab, i32, worker, req };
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
  try {
    rec.worker.terminate();
  } catch (_) {}
  if (state !== 1) {
    rec.ready = true;
    rec.error = new TextDecoder().decode(body) || 'fetch failed';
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

/**
 * Build WASM env import object for the net ABI.
 * @param {() => WebAssembly.Memory} getMemory
 * @param {{ grow?: boolean, preferJspi?: boolean }} [opts]
 */
export function createNetImports(getMemory, opts = {}) {
  const ensureMemory = (ptr, len) => {
    const mem = getMemory();
    const need = (ptr >>> 0) + (len >>> 0);
    if (need > mem.buffer.byteLength) {
      const add = Math.ceil((need - mem.buffer.byteLength) / 65536);
      mem.grow(add);
    }
    return mem;
  };

  const decodeReq = (methodPtr, methodLen, urlPtr, urlLen, hdrPtr, hdrLen, bodyPtr, bodyLen, timeoutMs) => {
    const mem = getMemory();
    const method = decode(mem, methodPtr, methodLen) || 'GET';
    const url = decode(mem, urlPtr, urlLen);
    const headerText = decode(mem, hdrPtr, hdrLen);
    const body =
      bodyLen > 0
        ? new TextDecoder().decode(new Uint8Array(mem.buffer, bodyPtr >>> 0, bodyLen >>> 0))
        : null;
    return {
      url,
      method,
      headers: parseHeaders(headerText),
      body,
      timeoutMs: timeoutMs | 0,
      expectBody: 65536,
    };
  };

  const storeReady = (res) => {
    const h = nextHandle++;
    httpHandles.set(h, {
      status: res.status,
      headers: res.headers || {},
      body: res.body,
      chunkOffset: 0,
      ready: true,
      pollCode: 1,
      pending: null,
    });
    return h | 0;
  };

  const imports = {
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
      try {
        const res = syncFetch(req, { stream: true });
        return storeReady(res);
      } catch (e) {
        if (BrowserNet && /WASM-NET-E003|cors|failed to fetch/i.test(String(e && e.message))) {
          throw BrowserNet.netError(BrowserNet.CODES.E003, String(e.message), { url: req.url });
        }
        throw e;
      }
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
        pending,
        sab: pending.sab,
        i32: pending.i32,
        worker: pending.worker,
        abort: false,
      });
      return h | 0;
    },

    adesh_http_poll: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (rec.abort) return -2;
      if (rec.ready) return rec.pollCode | 0;
      // Non-blocking check; await loops may call repeatedly.
      // Short timed wait avoids a pure busy-spin when the Worker is still running.
      const state = Atomics.load(rec.i32, 0);
      if (state === 0) {
        Atomics.wait(rec.i32, 0, 0, 5);
      }
      finalizeAsyncHandle(rec);
      if (!rec.ready) return 0;
      return rec.pollCode | 0;
    },

    adesh_http_status: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      if (!rec.ready) return -1;
      return rec.status | 0;
    },

    adesh_http_body_len: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (!rec.ready) finalizeAsyncHandle(rec);
      if (!rec.ready || !rec.body) return -1;
      return rec.body.length | 0;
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
      if (cap === 0) return 0;
      const off = rec.chunkOffset >>> 0;
      if (off >= rec.body.length) return 0; // EOF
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
      const mem = getMemory();
      const name = decode(mem, namePtr, nameLen).toLowerCase();
      const val =
        rec.headers[name] ||
        rec.headers[Object.keys(rec.headers).find((k) => k.toLowerCase() === name)] ||
        '';
      const bytes = new TextEncoder().encode(val);
      const n = Math.min(outCap >>> 0, bytes.length);
      ensureMemory(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(bytes.subarray(0, n));
      return n | 0;
    },

    adesh_http_free: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (rec && rec.worker) {
        try {
          rec.worker.terminate();
        } catch (_) {}
      }
      httpHandles.delete(handle | 0);
    },

    adesh_http_cancel: (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return;
      rec.abort = true;
      if (rec.worker) {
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
      void opts;
      return h | 0;
    },

    adesh_ws_send_text: (handle, ptr, len, _flags) => {
      const rec = wsHandles.get(handle | 0);
      if (!rec) return -1;
      const mem = getMemory();
      const text = decode(mem, ptr, len);
      rec.worker.postMessage({ op: 'send', text });
      return 0;
    },

    adesh_ws_recv_text: (handle, outPtr, outCap, _flags) => {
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
      rec.worker.postMessage({ op: 'close', code: code | 0 });
      rec.worker.terminate();
      wsHandles.delete(handle | 0);
    },
  };

  // Optional JSPI-shaped async helpers (feature-detect only; sync imports stay default).
  imports.__jspiAvailable = jspiAvailable();
  imports.__validateUtf8Body = (handle) => {
    const rec = httpHandles.get(handle | 0);
    if (!rec || !rec.ready) return -1;
    try {
      decodeUtf8Strict(rec.body);
      return 1;
    } catch (_) {
      return -3;
    }
  };

  return imports;
}

/**
 * When JSPI is available, wrap async Fetch as Suspending imports.
 * Callers that instantiate with WebAssembly.promising(main) can await truly.
 * Falls back to createNetImports sync/poll path when JSPI is absent.
 */
export function createJspiNetImports(getMemory, opts = {}) {
  const base = createNetImports(getMemory, { ...opts, preferJspi: true });
  if (!jspiAvailable()) return base;

  const asyncRequest = async (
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
    // Delegate to sync Worker path under the hood so body/header layout matches.
    return base.adesh_http_request(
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
  };

  try {
    base.adesh_http_request = new WebAssembly.Suspending(asyncRequest);
    base.__jspiWrapped = true;
  } catch (_) {
    base.__jspiWrapped = false;
  }
  return base;
}

export function resetNetHandles() {
  for (const rec of wsHandles.values()) {
    try {
      rec.worker.terminate();
    } catch (_) {}
  }
  for (const rec of httpHandles.values()) {
    if (rec && rec.worker) {
      try {
        rec.worker.terminate();
      } catch (_) {}
    }
  }
  httpHandles.clear();
  wsHandles.clear();
  nextHandle = 1;
}

export { decodeUtf8Strict };
