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
    signal: outerSignal = null,
  } = opts || {};

  if (!url || typeof url !== 'string') {
    throw netError(CODES.E004, 'httpRequest requires a URL string');
  }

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
      signal: controller.signal,
    };
    if (body != null && init.method !== 'GET' && init.method !== 'HEAD') {
      init.body = body;
    }

    const response = await fetch(url, init);
    const ab = await response.arrayBuffer();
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
    const msg = String(e && e.message ? e.message : e);
    // Chromium / Firefox CORS failures surface as TypeError: Failed to fetch
    if (/failed to fetch|networkerror|cors|cross-origin/i.test(msg)) {
      throw netError(CODES.E003, `browser security policy blocked fetch to '${url}': ${msg}`, {
        cause: e,
        url,
      });
    }
    if (e && e.adeshNet) throw e;
    throw netError(CODES.E004, `fetch failed for '${url}': ${msg}`, { cause: e, url });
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
    this._ws.send(String(text));
  }

  sendBinary(bytes) {
    if (this._ws.readyState !== WebSocket.OPEN) {
      throw netError(CODES.E004, 'WebSocket.sendBinary requires OPEN state');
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

const api = {
  CODES,
  httpRequest,
  AdeshWebSocket,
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
