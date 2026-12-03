/**
 * Phase 21.x HTTP host ABI microbench (measured, not invented).
 * HTTP server runs in a child process so Atomics.wait does not starve accept.
 */
import fs from 'fs';
import os from 'os';
import path from 'path';
import { spawn } from 'child_process';
import { fileURLToPath } from 'url';
import { performance } from 'perf_hooks';
import { createNetImports, resetNetHandles, MAX_HTTP_BODY_BYTES } from './adesh_net_abi.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function startServerChild() {
  const portFile = path.join(os.tmpdir(), `p21x_bench_port_${process.pid}.txt`);
  try {
    fs.unlinkSync(portFile);
  } catch (_) {}
  const child = spawn(
    process.execPath,
    [
      '-e',
      `
    const http=require('http');const fs=require('fs');
    const srv=http.createServer((req,res)=>{
      let body=''; req.on('data',c=>body+=c);
      req.on('end',()=>{
        if(req.url==='/small'){res.writeHead(200);res.end('ok');return;}
        if(req.url==='/large'){res.writeHead(200);res.end(Buffer.alloc(256*1024,0x61));return;}
        if(req.url==='/echo'&&req.method==='POST'){res.writeHead(200);res.end(body);return;}
        res.writeHead(404);res.end();
      });
    });
    srv.listen(0,'127.0.0.1',()=>fs.writeFileSync(${JSON.stringify(portFile)}, String(srv.address().port)));
    `,
    ],
    { stdio: ['ignore', 'inherit', 'inherit'] }
  );
  return { child, portFile };
}

async function waitPort(portFile, child) {
  for (let i = 0; i < 200; i++) {
    if (fs.existsSync(portFile)) {
      const port = Number(fs.readFileSync(portFile, 'utf8').trim());
      if (port > 0) return port;
    }
    await new Promise((r) => setTimeout(r, 10));
  }
  child.kill();
  throw new Error('bench server failed to start');
}

function encodeInMem(mem, heap, str) {
  const bytes = new TextEncoder().encode(str);
  new Uint8Array(mem.buffer, heap, bytes.length).set(bytes);
  return { ptr: heap, len: bytes.length, next: heap + bytes.length };
}

async function main() {
  const { child, portFile } = startServerChild();
  const port = await waitPort(portFile, child);
  const base = `http://127.0.0.1:${port}`;
  let memory = new WebAssembly.Memory({ initial: 64 });
  const getMemory = () => memory;
  const net = createNetImports(getMemory);

  const iters = Number(process.env.BENCH_ITERS || 40);
  const results = {
    suite: 'phase21x-bench-http',
    maxBodyBytes: MAX_HTTP_BODY_BYTES,
    iters,
    samples: {},
  };

  function timed(name, fn) {
    const times = [];
    for (let i = 0; i < iters; i++) {
      resetNetHandles();
      const t0 = performance.now();
      fn();
      times.push(performance.now() - t0);
    }
    times.sort((a, b) => a - b);
    const sum = times.reduce((a, b) => a + b, 0);
    results.samples[name] = {
      n: iters,
      meanMs: +(sum / iters).toFixed(3),
      p50Ms: +times[Math.floor(iters * 0.5)].toFixed(3),
      p95Ms: +times[Math.floor(iters * 0.95)].toFixed(3),
      minMs: +times[0].toFixed(3),
      maxMs: +times[times.length - 1].toFixed(3),
      throughputOpsPerSec: +((1000 * iters) / sum).toFixed(2),
    };
  }

  timed('sync_get_small', () => {
    let heap = 2048;
    const m = encodeInMem(memory, heap, 'GET');
    heap = m.next;
    const u = encodeInMem(memory, heap, `${base}/small`);
    heap = u.next;
    const empty = encodeInMem(memory, heap, '');
    const h = net.adesh_http_request(
      m.ptr,
      m.len,
      u.ptr,
      u.len,
      empty.ptr,
      0,
      empty.ptr,
      0,
      10000
    );
    if (h <= 0) throw new Error('request failed');
    if (net.adesh_http_status(h) !== 200) throw new Error('bad status');
    net.adesh_http_free(h);
  });

  timed('async_start_poll_small', () => {
    let heap = 2048;
    const m = encodeInMem(memory, heap, 'GET');
    heap = m.next;
    const u = encodeInMem(memory, heap, `${base}/small`);
    heap = u.next;
    const empty = encodeInMem(memory, heap, '');
    const h = net.adesh_http_request_start(
      m.ptr,
      m.len,
      u.ptr,
      u.len,
      empty.ptr,
      0,
      empty.ptr,
      0,
      10000
    );
    let p = 0;
    for (let k = 0; k < 2000; k++) {
      p = net.adesh_http_poll(h);
      if (p !== 0) break;
    }
    if (p !== 1) throw new Error('poll failed ' + p);
    net.adesh_http_free(h);
  });

  timed('sync_get_large_256kib', () => {
    let heap = 2048;
    const m = encodeInMem(memory, heap, 'GET');
    heap = m.next;
    const u = encodeInMem(memory, heap, `${base}/large`);
    heap = u.next;
    const empty = encodeInMem(memory, heap, '');
    const h = net.adesh_http_request(
      m.ptr,
      m.len,
      u.ptr,
      u.len,
      empty.ptr,
      0,
      empty.ptr,
      0,
      30000
    );
    const len = net.adesh_http_body_len(h);
    if (len < 256 * 1024) throw new Error('short body ' + len);
    let read = 0;
    const outPtr = 4096;
    for (;;) {
      const n = net.adesh_http_read_chunk(h, outPtr, 8192);
      if (n <= 0) break;
      read += n;
    }
    if (read < 256 * 1024) throw new Error('short stream ' + read);
    net.adesh_http_free(h);
  });

  const mu = process.memoryUsage();
  results.memory = {
    rssBytes: mu.rss,
    heapUsedBytes: mu.heapUsed,
    externalBytes: mu.external,
  };
  results.notes = {
    path: 'Pooled Worker+SAB sync Fetch (default); request_start/poll async path',
    nativeBaseline:
      'Compare against native std:http loopback in Phase 21 suites — host path pays SAB sync; workers are pooled (ADESH_HTTP_WORKER_POOL)',
    server: 'child-process loopback (required: parent Atomics.wait blocks in-process accept)',
    pool: `ADESH_HTTP_WORKER_POOL=${process.env.ADESH_HTTP_WORKER_POOL || 4}`,
  };

  console.log(JSON.stringify(results, null, 2));
  resetNetHandles();
  child.kill('SIGTERM');
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
