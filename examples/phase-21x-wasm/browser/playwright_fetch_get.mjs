/**
 * Playwright headless Chrome execution of the Fetch GET HTML harness.
 * Run from repo root:
 *   node examples/phase-21x-wasm/browser/playwright_fetch_get.mjs
 */
import { chromium } from 'playwright';
import http from 'http';
import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');

function contentType(p) {
  if (p.endsWith('.html')) return 'text/html; charset=utf-8';
  if (p.endsWith('.js')) return 'text/javascript; charset=utf-8';
  return 'application/octet-stream';
}

const server = http.createServer((req, res) => {
  const rel = decodeURIComponent((req.url || '/').split('?')[0]).replace(/^\//, '') || 'browser/fetch-get/index.html';
  const file = path.join(root, rel);
  if (!file.startsWith(root) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
    res.writeHead(404);
    res.end('missing');
    return;
  }
  res.writeHead(200, { 'content-type': contentType(file) });
  fs.createReadStream(file).pipe(res);
});

await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
const url = `http://127.0.0.1:${port}/browser/fetch-get/index.html`;

const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.goto(url, { waitUntil: 'networkidle' });
await page.waitForFunction(() => document.title === 'PASS' || document.title === 'FAIL', null, {
  timeout: 15_000,
});
const title = await page.title();
const text = await page.locator('#log').innerText();
await browser.close();
await new Promise((r) => server.close(r));

if (title !== 'PASS') {
  console.error('playwright_fetch_get FAIL', text);
  process.exit(1);
}
console.log('playwright_fetch_get PASS');
console.log(JSON.stringify({ suite: 'BR-HTTP-01-browser', result: 'PASS' }));
