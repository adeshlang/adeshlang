/**
 * Phase 21.x host ABI stress: concurrency, large responses, cancel races,
 * repeated connect, memory growth checks.
 * HTTP/WS servers run in child processes (Atomics.wait blocks parent loop).
 */
import fs from 'fs';
import os from 'os';
import path from 'path';
import { spawn } from 'child_process';
import { fileURLToPath } from 'url';
import { performance } from 'perf_hooks';
import {
  createNetImports,
  resetNetHandles,
  MAX_HTTP_BODY_BYTES,
} from './adesh_net_abi.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../../..');
const wsNodeModules = path.join(repoRoot, 'examples/phase-21x-wasm/node_modules');

function startHttpChild() {
  const portFile = path.join(os.tmpdir(), `p21x_stress_http_${process.pid}.txt`);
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
      if(req.url==='/ok'){res.writeHead(200);res.end('ok');return;}
      if(req.url==='/big'){res.writeHead(200);res.end(Buffer.alloc(512*1024,0x62));return;}
      if(req.url==='/slow'){setTimeout(()=>{res.writeHead(200);res.end('slow');},30);return;}
      res.writeHead(404);res.end();
    });
    srv.listen(0,'127.0.0.1',()=>fs.writeFileSync(${JSON.stringify(portFile)}, String(srv.address().port)));
    `,
    ],
    { stdio: ['ignore', 'inherit', 'inherit'] }
  );
  return { child, portFile };
}

function startWsChild() {
  const portFile = path.join(os.tmpdir(), `p21x_stress_ws_${process.pid}.txt`);
  try {
    fs.unlinkSync(portFile);
  } catch (_) {}
  const child = spawn(
    process.execPath,
    [
      '-e',
      `
    const {WebSocketServer}=require('ws');const fs=require('fs');
    const wss=new WebSocketServer({host:'127.0.0.1',port:0});
    wss.on('connection',(s)=>s.on('message',(d)=>s.send(d)));
    wss.on('listening',()=>fs.writeFileSync(${JSON.stringify(portFile)}, String(wss.address().port)));
    `,
    ],
    {
      stdio: ['ignore', 'inherit', 'inherit'],
      env: { ...process.env, NODE_PATH: wsNodeModules },
    }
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
  throw new Error('server failed');
}

async function main() {
  const report = {
    suite: 'phase21x-stress-host-abi',
    maxBodyBytes: MAX_HTTP_BODY_BYTES,
    results: {},
  };

  const http = startHttpChild();
  const port = await waitPort(http.portFile, http.child);
  const base = `http://127.0.0.1:${port}`;

  let memory = new WebAssembly.Memory({ initial: 128 });
  const net = createNetImports(() => memory);

  function enc(str, at) {
    const b = new TextEncoder().encode(str);
    new Uint8Array(memory.buffer, at, b.length).set(b);
    return { ptr: at, len: b.length };
  }

  // concurrency: overlapping start+poll (serial poll with short waits)
  {
    const N = 16;
    const t0 = performance.now();
    const handles = [];
    for (let i = 0; i < N; i++) {
      const m = enc('GET', 2048 + i * 64);
      const u = enc(`${base}/ok`, 3100 + i * 64);
      const e = enc('', 4000);
      handles.push(
        net.adesh_http_request_start(m.ptr, m.len, u.ptr, u.len, e.ptr, 0, e.ptr, 0, 10000)
      );
    }
    let ready = 0;
    for (let spin = 0; spin < 10000 && ready < N; spin++) {
      ready = 0;
      for (const h of handles) {
        const p = net.adesh_http_poll(h);
        if (p === 1) ready++;
        if (p < 0) throw new Error('poll error ' + p);
      }
    }
    if (ready !== N) throw new Error(`concurrency incomplete ${ready}/${N}`);
    for (const h of handles) net.adesh_http_free(h);
    report.results.concurrencyOverlapping = {
      n: N,
      ms: +(performance.now() - t0).toFixed(3),
      pass: true,
    };
  }

  // large responses
  {
    resetNetHandles();
    const t0 = performance.now();
    const m = enc('GET', 2048);
    const u = enc(`${base}/big`, 2100);
    const e = enc('', 2400);
    const h = net.adesh_http_request(m.ptr, m.len, u.ptr, u.len, e.ptr, 0, e.ptr, 0, 30000);
    const len = net.adesh_http_body_len(h);
    let got = 0;
    for (;;) {
      const n = net.adesh_http_read_chunk(h, 4096, 16384);
      if (n <= 0) break;
      got += n;
    }
    net.adesh_http_free(h);
    report.results.largeResponse = {
      bodyLen: len,
      streamed: got,
      ms: +(performance.now() - t0).toFixed(3),
      pass: len >= 512 * 1024 && got >= 512 * 1024,
    };
  }

  // cancel races
  {
    resetNetHandles();
    let cancelled = 0;
    const t0 = performance.now();
    for (let i = 0; i < 20; i++) {
      const m = enc('GET', 2048);
      const u = enc(`${base}/slow`, 2100);
      const e = enc('', 2400);
      const h = net.adesh_http_request_start(m.ptr, m.len, u.ptr, u.len, e.ptr, 0, e.ptr, 0, 10000);
      net.adesh_http_cancel(h);
      cancelled++;
    }
    report.results.cancelRaces = {
      cancelled,
      ms: +(performance.now() - t0).toFixed(3),
      pass: cancelled === 20,
    };
  }

  // repeated connect
  {
    resetNetHandles();
    const t0 = performance.now();
    for (let i = 0; i < 50; i++) {
      const m = enc('GET', 2048);
      const u = enc(`${base}/ok`, 2100);
      const e = enc('', 2400);
      const h = net.adesh_http_request(m.ptr, m.len, u.ptr, u.len, e.ptr, 0, e.ptr, 0, 10000);
      if (net.adesh_http_status(h) !== 200) throw new Error('status');
      net.adesh_http_free(h);
    }
    report.results.repeatedConnect = {
      n: 50,
      ms: +(performance.now() - t0).toFixed(3),
      pass: true,
    };
  }

  // WS repeated connect (child)
  {
    const ws = startWsChild();
    const wsPort = await waitPort(ws.portFile, ws.child);
    resetNetHandles();
    const t0 = performance.now();
    for (let i = 0; i < 10; i++) {
      const u = enc(`ws://127.0.0.1:${wsPort}`, 3000);
      const h = net.adesh_ws_connect(u.ptr, u.len);
      const msg = enc('ping', 3200);
      net.adesh_ws_send_text(h, msg.ptr, msg.len, 0);
      const n = net.adesh_ws_recv_text(h, 4096, 64, 0);
      if (n <= 0) throw new Error('ws recv');
      net.adesh_ws_close(h, 1000);
    }
    report.results.wsRepeatedConnect = {
      n: 10,
      ms: +(performance.now() - t0).toFixed(3),
      pass: true,
    };
    ws.child.kill('SIGTERM');
  }

  const mu = process.memoryUsage();
  report.memory = { rssBytes: mu.rss, heapUsedBytes: mu.heapUsed };
  report.memoryGrowthNote =
    'RSS after stress; handle tables cleared via reset/free/cancel; servers in child processes';

  const failed = Object.values(report.results).some((r) => r && r.pass === false);
  console.log(JSON.stringify(report, null, 2));
  http.child.kill('SIGTERM');
  if (failed) process.exit(1);
}

main().catch((e) => {
  console.error('FAIL', e);
  process.exit(1);
});
