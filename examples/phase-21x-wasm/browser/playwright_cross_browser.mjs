/**
 * Phase 23 — Cross-Browser Playwright Certification (Chromium, Firefox, WebKit).
 *
 * Tests real browser engines against local HTTP + WebSocket + cross-origin servers:
 *  - Fetch (GET, POST JSON, custom headers, 256 KiB large response)
 *  - HTTP streaming (`httpRequestStream` + ReadableStream)
 *  - Request cancellation (`AbortController`)
 *  - WebSocket lifecycle (text + binary Uint8Array echo + clean close)
 *  - Real cross-origin CORS rejection (`WASM-NET-E003`)
 *  - JSPI availability & real compiled AdeshLang `.wasm` execution
 */
import { chromium, firefox, webkit } from 'playwright';
import http from 'http';
import fs from 'fs';
import os from 'os';
import path from 'path';
import { fileURLToPath } from 'url';
import { spawnSync } from 'child_process';
import { WebSocketServer } from 'ws';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');
const repoRoot = path.resolve(__dirname, '../../..');

function findAdesh() {
  if (process.env.ADESH) return process.env.ADESH;
  const exe = process.platform === 'win32' ? 'adesh.exe' : 'adesh';
  for (const c of [
    path.join(repoRoot, 'target/debug', exe),
    path.join(repoRoot, 'target/release', exe),
  ]) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error('adesh binary not found');
}

function compileAdesh(adeshBin, srcRel, outPath) {
  const src = path.join(repoRoot, srcRel);
  const r = spawnSync(adeshBin, ['build', '--target', 'wasm32-unknown-unknown', src, '-o', outPath], {
    encoding: 'utf8',
    cwd: repoRoot,
  });
  if (r.status !== 0) {
    throw new Error(`compile failed for ${srcRel}:\n${r.stdout}\n${r.stderr}`);
  }
}

async function main() {
  const adesh = findAdesh();
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'p23_xbrowser_'));

  const stdHttpWasm = path.join(tmpDir, 'std_http_get.wasm');
  const helloWasm = path.join(tmpDir, 'hello.wasm');
  const helloSrc = path.join(tmpDir, 'hello.adesh');
  fs.writeFileSync(helloSrc, 'fn main() { print("wasm-sync-ok"); }\n');
  compileAdesh(adesh, 'examples/phase-21x-wasm/adesh/std_http_get.adesh', stdHttpWasm);
  const rHello = spawnSync(adesh, ['build', '--target', 'wasm32-unknown-unknown', helloSrc, '-o', helloWasm], {
    encoding: 'utf8',
    cwd: repoRoot,
  });
  if (rHello.status !== 0) throw new Error(rHello.stderr);

  // Primary HTTP server (same origin)
  const mainServer = http.createServer((req, res) => {
    const u = (req.url || '/').split('?')[0];
    if (u === '/app.html') {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(`<!DOCTYPE html><html><body><script src="/adesh_browser_net.js"></script></body></html>`);
      return;
    }
    if (u === '/adesh_browser_net.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      fs.createReadStream(path.join(root, 'host/adesh_browser_net.js')).pipe(res);
      return;
    }
    if (u === '/wasm/std_http_get.wasm') {
      res.writeHead(200, { 'content-type': 'application/wasm' });
      fs.createReadStream(stdHttpWasm).pipe(res);
      return;
    }
    if (u === '/wasm/hello.wasm') {
      res.writeHead(200, { 'content-type': 'application/wasm' });
      fs.createReadStream(helloWasm).pipe(res);
      return;
    }
    if (u === '/large') {
      res.writeHead(200, { 'content-type': 'application/octet-stream' });
      res.end(Buffer.alloc(256 * 1024, 0x41));
      return;
    }
    if (u === '/echo' && req.method === 'POST') {
      let body = '';
      req.on('data', (c) => (body += c));
      req.on('end', () => {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ok: true, got: body, hdr: req.headers['x-adesh'] || '' }));
      });
      return;
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise((r) => mainServer.listen(0, '127.0.0.1', r));
  const mainPort = mainServer.address().port;

  // Cross-origin server WITHOUT CORS headers (triggers real browser CORS block)
  const corsServer = http.createServer((_req, res) => {
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('blocked-cross-origin');
  });
  await new Promise((r) => corsServer.listen(0, '127.0.0.1', r));
  const corsPort = corsServer.address().port;

  // Real local WebSocket echo server (text + binary)
  const wss = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((r) => wss.once('listening', r));
  const wsPort = wss.address().port;
  wss.on('connection', (ws) => {
    ws.on('message', (data, isBinary) => {
      ws.send(data, { binary: isBinary });
    });
  });

  const report = { suite: 'phase23-cross-browser', engines: {} };

  try {
    for (const key of ['http_proxy', 'https_proxy', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'all_proxy']) {
      delete process.env[key];
    }
    for (const [engineName, launcher] of [
      ['chromium', chromium],
      ['firefox', firefox],
      ['webkit', webkit],
    ]) {
      const launchOpts = { headless: true };
      if (engineName === 'firefox') {
        launchOpts.firefoxUserPrefs = { 'network.proxy.type': 0 };
      }
      const browser = await launcher.launch(launchOpts);
      try {
        const page = await browser.newPage();
        page.on('pageerror', (err) => console.error(`[${engineName} pageerror]`, err));
        await page.goto(`http://127.0.0.1:${mainPort}/app.html`, { waitUntil: 'load' });
        await page.waitForFunction(() => Boolean(window.AdeshBrowserNet), null, { timeout: 5000 });

        const res = await page.evaluate(
          async ({ mainPort, corsPort, wsPort }) => {
            const ABN = window.AdeshBrowserNet;
            const jspi =
              typeof WebAssembly !== 'undefined' &&
              typeof WebAssembly.Suspending === 'function' &&
              typeof WebAssembly.promising === 'function';

            // 1. POST JSON + custom header
            const postRes = await ABN.httpRequest({
              method: 'POST',
              url: `http://127.0.0.1:${mainPort}/echo`,
              headers: { 'x-adesh': 'p23' },
              body: '{"v":23}',
            });
            const postJson = JSON.parse(new TextDecoder().decode(postRes.body));
            if (!postJson.ok || postJson.hdr !== 'p23') throw new Error('post mismatch');

            // 2. Large 256 KiB streaming response
            let streamedBytes = 0;
            const streamRes = await ABN.httpRequestStream(
              { method: 'GET', url: `http://127.0.0.1:${mainPort}/large` },
              (chunk) => {
                streamedBytes += chunk.byteLength;
              }
            );
            if (streamedBytes !== 256 * 1024 || streamRes.status !== 200) {
              throw new Error('stream size mismatch: ' + streamedBytes);
            }

            // 3. Cancellation via AbortController
            const ac = new AbortController();
            ac.abort();
            let cancelOk = false;
            try {
              await ABN.httpRequest({ url: `http://127.0.0.1:${mainPort}/large`, signal: ac.signal });
            } catch (e) {
              cancelOk = e.code === 'WASM-NET-E004' && e.aborted === true;
            }
            if (!cancelOk) throw new Error('cancel failed');

            // 4. Real cross-origin CORS block
            let corsCode = '';
            try {
              await ABN.httpRequest({ url: `http://127.0.0.1:${corsPort}/` });
            } catch (e) {
              corsCode = e.code || String(e);
            }
            if (corsCode !== 'WASM-NET-E003') {
              throw new Error('expected WASM-NET-E003 for real CORS block, got: ' + corsCode);
            }

            // 5. WebSocket text + binary echo
            const sock = new ABN.AdeshWebSocket(`ws://127.0.0.1:${wsPort}`);
            await sock.waitOpen();
            sock.sendText('p23-text');
            const r1 = await sock.receive();
            if (r1.kind !== 'text' || r1.data !== 'p23-text') throw new Error('ws text mismatch');
            sock.sendBinary(new Uint8Array([1, 2, 3, 4]));
            const r2 = await sock.receive();
            if (r2.kind !== 'binary' || r2.data.length !== 4 || r2.data[3] !== 4) {
              throw new Error('ws binary mismatch');
            }
            sock.close(1000, 'done');
            await sock.waitClose();

            // 6. Real compiled AdeshLang .wasm execution
            let wasmOut = '';
            let mem = null;
            const bridge = ABN.createBrowserWasmEnv(() => mem, (s) => {
              wasmOut += s;
            });
            const wasmUrl = jspi
              ? `http://127.0.0.1:${mainPort}/wasm/std_http_get.wasm`
              : `http://127.0.0.1:${mainPort}/wasm/hello.wasm`;
            const wbytes = await (await fetch(wasmUrl)).arrayBuffer();
            const { instance } = await WebAssembly.instantiate(wbytes, { env: bridge.env });
            mem = instance.exports.memory;
            const entry = jspi ? WebAssembly.promising(instance.exports.main) : instance.exports.main;
            await entry();

            return {
              jspi,
              streamedBytes,
              corsCode,
              wasmOut: wasmOut.replace(/\s+/g, ''),
              stats: bridge.getStats(),
            };
          },
          { mainPort, corsPort, wsPort }
        );

        report.engines[engineName] = { status: 'BEHAVIOR_VERIFIED', ...res };
        console.log(`cross_browser PASS: ${engineName} (jspi=${res.jspi}, wasmOut=${res.wasmOut})`);
      } finally {
        await browser.close();
      }
    }
    console.log(JSON.stringify(report, null, 2));
  } finally {
    await new Promise((r) => mainServer.close(r));
    await new Promise((r) => corsServer.close(r));
    wss.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
