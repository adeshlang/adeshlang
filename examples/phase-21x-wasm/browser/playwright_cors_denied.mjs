/**
 * Playwright CORS diagnostic (BR-HTTP-07).
 */
import { chromium } from 'playwright';
import http from 'http';
import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');

const server = http.createServer((req, res) => {
  const rel = decodeURIComponent((req.url || '/').split('?')[0]).replace(/^\//, '') || 'browser/cors-denied/index.html';
  const file = path.join(root, rel);
  if (!file.startsWith(root) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
    res.writeHead(404); res.end('missing'); return;
  }
  const ct = file.endsWith('.html') ? 'text/html; charset=utf-8' : 'text/javascript; charset=utf-8';
  res.writeHead(200, { 'content-type': ct });
  fs.createReadStream(file).pipe(res);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.goto(`http://127.0.0.1:${port}/browser/cors-denied/index.html`, { waitUntil: 'networkidle' });
await page.waitForFunction(() => document.title === 'PASS' || document.title === 'FAIL', null, { timeout: 15000 });
const title = await page.title();
const text = await page.locator('#log').innerText();
await browser.close();
await new Promise((r) => server.close(r));
if (title !== 'PASS') { console.error('FAIL', text); process.exit(1); }
console.log('playwright_cors_denied PASS');
console.log(JSON.stringify({ suite: 'BR-HTTP-07-browser', result: 'PASS' }));
