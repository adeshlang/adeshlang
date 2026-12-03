/**
 * End-to-end: compile AdeshLang → WASM Env → sync Fetch host imports → real fetch().
 *
 * Covers:
 *   BR-HTTP-HOST-01  __host_http_get_status + data: URL
 *   BR-HTTP-HOST-02  __host_http_get_status + loopback HTTP
 *   BR-HTTP-HOST-03  __host_http_get_text   + data: URL body
 *   BR-HTTP-HOST-04  __host_http_get_text   + loopback HTTP body
 *
 * Uses Worker + SharedArrayBuffer + Atomics.wait so the sync WASM import can
 * complete without JSPI.
 *
 * Run from repo root:
 *   node examples/phase-21x-wasm/host/wasm_http_e2e.mjs
 * Or after cargo build:
 *   ADESH=./target/debug/adesh node examples/phase-21x-wasm/host/wasm_http_e2e.mjs
 */
import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';
import { Worker } from 'worker_threads';
import { spawn, spawnSync } from 'child_process';
import os from 'os';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../../..');
const hostDir = __dirname;

function findAdesh() {
  if (process.env.ADESH) return process.env.ADESH;
  const candidates = [
    path.join(repoRoot, 'target/debug/adesh'),
    path.join(repoRoot, 'target/release/adesh'),
    'adesh',
  ];
  for (const c of candidates) {
    if (c === 'adesh') return c;
    if (fs.existsSync(c)) return c;
  }
  return null;
}

function syncHttpGet(url) {
  const sab = new SharedArrayBuffer(65536);
  const i32 = new Int32Array(sab);
  Atomics.store(i32, 0, 0);
  const worker = new Worker(path.join(hostDir, 'sync_http_worker.mjs'), {
    workerData: { sab },
  });
  worker.postMessage({ url, method: 'GET' });
  const wait = Atomics.wait(i32, 0, 0, 30000);
  worker.terminate();
  if (wait === 'timed-out' || Atomics.load(i32, 0) !== 1) {
    const errLen = Atomics.load(i32, 2) >>> 0;
    const errBytes = new Uint8Array(sab, 16, Math.min(errLen, 1024));
    const errMsg = new TextDecoder().decode(errBytes);
    throw new Error(`[WASM-NET-E004] sync fetch failed: ${errMsg || wait}`);
  }
  const status = Atomics.load(i32, 1) | 0;
  const bodyLen = Atomics.load(i32, 2) >>> 0;
  const body = new Uint8Array(sab, 16, bodyLen).slice();
  return { status, body };
}

async function compileWasm(adeshBin, srcPath, outWasm) {
  const r = spawnSync(
    adeshBin,
    ['build', '--target', 'wasm32-unknown-unknown', srcPath, '-o', outWasm],
    { encoding: 'utf8', cwd: repoRoot }
  );
  if (r.status !== 0) {
    throw new Error(
      `adesh build failed (status=${r.status}):\n${r.stdout || ''}\n${r.stderr || ''}`
    );
  }
  return outWasm;
}

function makeImports(memoryRef, heapRef) {
  return {
    env: {
      print_f64: (x) => {
        heapRef.stdout += String(x);
      },
      print_str: (ptr, len) => {
        const buf = new Uint8Array(memoryRef.memory.buffer, ptr >>> 0, len >>> 0);
        heapRef.stdout += new TextDecoder('utf-8').decode(buf);
      },
      alloc: (len) => {
        const p = heapRef.heap;
        heapRef.heap += len;
        return p;
      },
      concat2: (p1, l1, p2, l2) => {
        const out = heapRef.heap;
        heapRef.heap += l1 + l2;
        new Uint8Array(memoryRef.memory.buffer, out, l1).set(
          new Uint8Array(memoryRef.memory.buffer, p1, l1)
        );
        new Uint8Array(memoryRef.memory.buffer, out + l1, l2).set(
          new Uint8Array(memoryRef.memory.buffer, p2, l2)
        );
        return out;
      },
      file_write_str: () => {},
      date_op: () => 0,
      adesh_http_get_status: (ptr, len) => {
        const u8 = new Uint8Array(memoryRef.memory.buffer, ptr >>> 0, len >>> 0);
        const url = new TextDecoder('utf-8').decode(u8);
        return syncHttpGet(url).status;
      },
      adesh_http_get_text: (urlPtr, urlLen, outPtr, outCap) => {
        const u8 = new Uint8Array(memoryRef.memory.buffer, urlPtr >>> 0, urlLen >>> 0);
        const url = new TextDecoder('utf-8').decode(u8);
        const { body } = syncHttpGet(url);
        const n = Math.min(body.length, outCap >>> 0);
        new Uint8Array(memoryRef.memory.buffer, outPtr >>> 0, n).set(body.subarray(0, n));
        return n | 0;
      },
    },
  };
}

async function instantiateAndRun(wasmPath, expectSubstring) {
  const bytes = fs.readFileSync(wasmPath);
  const memoryRef = { memory: new WebAssembly.Memory({ initial: 1 }) };
  const heapRef = { heap: 2048, stdout: '' };
  const imports = makeImports(memoryRef, heapRef);

  const { instance } = await WebAssembly.instantiate(bytes, imports);
  memoryRef.memory = instance.exports.memory;
  if (typeof instance.exports.main !== 'function') {
    throw new Error('WASM module missing exports.main');
  }
  instance.exports.main();
  const normalized = heapRef.stdout.replace(/\s+/g, '');
  const expectNorm = expectSubstring.replace(/\s+/g, '');
  if (!normalized.includes(expectNorm)) {
    throw new Error(
      `unexpected stdout: ${JSON.stringify(heapRef.stdout)} (expected substring ${JSON.stringify(expectSubstring)})`
    );
  }
  return heapRef.stdout;
}

async function main() {
  const adeshBin = findAdesh();
  if (!adeshBin) {
    console.error('wasm_http_e2e SKIP: adesh binary not found (build with cargo build -p adeshlang)');
    process.exit(0);
  }

  // --- Case 1: status via data: URL ---
  const srcData = path.join(hostDir, '../adesh/host_http_get_status.adesh');
  const outData = path.join(os.tmpdir(), 'phase21x_host_http_data.wasm');
  await compileWasm(adeshBin, srcData, outData);
  const out1 = await instantiateAndRun(outData, 'status=200');
  console.log('BR-HTTP-HOST-01 PASS', JSON.stringify(out1.trim()));

  // --- Case 3: text body via data: URL ---
  const srcText = path.join(hostDir, '../adesh/host_http_get_text.adesh');
  const outText = path.join(os.tmpdir(), 'phase21x_host_http_text.wasm');
  await compileWasm(adeshBin, srcText, outText);
  const out3 = await instantiateAndRun(outText, 'body=hello-adesh');
  console.log('BR-HTTP-HOST-03 PASS', JSON.stringify(out3.trim()));

  // --- Cases 2 + 4: local HTTP server in a child process ---
  // Atomics.wait blocks this thread, so the server cannot live here.
  const portFile = path.join(os.tmpdir(), `phase21x_http_port_${process.pid}.txt`);
  try {
    fs.unlinkSync(portFile);
  } catch (_) {}
  const serverScript = `
    const http = require('http');
    const fs = require('fs');
    const srv = http.createServer((req, res) => {
      if (req.url === '/hello') {
        res.writeHead(200, { 'content-type': 'text/plain', 'access-control-allow-origin': '*' });
        res.end('hello-adesh');
        return;
      }
      res.writeHead(404);
      res.end();
    });
    srv.listen(0, '127.0.0.1', () => {
      fs.writeFileSync(${JSON.stringify(portFile)}, String(srv.address().port));
    });
  `;
  const child = spawn(process.execPath, ['-e', serverScript], {
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  let port = null;
  for (let i = 0; i < 100; i++) {
    if (fs.existsSync(portFile)) {
      port = Number(fs.readFileSync(portFile, 'utf8').trim());
      if (Number.isFinite(port) && port > 0) break;
    }
    await new Promise((r) => setTimeout(r, 20));
  }
  if (!port) {
    child.kill('SIGKILL');
    throw new Error('test HTTP server failed to publish port');
  }
  const url = `http://127.0.0.1:${port}/hello`;
  try {
    const srcHttp = path.join(os.tmpdir(), 'phase21x_host_http_live.adesh');
    fs.writeFileSync(
      srcHttp,
      `fn main() {\n  let status = __host_http_get_status("${url}");\n  print("status=");\n  print(status);\n}\n`
    );
    const outHttp = path.join(os.tmpdir(), 'phase21x_host_http_live.wasm');
    await compileWasm(adeshBin, srcHttp, outHttp);
    const out2 = await instantiateAndRun(outHttp, 'status=200');
    console.log('BR-HTTP-HOST-02 PASS', JSON.stringify(out2.trim()));

    const srcHttpText = path.join(os.tmpdir(), 'phase21x_host_http_live_text.adesh');
    fs.writeFileSync(
      srcHttpText,
      `fn main() {\n  print("body=");\n  print(__host_http_get_text("${url}"));\n}\n`
    );
    const outHttpText = path.join(os.tmpdir(), 'phase21x_host_http_live_text.wasm');
    await compileWasm(adeshBin, srcHttpText, outHttpText);
    const out4 = await instantiateAndRun(outHttpText, 'body=hello-adesh');
    console.log('BR-HTTP-HOST-04 PASS', JSON.stringify(out4.trim()));
  } finally {
    child.kill('SIGTERM');
    try {
      fs.unlinkSync(portFile);
    } catch (_) {}
  }

  console.log(
    JSON.stringify({
      suite: 'phase21x-wasm-http-e2e',
      result: 'PASS',
      tests: ['BR-HTTP-HOST-01', 'BR-HTTP-HOST-02', 'BR-HTTP-HOST-03', 'BR-HTTP-HOST-04'],
    })
  );
}

main().catch((e) => {
  console.error('wasm_http_e2e FAIL', e);
  process.exit(1);
});
