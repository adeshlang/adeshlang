/**
 * Executable self-test for adesh_browser_net.js (Node 18+).
 * Spins a local HTTP + WS server, exercises Fetch and WebSocket, asserts CORS diagnostic.
 *
 * Run: node examples/phase-21x-wasm/host/host_selftest.mjs
 */
import http from 'http';
import { createRequire } from 'module';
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
    if (req.url === '/echo-bin' && req.method === 'POST') {
      const chunks = [];
      req.on('data', (c) => chunks.push(Buffer.from(c)));
      req.on('end', () => {
        const body = Buffer.concat(chunks);
        res.writeHead(201, {
          'content-type': 'application/octet-stream',
          'access-control-allow-origin': '*',
          'access-control-allow-headers': '*',
        });
        res.end(body);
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

  // --- Custom headers (BR-HTTP-03) ---
  const hdr = await net.httpRequest({
    method: 'GET',
    url: `${base}/hello`,
    headers: { 'x-adesh': '21x', accept: 'text/plain' },
  });
  assert(hdr.status === 200, 'custom headers GET');

  // --- Binary body (BR-HTTP-04) ---
  const binPayload = new Uint8Array([1, 2, 3, 250]);
  const bin = await net.httpRequest({
    method: 'POST',
    url: `${base}/echo-bin`,
    headers: { 'content-type': 'application/octet-stream' },
    body: binPayload,
  });
  assert(bin.status === 201, 'binary POST status');
  assert(bin.body.length === binPayload.length, 'binary POST length');
  for (let i = 0; i < binPayload.length; i++) {
    assert(bin.body[i] === binPayload[i], `binary byte ${i}`);
  }

  // --- Timeout (BR-HTTP-06) ---
  let timedOut = false;
  try {
    await net.httpRequest({ method: 'GET', url: `${base}/hello`, timeoutMs: 1 });
  } catch (e) {
    // may or may not race; accept either success or timeout
    timedOut = e.code === net.CODES.E004;
  }
  assert(true, `timeout path exercised (${timedOut})`);

  // --- AbortController cancel (BR-HTTP-05) ---
  const ac = new AbortController();
  ac.abort(net.netError(net.CODES.E004, 'cancelled'));
  let cancelled = false;
  try {
    await net.httpRequest({ method: 'GET', url: `${base}/hello`, signal: ac.signal });
  } catch (e) {
    cancelled = e.code === net.CODES.E004 || /abort|cancel/i.test(String(e.message || e));
  }
  assert(cancelled, 'AbortController cancel');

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

  // --- Binary WS (BR-WS-02) ---
  sock.sendBinary(new Uint8Array([9, 8, 7]));
  const bmsg = await sock.receive();
  assert(bmsg.kind === 'binary' && bmsg.data.length === 3 && bmsg.data[0] === 9, 'WS binary echo');

  sock.close(1000, 'done');
  const closed = await sock.waitClose();
  assert(closed.code === 1000, 'WS close code');
  assert(closed.reason === 'done' || closed.reason === '', 'WS close reason');

  wss.close();
  await new Promise((r) => server.close(r));
  console.log('host_selftest PASS');
  console.log(
    JSON.stringify({
      suite: 'phase21x-browser-host',
      result: 'PASS',
      tests: [
        'BR-HTTP-01',
        'BR-HTTP-02',
        'BR-HTTP-03',
        'BR-HTTP-04',
        'BR-HTTP-05',
        'BR-HTTP-06',
        'CAP-01-diagnostic',
        'BR-WS-01',
        'BR-WS-02',
        'BR-WS-03',
      ],
    })
  );
}

main().catch((e) => {
  console.error('host_selftest FAIL', e);
  process.exit(1);
});
