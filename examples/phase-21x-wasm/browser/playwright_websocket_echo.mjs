/**
 * Playwright WebSocket echo (BR-WS-01).
 * Spins HTTP+WS server, serves websocket-echo/index.html, drives __adeshRunWs.
 */
import { chromium } from 'playwright';
import http from 'http';
import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';
import { WebSocketServer } from 'ws';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');

function contentType(p) {
  if (p.endsWith('.html')) return 'text/html; charset=utf-8';
  if (p.endsWith('.js')) return 'text/javascript; charset=utf-8';
  return 'application/octet-stream';
}

const server = http.createServer((req, res) => {
  const rel = decodeURIComponent((req.url || '/').split('?')[0]).replace(/^\//, '') || 'browser/websocket-echo/index.html';
  const file = path.join(root, rel);
  if (!file.startsWith(root) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
    res.writeHead(404);
    res.end('missing');
    return;
  }
  res.writeHead(200, { 'content-type': contentType(file) });
  fs.createReadStream(file).pipe(res);
});

const wss = new WebSocketServer({ server, path: '/ws' });
wss.on('connection', (ws) => {
  ws.on('message', (data, isBinary) => ws.send(data, { binary: !!isBinary }));
});

await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
const pageUrl = `http://127.0.0.1:${port}/browser/websocket-echo/index.html`;
const wsUrl = `ws://127.0.0.1:${port}/ws`;

const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.goto(pageUrl, { waitUntil: 'networkidle' });
await page.evaluate(async (u) => {
  await window.__adeshRunWs(u);
}, wsUrl);
await page.waitForFunction(() => document.title === 'PASS' || document.title === 'FAIL', null, {
  timeout: 15_000,
});
const title = await page.title();
const text = await page.locator('#log').innerText();
await browser.close();
wss.close();
await new Promise((r) => server.close(r));

if (title !== 'PASS') {
  console.error('playwright_websocket_echo FAIL', text);
  process.exit(1);
}
console.log('playwright_websocket_echo PASS');
console.log(JSON.stringify({ suite: 'BR-WS-01-browser', result: 'PASS' }));
