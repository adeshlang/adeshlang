/**
 * Phase 22.2 — Resource, Memory & Handle Lifecycle Failure-Injection Suite.
 *
 * Verifies:
 *  - Double-free / double-close idempotency
 *  - Stale handle rejection (never aliases newly allocated handles)
 *  - Invalid handle rejection (-1, 0, 999999)
 *  - Cancellation cleanup & zero leaked handles via getHandleStats()
 *  - Browser bridge URL validation, opaque response, CORS, abort, and size limits
 */
import assert from 'assert';
import { createRequire } from 'module';
import { createNetImports, resetNetHandles, getHandleStats } from './adesh_net_abi.mjs';

const require = createRequire(import.meta.url);
const BrowserNet = require('./adesh_browser_net.js');

async function main() {
  resetNetHandles();
  const mem = new WebAssembly.Memory({ initial: 4 });
  const net = createNetImports(() => mem);

  const enc = (off, str) => {
    const b = new TextEncoder().encode(str);
    new Uint8Array(mem.buffer, off, b.length).set(b);
    return [off, b.length];
  };

  // 1. Invalid handle rejection
  for (const bad of [-1, 0, 999999]) {
    assert.strictEqual(net.adesh_http_poll(bad), -1);
    assert.strictEqual(net.adesh_http_status(bad), -1);
    assert.strictEqual(net.adesh_http_body_len(bad), -1);
    assert.strictEqual(net.adesh_http_read_body(bad, 1024, 64, 0), -1);
    assert.strictEqual(net.adesh_http_read_chunk(bad, 1024, 64), -1);
    assert.strictEqual(net.adesh_http_header_get(bad, 1024, 4, 1040, 64), -1);
    assert.strictEqual(net.adesh_ws_send_text(bad, 1024, 2, 0), -1);
    assert.strictEqual(net.adesh_ws_recv_text(bad, 1024, 64, 0), -1);
    net.adesh_http_free(bad);
    net.adesh_http_cancel(bad);
    net.adesh_ws_close(bad, 1000);
  }

  // 2. Allocate handle, free twice, verify stale handle rejection & no aliasing
  const [mp, ml] = enc(2048, 'GET');
  const [up, ul] = enc(2064, 'data:text/plain,lifecycle-ok');
  const h1 = net.adesh_http_request(mp, ml, up, ul, 2048, 0, 2048, 0, 5000);
  assert(h1 > 0);
  assert.strictEqual(net.adesh_http_status(h1), 200);
  net.adesh_http_free(h1);
  net.adesh_http_free(h1); // double-free must be safe

  // Allocate a second handle; h1 must remain stale
  const h2 = net.adesh_http_request(mp, ml, up, ul, 2048, 0, 2048, 0, 5000);
  assert(h2 > h1);
  assert.strictEqual(net.adesh_http_status(h1), -1);
  assert.strictEqual(net.adesh_http_poll(h1), -1);
  assert.strictEqual(net.adesh_http_status(h2), 200);
  net.adesh_http_free(h2);

  // 3. Cancel in-flight request + repeated cancel
  const h3 = net.adesh_http_request_start(mp, ml, up, ul, 2048, 0, 2048, 0, 5000);
  assert(h3 > 0);
  net.adesh_http_cancel(h3);
  net.adesh_http_cancel(h3); // idempotent
  assert.strictEqual(net.adesh_http_poll(h3), -1);

  const stats = getHandleStats();
  assert.strictEqual(stats.activeHttp, 0, `leaked HTTP handles: ${JSON.stringify(stats)}`);
  assert.strictEqual(stats.activeWs, 0, `leaked WS handles: ${JSON.stringify(stats)}`);
  assert.strictEqual(stats.totalHttpAllocated, stats.totalHttpFreed);

  // 4. Browser bridge failure-injection tests
  await assert.rejects(
    () => BrowserNet.httpRequest({ method: 'GET', url: 'ftp://example.com/file' }),
    (e) => e.code === 'WASM-NET-E004'
  );

  // AbortController cancellation
  const ac = new AbortController();
  ac.abort();
  await assert.rejects(
    () => BrowserNet.httpRequest({ method: 'GET', url: 'data:text/plain,hi', signal: ac.signal }),
    (e) => e.code === 'WASM-NET-E004' && e.aborted === true
  );

  // Max body size exceeded
  await assert.rejects(
    () =>
      BrowserNet.httpRequest({
        method: 'GET',
        url: 'data:text/plain,0123456789abcdef',
        maxBodyBytes: 4,
      }),
    (e) => e.code === 'WASM-NET-E004'
  );

  // Opaque response detection
  const origFetch = globalThis.fetch;
  try {
    globalThis.fetch = async () => ({ type: 'opaque', status: 0, headers: new Headers() });
    await assert.rejects(
      () => BrowserNet.httpRequest({ method: 'GET', url: 'https://example.invalid/opaque' }),
      (e) => e.code === 'WASM-NET-E003'
    );
  } finally {
    globalThis.fetch = origFetch;
  }

  resetNetHandles();
  console.log('failure_injection_test PASS', JSON.stringify(getHandleStats()));
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
