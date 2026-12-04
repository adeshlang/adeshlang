/**
 * Persistent Worker owning a WebSocket for sync WASM imports.
 * SAB: [0]=state (0 pending, 1 ok, 2 err), [1]=nbytes; payload at offset 16.
 */
import { parentPort, workerData } from 'worker_threads';
import { createRequire } from 'module';

const require = createRequire(import.meta.url);
const { sab, url } = workerData;
const i32 = new Int32Array(sab);
const bytes = new Uint8Array(sab);
const queue = [];
let recvWaiting = false;

function signalOk(n) {
  Atomics.store(i32, 1, n | 0);
  Atomics.store(i32, 0, 1);
  Atomics.notify(i32, 0);
}

function signalErr(msg) {
  const enc = new TextEncoder().encode(String(msg));
  const n = Math.min(enc.length, bytes.length - 16);
  bytes.set(enc.subarray(0, n), 16);
  Atomics.store(i32, 1, n | 0);
  Atomics.store(i32, 0, 2);
  Atomics.notify(i32, 0);
}

function deliver(buf) {
  const n = Math.min(buf.length, bytes.length - 16);
  bytes.set(buf.subarray(0, n), 16);
  signalOk(n);
}

try {
  const WebSocketCtor = require('ws');
  const sock = new WebSocketCtor(url);
  sock.on('open', () => signalOk(0));
  sock.on('error', (e) => signalErr(e && e.message ? e.message : e));
  sock.on('message', (data, isBinary) => {
    const buf = Buffer.isBuffer(data)
      ? data
      : Buffer.from(isBinary ? data : String(data));
    if (recvWaiting) {
      recvWaiting = false;
      deliver(buf);
    } else {
      if (queue.length >= 1024) queue.shift(); // bounded receive buffer
      queue.push(buf);
    }
  });

  parentPort.on('message', (msg) => {
    try {
      if (msg.op === 'send') {
        if (msg.binary && msg.data) {
          sock.send(Buffer.from(msg.data));
        } else {
          sock.send(msg.text);
        }
        return;
      }
      if (msg.op === 'recv') {
        if (queue.length) {
          deliver(queue.shift());
          return;
        }
        recvWaiting = true;
        return;
      }
      if (msg.op === 'close') {
        try {
          sock.close(msg.code || 1000);
        } catch (_) {}
      }
    } catch (e) {
      signalErr(e && e.message ? e.message : e);
    }
  });
} catch (e) {
  signalErr(e && e.message ? e.message : e);
}
