/**
 * Phase 22.2 — Real compiled AdeshLang `.wasm` execution in headless Chromium via Playwright.
 *
 * Compiles AdeshLang source files to `wasm32-unknown-unknown`, serves them over
 * a local HTTP server, and executes the actual `.wasm` modules inside Chromium
 * using `AdeshBrowserNet.createBrowserWasmEnv` + JSPI (`WebAssembly.promising`).
 */
import { chromium } from 'playwright';
import http from 'http';
import fs from 'fs';
import os from 'os';
import path from 'path';
import { fileURLToPath } from 'url';
import { spawnSync } from 'child_process';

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
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'p22_browser_wasm_'));
  const cases = [
    { name: 'std_http_get', src: 'examples/phase-21x-wasm/adesh/std_http_get.adesh', expect: 'status=200body=std-http-ok' },
    { name: 'async_loop_await', src: 'examples/phase-21x-wasm/adesh/async_loop_await.adesh', expect: 'count=3' },
    { name: 'http_concurrent', src: 'examples/phase-21x-wasm/adesh/http_concurrent_requests.adesh', expect: 's1=200s2=200' },
    { name: 'http_cancel', src: 'examples/phase-21x-wasm/adesh/host_http_cancel.adesh', expect: 'cancelled=1' },
  ];

  for (const c of cases) {
    compileAdesh(adesh, c.src, path.join(tmpDir, `${c.name}.wasm`));
  }

  const server = http.createServer((req, res) => {
    const urlPath = (req.url || '/').split('?')[0];
    if (urlPath === '/test.html') {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(`<!DOCTYPE html><html><body>
        <script src="/adesh_browser_net.js"></script>
        <script>
          window.__runWasmCase = async (wasmUrl) => {
            let memory = null;
            let stdout = '';
            const bridge = AdeshBrowserNet.createBrowserWasmEnv(() => memory, (s) => { stdout += s; });
            const resp = await fetch(wasmUrl);
            const bytes = await resp.arrayBuffer();
            const { instance } = await WebAssembly.instantiate(bytes, { env: bridge.env });
            memory = instance.exports.memory;
            const entry = bridge.jspiAvailable ? WebAssembly.promising(instance.exports.main) : instance.exports.main;
            await entry();
            return { stdout, stats: bridge.getStats(), jspi: bridge.jspiAvailable };
          };
        </script>
      </body></html>`);
      return;
    }
    if (urlPath === '/adesh_browser_net.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      fs.createReadStream(path.join(root, 'host/adesh_browser_net.js')).pipe(res);
      return;
    }
    if (urlPath.startsWith('/wasm/')) {
      const file = path.join(tmpDir, path.basename(urlPath));
      if (fs.existsSync(file)) {
        res.writeHead(200, { 'content-type': 'application/wasm' });
        fs.createReadStream(file).pipe(res);
        return;
      }
    }
    res.writeHead(404);
    res.end('not found');
  });

  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const port = server.address().port;

  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${port}/test.html`, { waitUntil: 'networkidle' });

    for (const c of cases) {
      const res = await page.evaluate(
        (url) => window.__runWasmCase(url),
        `http://127.0.0.1:${port}/wasm/${c.name}.wasm`
      );
      const norm = res.stdout.replace(/\s+/g, '');
      if (!norm.includes(c.expect)) {
        throw new Error(`[${c.name}] expected ${c.expect}, got ${JSON.stringify(res)}`);
      }
      if (res.stats.activeHttp !== 0 || res.stats.activeWs !== 0) {
        throw new Error(`[${c.name}] leaked handles in browser: ${JSON.stringify(res.stats)}`);
      }
      console.log(`browser_wasm PASS: ${c.name} (jspi=${res.jspi})`);
    }
    console.log(JSON.stringify({ suite: 'phase22-2-browser-wasm-e2e', passed: cases.length, failed: 0 }));
  } finally {
    await browser.close();
    await new Promise((r) => server.close(r));
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
