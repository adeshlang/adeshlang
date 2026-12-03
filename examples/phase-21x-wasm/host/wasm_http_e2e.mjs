/**
 * End-to-end Phase 21.x host net ABI: HTTP methods/body + WebSocket.
 */
import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';
import { spawn, spawnSync } from 'child_process';
import os from 'os';
import { createNetImports, resetNetHandles } from './adesh_net_abi.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../../..');
const hostDir = __dirname;

function findAdesh() {
  if (process.env.ADESH) return process.env.ADESH;
  for (const c of [
    path.join(repoRoot, 'target/debug/adesh'),
    path.join(repoRoot, 'target/release/adesh'),
    'adesh',
  ]) {
    if (c === 'adesh' || fs.existsSync(c)) return c;
  }
  return null;
}

async function compileWasm(adeshBin, srcPath, outWasm) {
  const r = spawnSync(
    adeshBin,
    ['build', '--target', 'wasm32-unknown-unknown', srcPath, '-o', outWasm],
    { encoding: 'utf8', cwd: repoRoot }
  );
  if (r.status !== 0) {
    throw new Error(`adesh build failed:\n${r.stdout || ''}\n${r.stderr || ''}`);
  }
}

async function runWasm(wasmPath, expectSub) {
  resetNetHandles();
  const bytes = fs.readFileSync(wasmPath);
  let memory = new WebAssembly.Memory({ initial: 2 });
  let heap = 2048;
  let stdout = '';
  const getMemory = () => memory;
  const net = createNetImports(getMemory);
  const imports = {
    env: {
      print_f64: (x) => {
        stdout += String(x);
      },
      print_str: (ptr, len) => {
        stdout += new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0));
      },
      alloc: (len) => {
        const need = heap + (len >>> 0);
        while (need > memory.buffer.byteLength) memory.grow(1);
        const p = heap;
        heap += len >>> 0;
        return p;
      },
      concat2: () => 0,
      file_write_str: () => {},
      date_op: () => 0,
      ...net,
    },
  };
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  memory = instance.exports.memory;
  instance.exports.main();
  const norm = stdout.replace(/\s+/g, '');
  if (!norm.includes(expectSub.replace(/\s+/g, ''))) {
    throw new Error(`unexpected stdout ${JSON.stringify(stdout)} expected ${expectSub}`);
  }
  return stdout;
}

async function main() {
  const adeshBin = findAdesh();
  if (!adeshBin) {
    console.error('SKIP: adesh binary missing');
    process.exit(0);
  }

  // Status via data URL
  const srcStatus = path.join(hostDir, '../adesh/host_http_get_status.adesh');
  const outStatus = path.join(os.tmpdir(), 'p21x_status.wasm');
  await compileWasm(adeshBin, srcStatus, outStatus);
  console.log('BR-HTTP-HOST-01 PASS', JSON.stringify((await runWasm(outStatus, 'status=200')).trim()));

  // Text body via data URL
  const srcText = path.join(hostDir, '../adesh/host_http_get_text.adesh');
  const outText = path.join(os.tmpdir(), 'p21x_text.wasm');
  await compileWasm(adeshBin, srcText, outText);
  console.log('BR-HTTP-HOST-03 PASS', JSON.stringify((await runWasm(outText, 'body=hello-adesh')).trim()));

  // Live HTTP server (child) for GET/POST
  const portFile = path.join(os.tmpdir(), `p21x_port_${process.pid}.txt`);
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
        if(req.url==='/hello'){res.writeHead(200,{'content-type':'text/plain'});res.end('hello-adesh');return;}
        if(req.url==='/echo' && req.method==='POST'){res.writeHead(200,{'content-type':'text/plain'});res.end('echo:'+body);return;}
        res.writeHead(404);res.end();
      });
    });
    srv.listen(0,'127.0.0.1',()=>fs.writeFileSync(${JSON.stringify(portFile)}, String(srv.address().port)));
    `,
    ],
    { stdio: ['ignore', 'inherit', 'inherit'] }
  );
  let port = null;
  for (let i = 0; i < 100; i++) {
    if (fs.existsSync(portFile)) {
      port = Number(fs.readFileSync(portFile, 'utf8').trim());
      if (port > 0) break;
    }
    await new Promise((r) => setTimeout(r, 20));
  }
  if (!port) {
    child.kill();
    throw new Error('http server failed');
  }
  try {
    const url = `http://127.0.0.1:${port}/hello`;
    const liveStatus = path.join(os.tmpdir(), 'p21x_live_status.adesh');
    fs.writeFileSync(
      liveStatus,
      `fn main() {\n  let status = __host_http_get_status("${url}");\n  print("status="); print(status);\n}\n`
    );
    const liveStatusWasm = path.join(os.tmpdir(), 'p21x_live_status.wasm');
    await compileWasm(adeshBin, liveStatus, liveStatusWasm);
    console.log('BR-HTTP-HOST-02 PASS', JSON.stringify((await runWasm(liveStatusWasm, 'status=200')).trim()));

    const liveText = path.join(os.tmpdir(), 'p21x_live_text.adesh');
    fs.writeFileSync(
      liveText,
      `fn main() {\n  print("body="); print(__host_http_get_text("${url}"));\n}\n`
    );
    const liveTextWasm = path.join(os.tmpdir(), 'p21x_live_text.wasm');
    await compileWasm(adeshBin, liveText, liveTextWasm);
    console.log('BR-HTTP-HOST-04 PASS', JSON.stringify((await runWasm(liveTextWasm, 'body=hello-adesh')).trim()));

    const postUrl = `http://127.0.0.1:${port}/echo`;
    const postSrc = path.join(os.tmpdir(), 'p21x_post.adesh');
    fs.writeFileSync(
      postSrc,
      `fn main() {\n  let h = __host_http_request("POST", "${postUrl}", "ping");\n  print("status="); print(__host_http_status(h));\n  print(" body="); print(__host_http_body(h));\n}\n`
    );
    const postWasm = path.join(os.tmpdir(), 'p21x_post.wasm');
    await compileWasm(adeshBin, postSrc, postWasm);
    console.log(
      'BR-HTTP-HOST-05 PASS',
      JSON.stringify((await runWasm(postWasm, 'status=200body=echo:ping')).trim())
    );
  } finally {
    child.kill('SIGTERM');
  }

  // WebSocket echo in a child process — Atomics.wait blocks this thread's event
  // loop, so an in-process WebSocketServer cannot complete the handshake.
  const wsPortFile = path.join(os.tmpdir(), `p21x_ws_port_${process.pid}.txt`);
  try {
    fs.unlinkSync(wsPortFile);
  } catch (_) {}
  // `ws` lives in examples/phase-21x-wasm/node_modules (parent of host/).
  const wsNodeModules = path.join(repoRoot, 'examples/phase-21x-wasm/node_modules');
  const wsChild = spawn(
    process.execPath,
    [
      '-e',
      `
    const {WebSocketServer}=require('ws');
    const fs=require('fs');
    const wss=new WebSocketServer({host:'127.0.0.1',port:0});
    wss.on('connection',(s)=>s.on('message',(d)=>s.send(d)));
    wss.on('listening',()=>fs.writeFileSync(${JSON.stringify(wsPortFile)}, String(wss.address().port)));
    `,
    ],
    {
      stdio: ['ignore', 'inherit', 'inherit'],
      cwd: hostDir,
      env: { ...process.env, NODE_PATH: wsNodeModules },
    }
  );
  let wsPort = null;
  for (let i = 0; i < 100; i++) {
    if (fs.existsSync(wsPortFile)) {
      wsPort = Number(fs.readFileSync(wsPortFile, 'utf8').trim());
      if (wsPort > 0) break;
    }
    await new Promise((r) => setTimeout(r, 20));
  }
  if (!wsPort) {
    wsChild.kill();
    throw new Error('ws server failed');
  }
  try {
    const wsSrc = path.join(os.tmpdir(), 'p21x_ws.adesh');
    fs.writeFileSync(
      wsSrc,
      `fn main() {\n  let h = __host_ws_connect("ws://127.0.0.1:${wsPort}");\n  __host_ws_send(h + 0, "hello-ws");\n  print("msg="); print(__host_ws_recv(h + 0));\n  __host_ws_close(h + 0);\n}\n`
    );
    const wsWasm = path.join(os.tmpdir(), 'p21x_ws.wasm');
    await compileWasm(adeshBin, wsSrc, wsWasm);
    console.log('BR-WS-HOST-01 PASS', JSON.stringify((await runWasm(wsWasm, 'msg=hello-ws')).trim()));
  } finally {
    wsChild.kill('SIGTERM');
  }

  // Await / poll path
  const awaitSrc = path.join(hostDir, '../adesh/host_http_await_poll.adesh');
  const awaitWasm = path.join(os.tmpdir(), 'p21x_await.wasm');
  await compileWasm(adeshBin, awaitSrc, awaitWasm);
  console.log(
    'BR-HTTP-AWAIT-01 PASS',
    JSON.stringify((await runWasm(awaitWasm, 'status=200body=await-ok')).trim())
  );

  // async fn state machine: two awaits + local live across await
  const smSrc = path.join(hostDir, '../adesh/async_fn_two_awaits.adesh');
  const smWasm = path.join(os.tmpdir(), 'p21x_async_sm.wasm');
  await compileWasm(adeshBin, smSrc, smWasm);
  console.log(
    'BR-HTTP-ASYNC-SM-01 PASS',
    JSON.stringify((await runWasm(smWasm, 'live=21s1=200s2=200')).trim())
  );

  // Streaming chunk read
  const streamSrc = path.join(hostDir, '../adesh/host_http_stream.adesh');
  const streamWasm = path.join(os.tmpdir(), 'p21x_stream.wasm');
  await compileWasm(adeshBin, streamSrc, streamWasm);
  console.log(
    'BR-HTTP-STREAM-01 PASS',
    JSON.stringify((await runWasm(streamWasm, 'n=')).trim())
  );

  // std:http OOP
  const stdSrc = path.join(hostDir, '../adesh/std_http_get.adesh');
  const stdWasm = path.join(os.tmpdir(), 'p21x_std_http.wasm');
  await compileWasm(adeshBin, stdSrc, stdWasm);
  console.log(
    'BR-HTTP-STD-01 PASS',
    JSON.stringify((await runWasm(stdWasm, 'status=200body=std-http-ok')).trim())
  );

  // Cancel
  const cancelSrc = path.join(hostDir, '../adesh/host_http_cancel.adesh');
  const cancelWasm = path.join(os.tmpdir(), 'p21x_cancel.wasm');
  await compileWasm(adeshBin, cancelSrc, cancelWasm);
  console.log(
    'BR-HTTP-CANCEL-01 PASS',
    JSON.stringify((await runWasm(cancelWasm, 'cancelled=1')).trim())
  );

  console.log(
    JSON.stringify({
      suite: 'phase21x-wasm-http-e2e',
      result: 'PASS',
      tests: [
        'BR-HTTP-HOST-01',
        'BR-HTTP-HOST-02',
        'BR-HTTP-HOST-03',
        'BR-HTTP-HOST-04',
        'BR-HTTP-HOST-05',
        'BR-WS-HOST-01',
        'BR-HTTP-AWAIT-01',
        'BR-HTTP-ASYNC-SM-01',
        'BR-HTTP-STREAM-01',
        'BR-HTTP-STD-01',
        'BR-HTTP-CANCEL-01',
      ],
    })
  );
  resetNetHandles();
}

main().catch((e) => {
  console.error('FAIL', e);
  process.exit(1);
});
