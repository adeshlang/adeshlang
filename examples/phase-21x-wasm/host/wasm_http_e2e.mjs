/**
 * End-to-end: compile AdeshLang → WASM Env → adesh_http_get_status → real fetch().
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

function syncHttpGetStatus(url) {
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
  return Atomics.load(i32, 1) | 0;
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

async function instantiateAndRun(wasmPath, expectedStatus) {
  const bytes = fs.readFileSync(wasmPath);
  let memory = new WebAssembly.Memory({ initial: 1 });
  let heap = 2048;
  let stdout = '';

  const imports = {
    env: {
      print_f64: (x) => {
        stdout += String(x);
      },
      print_str: (ptr, len) => {
        const buf = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
        stdout += new TextDecoder('utf-8').decode(buf);
      },
      alloc: (len) => {
        const p = heap;
        heap += len;
        return p;
      },
      concat2: (p1, l1, p2, l2) => {
        const out = heap;
        heap += l1 + l2;
        new Uint8Array(memory.buffer, out, l1).set(new Uint8Array(memory.buffer, p1, l1));
        new Uint8Array(memory.buffer, out + l1, l2).set(new Uint8Array(memory.buffer, p2, l2));
        return out;
      },
      file_write_str: () => {},
      date_op: () => 0,
      adesh_http_get_status: (ptr, len) => {
        const u8 = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
        const url = new TextDecoder('utf-8').decode(u8);
        return syncHttpGetStatus(url);
      },
    },
  };

  const { instance } = await WebAssembly.instantiate(bytes, imports);
  memory = instance.exports.memory;
  if (typeof instance.exports.main !== 'function') {
    throw new Error('WASM module missing exports.main');
  }
  instance.exports.main();
  const normalized = stdout.replace(/\s+/g, '');
  if (!normalized.includes(`status=${expectedStatus}`)) {
    throw new Error(`unexpected stdout: ${JSON.stringify(stdout)} (expected status=${expectedStatus})`);
  }
  return stdout;
}

async function main() {
  const adeshBin = findAdesh();
  if (!adeshBin) {
    console.error('wasm_http_e2e SKIP: adesh binary not found (build with cargo build -p adeshlang)');
    process.exit(0);
  }

  // --- Case 1: data: URL (no server) ---
  const srcData = path.join(hostDir, '../adesh/host_http_get_status.adesh');
  const outData = path.join(os.tmpdir(), 'phase21x_host_http_data.wasm');
  await compileWasm(adeshBin, srcData, outData);
  const out1 = await instantiateAndRun(outData, 200);
  console.log('BR-HTTP-HOST-01 PASS', JSON.stringify(out1.trim()));

  // --- Case 2: local HTTP server in a child process ---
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
  const srcHttp = path.join(os.tmpdir(), 'phase21x_host_http_live.adesh');
  fs.writeFileSync(
    srcHttp,
    `fn main() {\n  let status = __host_http_get_status("${url}");\n  print("status=");\n  print(status);\n}\n`
  );
  const outHttp = path.join(os.tmpdir(), 'phase21x_host_http_live.wasm');
  try {
    await compileWasm(adeshBin, srcHttp, outHttp);
    const out2 = await instantiateAndRun(outHttp, 200);
    console.log('BR-HTTP-HOST-02 PASS', JSON.stringify(out2.trim()));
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
      tests: ['BR-HTTP-HOST-01', 'BR-HTTP-HOST-02'],
    })
  );
}

main().catch((e) => {
  console.error('wasm_http_e2e FAIL', e);
  process.exit(1);
});
