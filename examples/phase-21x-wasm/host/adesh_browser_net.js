/**
 * AdeshLang Phase 21.x — Browser / Node networking host bridge.
 *
 * Provides real Fetch and WebSocket implementations for WASM Env imports.
 * Diagnostics:
 *   WASM-NET-E001 raw TCP/UDP/OS sockets
 *   WASM-NET-E002 raw UDP
 *   WASM-NET-E003 browser security policy (CORS / mixed content)
 *   WASM-NET-E004 unsupported browser networking op
 *
 * This module is dependency-free (browser globals or Node 18+ global fetch).
 */

'use strict';

const CODES = {
  E001: 'WASM-NET-E001',
  E002: 'WASM-NET-E002',
  E003: 'WASM-NET-E003',
  E004: 'WASM-NET-E004',
};

const MAX_HTTP_BODY_BYTES = 8 * 1024 * 1024;
const MAX_WS_QUEUE = 1024;
const MAX_WS_BUFFERED_BYTES = 4 * 1024 * 1024;

function validateHttpUrl(url) {
  if (!url || typeof url !== 'string') {
    throw netError(CODES.E004, 'httpRequest requires a URL string');
  }
  const lower = url.trim().toLowerCase();
  if (
    !lower.startsWith('http://') &&
    !lower.startsWith('https://') &&
    !lower.startsWith('data:') &&
    !lower.startsWith('blob:') &&
    !lower.startsWith('/')
  ) {
    throw netError(CODES.E004, `unsupported URL scheme for browser Fetch: '${url}'`);
  }
}

function netError(code, message, extra) {
  const err = new Error(`[${code}] ${message}`);
  err.code = code;
  err.adeshNet = true;
  if (extra) Object.assign(err, extra);
  return err;
}

/**
 * Perform an HTTP request via fetch().
 * @param {object} opts
 * @returns {Promise<{status:number,statusText:string,headers:Object,body:Uint8Array,url:string}>}
 */
async function httpRequest(opts) {
  const {
    method = 'GET',
    url,
    headers = {},
    body = null,
    timeoutMs = 30_000,
    credentials = 'same-origin',
    redirect = 'follow',
    cache = 'default',
    signal: outerSignal = null,
    maxBodyBytes = MAX_HTTP_BODY_BYTES,
  } = opts || {};

  validateHttpUrl(url);

  const controller = new AbortController();
  const timer =
    timeoutMs > 0
      ? setTimeout(() => controller.abort(netError(CODES.E004, `request timed out after ${timeoutMs}ms`)), timeoutMs)
      : null;

  if (outerSignal) {
    if (outerSignal.aborted) controller.abort(outerSignal.reason);
    else outerSignal.addEventListener('abort', () => controller.abort(outerSignal.reason), { once: true });
  }

  try {
    const init = {
      method: String(method).toUpperCase(),
      headers: { ...headers },
      credentials,
      redirect,
      cache,
      signal: controller.signal,
    };
    if (body != null && init.method !== 'GET' && init.method !== 'HEAD') {
      init.body = body;
    }

    const response = await fetch(url, init);
    if (response.type === 'opaque') {
      throw netError(
        CODES.E003,
        `browser security policy returned opaque response for '${url}' (CORS headers missing)`,
        { url }
      );
    }
    const ab = await response.arrayBuffer();
    if (ab.byteLength > maxBodyBytes) {
      throw netError(
        CODES.E004,
        `response body (${ab.byteLength} bytes) exceeds limit (${maxBodyBytes} bytes)`
      );
    }
    const headerObj = {};
    response.headers.forEach((v, k) => {
      headerObj[k] = v;
    });
    return {
      status: response.status,
      statusText: response.statusText,
      headers: headerObj,
      body: new Uint8Array(ab),
      url: response.url,
      ok: response.ok,
      redirected: response.redirected,
      type: response.type,
    };
  } catch (e) {
    if (e && e.adeshNet) throw e;
    if (e && e.name === 'AbortError') {
      throw netError(CODES.E004, `request aborted for '${url}'`, { cause: e, url, aborted: true });
    }
    const msg = String(e && e.message ? e.message : e);
    // Chromium / Firefox / WebKit CORS failures surface as TypeError: Failed to fetch / NetworkError / Load failed
    if (/failed to fetch|networkerror|load failed|access control|cors|cross-origin|mixed content|csp/i.test(msg)) {
      throw netError(CODES.E003, `browser security policy blocked fetch to '${url}': ${msg}`, {
        cause: e,
        url,
      });
    }
    throw netError(CODES.E004, `fetch failed for '${url}': ${msg}`, { cause: e, url });
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * Streaming HTTP Fetch via ReadableStream reader (avoids buffering whole body).
 */
async function httpRequestStream(opts, onChunk) {
  const {
    method = 'GET',
    url,
    headers = {},
    body = null,
    timeoutMs = 30_000,
    credentials = 'same-origin',
    redirect = 'follow',
    signal: outerSignal = null,
    maxBodyBytes = MAX_HTTP_BODY_BYTES,
  } = opts || {};

  validateHttpUrl(url);
  const controller = new AbortController();
  const timer =
    timeoutMs > 0
      ? setTimeout(() => controller.abort(netError(CODES.E004, `stream timed out after ${timeoutMs}ms`)), timeoutMs)
      : null;

  if (outerSignal) {
    if (outerSignal.aborted) controller.abort(outerSignal.reason);
    else outerSignal.addEventListener('abort', () => controller.abort(outerSignal.reason), { once: true });
  }

  let reader = null;
  try {
    const response = await fetch(url, {
      method: String(method).toUpperCase(),
      headers: { ...headers },
      credentials,
      redirect,
      body: body != null && method !== 'GET' && method !== 'HEAD' ? body : undefined,
      signal: controller.signal,
    });
    if (response.type === 'opaque') {
      throw netError(CODES.E003, `opaque response blocked by CORS for '${url}'`, { url });
    }
    let total = 0;
    if (response.body && typeof response.body.getReader === 'function') {
      reader = response.body.getReader();
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value && value.byteLength > 0) {
          total += value.byteLength;
          if (total > maxBodyBytes) {
            await reader.cancel('max body size exceeded');
            throw netError(CODES.E004, `streamed body exceeded ${maxBodyBytes} bytes`);
          }
          if (typeof onChunk === 'function') onChunk(value);
        }
      }
    } else {
      const ab = await response.arrayBuffer();
      const bytes = new Uint8Array(ab);
      total = bytes.byteLength;
      if (bytes.byteLength > 0 && typeof onChunk === 'function') onChunk(bytes);
    }
    const headerObj = {};
    response.headers.forEach((v, k) => {
      headerObj[k] = v;
    });
    return { status: response.status, statusText: response.statusText, headers: headerObj, totalBytes: total };
  } catch (e) {
    if (reader) {
      try { await reader.cancel(); } catch (_) {}
    }
    if (e && e.adeshNet) throw e;
    if (e && e.name === 'AbortError') {
      throw netError(CODES.E004, `stream aborted for '${url}'`, { cause: e, url, aborted: true });
    }
    const msg = String(e && e.message ? e.message : e);
    if (/failed to fetch|networkerror|load failed|access control|cors|cross-origin/i.test(msg)) {
      throw netError(CODES.E003, `browser security policy blocked stream to '${url}': ${msg}`, { cause: e, url });
    }
    throw netError(CODES.E004, `stream failed for '${url}': ${msg}`, { cause: e, url });
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * WebSocket client with message queue and Promise helpers.
 */
class AdeshWebSocket {
  constructor(url, protocols) {
    this.url = url;
    this._ws = protocols ? new WebSocket(url, protocols) : new WebSocket(url);
    this._queue = [];
    this._waiters = [];
    this._error = null;
    this._closed = null;
    this.binaryType = 'arraybuffer';
    this._ws.binaryType = 'arraybuffer';

    this._ws.addEventListener('open', () => this._wake());
    this._ws.addEventListener('message', (ev) => {
      let data;
      let kind;
      if (typeof ev.data === 'string') {
        kind = 'text';
        data = ev.data;
      } else {
        kind = 'binary';
        data = ev.data instanceof ArrayBuffer ? new Uint8Array(ev.data) : new Uint8Array(ev.data.buffer || ev.data);
      }
      if (this._queue.length >= MAX_WS_QUEUE) {
        this._queue.shift();
      }
      this._queue.push({ kind, data });
      this._wake();
    });
    this._ws.addEventListener('error', () => {
      this._error = netError(CODES.E004, `WebSocket error on '${url}'`);
      this._wake();
    });
    this._ws.addEventListener('close', (ev) => {
      this._closed = { code: ev.code, reason: ev.reason || '', wasClean: ev.wasClean };
      this._wake();
    });
  }

  get readyState() {
    return this._ws.readyState;
  }

  _wake() {
    const waiters = this._waiters.splice(0);
    for (const w of waiters) w();
  }

  async waitOpen(timeoutMs = 30_000) {
    const start = Date.now();
    while (this._ws.readyState === WebSocket.CONNECTING) {
      if (this._error) throw this._error;
      if (Date.now() - start > timeoutMs) {
        throw netError(CODES.E004, `WebSocket open timed out for '${this.url}'`);
      }
      await new Promise((r) => {
        this._waiters.push(r);
        setTimeout(r, 25);
      });
    }
    if (this._ws.readyState !== WebSocket.OPEN) {
      throw this._error || netError(CODES.E004, `WebSocket not open (state=${this._ws.readyState})`);
    }
  }

  sendText(text) {
    if (this._ws.readyState !== WebSocket.OPEN) {
      throw netError(CODES.E004, 'WebSocket.sendText requires OPEN state');
    }
    if (this._ws.bufferedAmount > MAX_WS_BUFFERED_BYTES) {
      throw netError(CODES.E004, `WebSocket send buffer exceeded (${this._ws.bufferedAmount} bytes)`);
    }
    this._ws.send(String(text));
  }

  sendBinary(bytes) {
    if (this._ws.readyState !== WebSocket.OPEN) {
      throw netError(CODES.E004, 'WebSocket.sendBinary requires OPEN state');
    }
    if (this._ws.bufferedAmount > MAX_WS_BUFFERED_BYTES) {
      throw netError(CODES.E004, `WebSocket send buffer exceeded (${this._ws.bufferedAmount} bytes)`);
    }
    this._ws.send(bytes);
  }

  async receive(timeoutMs = 30_000) {
    const start = Date.now();
    while (this._queue.length === 0) {
      if (this._error) throw this._error;
      if (this._closed) {
        throw netError(CODES.E004, `WebSocket closed before message (code=${this._closed.code})`);
      }
      if (Date.now() - start > timeoutMs) {
        throw netError(CODES.E004, 'WebSocket.receive timed out');
      }
      await new Promise((r) => {
        this._waiters.push(r);
        setTimeout(r, 25);
      });
    }
    return this._queue.shift();
  }

  close(code = 1000, reason = '') {
    try {
      this._ws.close(code, reason);
    } catch (e) {
      throw netError(CODES.E004, `WebSocket.close failed: ${e}`);
    }
  }

  async waitClose(timeoutMs = 30_000) {
    const start = Date.now();
    while (!this._closed) {
      if (Date.now() - start > timeoutMs) {
        throw netError(CODES.E004, 'WebSocket close timed out');
      }
      await new Promise((r) => {
        this._waiters.push(r);
        setTimeout(r, 25);
      });
    }
    return this._closed;
  }
}

function unsupportedTcp(feature) {
  throw netError(
    CODES.E001,
    `${feature} is not available in the WASM sandbox; use host Fetch or WebSocket APIs where provided`
  );
}

function unsupportedUdp(feature) {
  throw netError(CODES.E002, `${feature} (UDP) is not available in browser WASM`);
}

/**
 * Create WebAssembly `env` imports for executing compiled AdeshLang `.wasm`
 * modules directly in a browser using real `fetch()`, `ReadableStream`, and
 * `WebSocket` (via JSPI `WebAssembly.Suspending` when available).
 */
function createBrowserWasmEnv(getMemory, onPrint) {
  let heap = 4096;
  let nextHandle = 1;
  const httpHandles = new Map();
  const wsHandles = new Map();
  const freedHttp = new Set();
  const freedWs = new Set();

  const decode = (ptr, len) => {
    if (!len) return '';
    return new TextDecoder().decode(new Uint8Array(getMemory().buffer, ptr >>> 0, len >>> 0));
  };
  const ensureMem = (ptr, len) => {
    const mem = getMemory();
    const need = (ptr >>> 0) + (len >>> 0);
    if (need > mem.buffer.byteLength) {
      mem.grow(Math.ceil((need - mem.buffer.byteLength) / 65536));
    }
    return mem;
  };
  const parseHdrs = (txt) => {
    const out = {};
    for (const line of String(txt || '').split(/\r?\n/)) {
      const i = line.indexOf(':');
      if (i > 0) out[line.slice(0, i).trim()] = line.slice(i + 1).trim();
    }
    return out;
  };

  const doFetchAsync = async (mPtr, mLen, uPtr, uLen, hPtr, hLen, bPtr, bLen, timeoutMs) => {
    const method = decode(mPtr, mLen) || 'GET';
    const url = decode(uPtr, uLen);
    const headers = parseHdrs(decode(hPtr, hLen));
    const body = bLen > 0 ? decode(bPtr, bLen) : null;
    const controller = new AbortController();
    const res = await httpRequest({ method, url, headers, body, timeoutMs: timeoutMs | 0, signal: controller.signal });
    const h = nextHandle++;
    httpHandles.set(h, { ...res, chunkOffset: 0, ready: true, pollCode: 1, controller });
    return h | 0;
  };

  const jspi = typeof WebAssembly !== 'undefined' && typeof WebAssembly.Suspending === 'function';
  const wrapAsync = (fn) => (jspi ? new WebAssembly.Suspending(fn) : fn);

  const env = {
    print_f64: (x) => { if (onPrint) onPrint(String(x)); },
    print_str: (ptr, len) => { if (onPrint) onPrint(decode(ptr, len)); },
    alloc: (len) => {
      const mem = getMemory();
      const aligned = ((len >>> 0) + 7) & ~7;
      const p = heap;
      const need = p + aligned;
      if (need > mem.buffer.byteLength) {
        mem.grow(Math.ceil((need - mem.buffer.byteLength) / 65536));
      }
      heap = need;
      return p | 0;
    },
    concat2: (p1, l1, p2, l2) => {
      const a = new Uint8Array(getMemory().buffer, p1 >>> 0, l1 >>> 0).slice();
      const b = new Uint8Array(getMemory().buffer, p2 >>> 0, l2 >>> 0).slice();
      const dst = env.alloc(a.length + b.length + 1);
      const u8 = new Uint8Array(getMemory().buffer);
      u8.set(a, dst);
      u8.set(b, dst + a.length);
      u8[dst + a.length + b.length] = 0;
      return dst | 0;
    },
    file_write_str: () => {},
    date_op: () => Date.now(),

    adesh_http_request: wrapAsync(doFetchAsync),
    adesh_http_request_start: (mPtr, mLen, uPtr, uLen, hPtr, hLen, bPtr, bLen, timeoutMs) => {
      const method = decode(mPtr, mLen) || 'GET';
      const url = decode(uPtr, uLen);
      const headers = parseHdrs(decode(hPtr, hLen));
      const body = bLen > 0 ? decode(bPtr, bLen) : null;
      const controller = new AbortController();
      const h = nextHandle++;
      const rec = { status: 0, headers: {}, body: new Uint8Array(0), chunkOffset: 0, ready: false, pollCode: 0, controller };
      rec.promise = httpRequest({ method, url, headers, body, timeoutMs: timeoutMs | 0, signal: controller.signal })
        .then((res) => {
          Object.assign(rec, res, { ready: true, pollCode: 1 });
        })
        .catch((err) => {
          rec.ready = true;
          rec.error = err;
          rec.pollCode = err && err.aborted ? -2 : -4;
        });
      httpHandles.set(h, rec);
      return h | 0;
    },
    adesh_http_poll: wrapAsync(async (handle) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec) return -1;
      if (rec.ready) return rec.pollCode | 0;
      await rec.promise;
      return rec.pollCode | 0;
    }),
    adesh_http_status: (handle) => {
      const rec = httpHandles.get(handle | 0);
      return rec && rec.ready ? rec.status | 0 : -1;
    },
    adesh_http_body_len: (handle) => {
      const rec = httpHandles.get(handle | 0);
      return rec && rec.ready && rec.body ? rec.body.length | 0 : -1;
    },
    adesh_http_read_body: (handle, outPtr, outCap, offset) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec || !rec.ready || !rec.body) return -1;
      const off = offset >>> 0;
      if (off >= rec.body.length) return 0;
      const n = Math.min(outCap >>> 0, rec.body.length - off);
      ensureMem(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(rec.body.subarray(off, off + n));
      return n | 0;
    },
    adesh_http_read_chunk: (handle, outPtr, outCap) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec || !rec.ready || !rec.body) return -1;
      const off = rec.chunkOffset >>> 0;
      if (off >= rec.body.length) return 0;
      const n = Math.min(outCap >>> 0, rec.body.length - off);
      ensureMem(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(rec.body.subarray(off, off + n));
      rec.chunkOffset = off + n;
      return n | 0;
    },
    adesh_http_header_get: (handle, nPtr, nLen, outPtr, outCap) => {
      const rec = httpHandles.get(handle | 0);
      if (!rec || !rec.ready) return -1;
      const name = decode(nPtr, nLen).toLowerCase();
      const val = rec.headers[name] || '';
      const bytes = new TextEncoder().encode(val);
      const n = Math.min(outCap >>> 0, bytes.length);
      ensureMem(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(bytes.subarray(0, n));
      return n | 0;
    },
    adesh_http_free: (handle) => {
      const h = handle | 0;
      if (h <= 0 || freedHttp.has(h)) return;
      httpHandles.delete(h);
      freedHttp.add(h);
    },
    adesh_http_cancel: (handle) => {
      const h = handle | 0;
      if (h <= 0 || freedHttp.has(h)) return;
      const rec = httpHandles.get(h);
      if (rec && rec.controller) rec.controller.abort();
      httpHandles.delete(h);
      freedHttp.add(h);
    },
    adesh_ws_connect: wrapAsync(async (uPtr, uLen) => {
      const url = decode(uPtr, uLen);
      const sock = new AdeshWebSocket(url);
      await sock.waitOpen();
      const h = nextHandle++;
      wsHandles.set(h, sock);
      return h | 0;
    }),
    adesh_ws_send_text: (handle, ptr, len, flags) => {
      const sock = wsHandles.get(handle | 0);
      if (!sock) return -1;
      if ((flags | 0) === 1) {
        sock.sendBinary(new Uint8Array(getMemory().buffer, ptr >>> 0, len >>> 0).slice());
      } else {
        sock.sendText(decode(ptr, len));
      }
      return 0;
    },
    adesh_ws_recv_text: wrapAsync(async (handle, outPtr, outCap) => {
      const sock = wsHandles.get(handle | 0);
      if (!sock) return -1;
      const msg = await sock.receive();
      const bytes = msg.kind === 'binary' ? msg.data : new TextEncoder().encode(msg.data);
      const n = Math.min(outCap >>> 0, bytes.length);
      ensureMem(outPtr, n);
      new Uint8Array(getMemory().buffer, outPtr >>> 0, n).set(bytes.subarray(0, n));
      return n | 0;
    }),
    adesh_ws_close: (handle, code) => {
      const h = handle | 0;
      if (h <= 0 || freedWs.has(h)) return;
      const sock = wsHandles.get(h);
      if (sock) sock.close(code | 0, 'closed');
      wsHandles.delete(h);
      freedWs.add(h);
    },
  };

  return {
    env,
    jspiAvailable: jspi,
    getStats: () => ({ activeHttp: httpHandles.size, activeWs: wsHandles.size }),
  };
}

const api = {
  CODES,
  MAX_HTTP_BODY_BYTES,
  MAX_WS_QUEUE,
  MAX_WS_BUFFERED_BYTES,
  httpRequest,
  httpRequestStream,
  AdeshWebSocket,
  createBrowserWasmEnv,
  unsupportedTcp,
  unsupportedUdp,
  netError,
};

// CommonJS (Node self-tests) + browser global for classic <script> harnesses.
if (typeof module !== 'undefined' && module.exports) {
  module.exports = api;
}
if (typeof globalThis !== 'undefined') {
  globalThis.AdeshBrowserNet = api;
}
