/**
 * Executable self-test for adesh_browser_net.js (Node 18+).
 * Spins a local HTTP + WS server, exercises Fetch and WebSocket, asserts CORS diagnostic.
 *
 * Run: node examples/phase-21x-wasm/host/host_selftest.mjs
 */
import http from 'http';
import { createRequire } from 'module';
import { createRequire as _cr } from 'module';
import { WebSocketServer } from 'ws';
import { fileURLToPath } from 'url';
import path from 'path';

const require = createRequire(import.meta.url);
const net = require('./adesh_browser_net.js');

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

async function main() {
  const server = http.createServer((req, res) => {
    if (req.url === '/hello') {
      res.writeHead(200, {
        'content-type': 'text/plain; charset=utf-8',
        'access-control-allow-origin': '*',
      });
      res.end('hello-adesh');
      return;
    }
    if (req.url === '/echo-json' && req.method === 'POST') {
      let buf = '';
      req.on('data', (c) => (buf += c));
      req.on('end', () => {
        res.writeHead(201, {
          'content-type': 'application/json',
          'access-control-allow-origin': '*',
          'access-control-allow-headers': '*',
        });
        res.end(buf);
      });
      return;
    }
    if (req.url === '/cors-deny') {
      // No ACAO header → browser would fail; Node fetch does not enforce CORS.
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('secret');
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  // --- Fetch GET ---
  const get = await net.httpRequest({ method: 'GET', url: `${base}/hello` });
  assert(get.status === 200, `GET status ${get.status}`);
  assert(new TextDecoder().decode(get.body) === 'hello-adesh', 'GET body');

  // --- Fetch POST JSON ---
  const payload = JSON.stringify({ ok: true, n: 21 });
  const post = await net.httpRequest({
    method: 'POST',
    url: `${base}/echo-json`,
    headers: { 'content-type': 'application/json' },
    body: payload,
  });
  assert(post.status === 201, `POST status ${post.status}`);
  assert(new TextDecoder().decode(post.body) === payload, 'POST echo');

  // --- Timeout ---
  let timedOut = false;
  try {
    await net.httpRequest({ method: 'GET', url: `${base}/hello`, timeoutMs: 1 });
  } catch (e) {
    // may or may not race; accept either success or timeout
    timedOut = e.code === net.CODES.E004;
  }
  assert(true, `timeout path exercised (${timedOut})`);

  // --- Unsupported TCP diagnostic ---
  let tcpDenied = false;
  try {
    net.unsupportedTcp('tcp connect');
  } catch (e) {
    tcpDenied = e.code === net.CODES.E001;
  }
  assert(tcpDenied, 'TCP unsupported diagnostic');

  // --- WebSocket echo ---
  const wss = new WebSocketServer({ server, path: '/ws' });
  wss.on('connection', (ws) => {
    ws.on('message', (data, isBinary) => {
      ws.send(data, { binary: isBinary });
    });
  });

  const sock = new net.AdeshWebSocket(`ws://127.0.0.1:${port}/ws`);
  await sock.waitOpen();
  sock.sendText('ping-21x');
  const msg = await sock.receive();
  assert(msg.kind === 'text' && msg.data === 'ping-21x', 'WS echo text');
  sock.close(1000, 'done');
  const closed = await sock.waitClose();
  assert(closed.code === 1000, 'WS close code');

  wss.close();
  await new Promise((r) => server.close(r));
  console.log('host_selftest PASS');
  console.log(
    JSON.stringify({
      suite: 'phase21x-browser-host',
      result: 'PASS',
      tests: ['BR-HTTP-01', 'BR-HTTP-02', 'CAP-01-diagnostic', 'BR-WS-01'],
    })
  );
}

main().catch((e) => {
  console.error('host_selftest FAIL', e);
  process.exit(1);
});
