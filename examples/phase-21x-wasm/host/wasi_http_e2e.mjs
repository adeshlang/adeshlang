/**
 * WASI Preview 1/2 HTTP e2e host.
 *
 * Provides:
 *   - wasi_snapshot_preview1.fd_write (stdout)
 *   - env.* Phase 21.x net ABI (Fetch/WS)
 *   - Optional wasi:http-shaped outgoing-handler adapter (Preview 2 semantics)
 *
 * Preview2 builds emit real Component Model binaries (`\0asm` version 0x0d).
 * Node cannot instantiate components directly, so this runner extracts the
 * embedded core module (host-adapted Env fallback) after verifying the
 * component header. A Rust wasmtime component test proves component+HTTP.
 */
import fs from 'fs';
import path from 'path';
import os from 'os';
import { fileURLToPath } from 'url';
import { spawnSync } from 'child_process';
import { createNetImports, resetNetHandles } from './adesh_net_abi.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../../..');

function findAdesh() {
  if (process.env.ADESH) return process.env.ADESH;
  for (const c of [
    path.join(repoRoot, 'target/debug/adesh'),
    path.join(repoRoot, 'target/release/adesh'),
  ]) {
    if (fs.existsSync(c)) return c;
  }
  return null;
}

function compile(adeshBin, src, out, target) {
  const r = spawnSync(adeshBin, ['build', '--target', target, src, '-o', out], {
    encoding: 'utf8',
    cwd: repoRoot,
  });
  if (r.status !== 0) {
    throw new Error(`adesh build failed (${target}):\n${r.stdout}\n${r.stderr}`);
  }
}

function makeWasiFdWrite(getMemory, getStdout) {
  // WASI preview1: fd_write(fd, iovs, iovs_len, nwritten) -> errno
  return (fd, iovsPtr, iovsLen, nwrittenPtr) => {
    const mem = getMemory();
    const view = new DataView(mem.buffer);
    let written = 0;
    for (let i = 0; i < (iovsLen >>> 0); i++) {
      const base = (iovsPtr >>> 0) + i * 8;
      const ptr = view.getUint32(base, true);
      const len = view.getUint32(base + 4, true) >>> 0;
      if (len > 0 && ptr + len <= mem.buffer.byteLength) {
        const bytes = new Uint8Array(mem.buffer, ptr >>> 0, len);
        if (fd === 1 || fd === 2) {
          getStdout().value += new TextDecoder().decode(bytes);
        }
      }
      written += len;
    }
    view.setUint32(nwrittenPtr >>> 0, written >>> 0, true);
    return 0;
  };
}

/** wasi:http-shaped outgoing-handler thin adapter over env net imports. */
function createWasiHttpAdapter(net) {
  return {
    'wasi:http/outgoing-handler': {
      handle: (
        methodPtr,
        methodLen,
        urlPtr,
        urlLen,
        hdrPtr,
        hdrLen,
        bodyPtr,
        bodyLen,
        timeoutMs
      ) =>
        net.adesh_http_request(
          methodPtr,
          methodLen,
          urlPtr,
          urlLen,
          hdrPtr,
          hdrLen,
          bodyPtr,
          bodyLen,
          timeoutMs
        ),
    },
    'adesh:phase21x/outgoing-handler': {
      handle: (...a) => net.adesh_http_request(...a),
    },
    'adesh:phase21x/types': {
      poll: (h) => net.adesh_http_poll(h),
      status: (h) => net.adesh_http_status(h),
      'body-len': (h) => net.adesh_http_body_len(h),
      free: (h) => net.adesh_http_free(h),
    },
  };
}

/** Read unsigned LEB128; returns [value, nextOffset]. */
function readLeb128(buf, offset) {
  let result = 0;
  let shift = 0;
  let pos = offset;
  while (pos < buf.length) {
    const byte = buf[pos++];
    result |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) break;
    shift += 7;
  }
  return [result >>> 0, pos];
}

/**
 * If `bytes` is a Component (version 0x0d), extract the first embedded core
 * module for the Node Env host-adapted fallback. Otherwise return as-is.
 */
function maybeExtractCoreModule(bytes) {
  if (bytes.length < 8) throw new Error('wasm too short');
  if (bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d) {
    throw new Error('missing \\0asm magic');
  }
  const version = bytes[4] | (bytes[5] << 8) | (bytes[6] << 16) | (bytes[7] << 24);
  if (version === 1) return { core: bytes, isComponent: false };
  // Component versions: 0x0d (legacy) or 0x0001000d (layer=1) — low byte 0x0d.
  if ((version & 0xff) !== 0x0d) throw new Error(`unsupported wasm version ${version}`);
  let off = 8;
  while (off < bytes.length) {
    const id = bytes[off++];
    const [size, next] = readLeb128(bytes, off);
    off = next;
    // Component section id 1 = core:module (payload is a core module).
    if (id === 1) {
      const core = bytes.subarray(off, off + size);
      if (core.length < 8 || core[4] !== 0x01) {
        throw new Error('component module section is not a core module');
      }
      return { core: Buffer.from(core), isComponent: true };
    }
    off += size;
  }
  throw new Error('component binary has no embedded core module');
}

async function runWasi(wasmPath, { preview2 = false } = {}) {
  resetNetHandles();
  const raw = fs.readFileSync(wasmPath);
  const { core: bytes, isComponent } = maybeExtractCoreModule(raw);
  if (preview2 && !isComponent) {
    console.warn('warn: preview2 output was core module (expected component)');
  }
  if (preview2 && isComponent) {
    console.log('detected Component Model binary (\\0asm version 0x0d); using embedded core for Node host-adapted fallback');
  }
  let memory = new WebAssembly.Memory({ initial: 2 });
  let heap = 2048;
  const stdout = { value: '' };
  const getMemory = () => memory;
  const net = createNetImports(getMemory);
  const imports = {
    wasi_snapshot_preview1: {
      fd_write: makeWasiFdWrite(getMemory, () => stdout),
    },
    env: {
      ...net,
      // Some WASI hybrids also expect print helpers under env.
      print_f64: (x) => {
        stdout.value += String(x);
      },
      print_str: (ptr, len) => {
        stdout.value += new TextDecoder().decode(
          new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0)
        );
      },
      alloc: (len) => {
        const need = heap + (len >>> 0);
        while (need > memory.buffer.byteLength) memory.grow(1);
        const p = heap;
        heap += len >>> 0;
        return p;
      },
    },
  };
  if (preview2) {
    Object.assign(imports, createWasiHttpAdapter(net));
  }
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  memory = instance.exports.memory;
  if (typeof instance.exports.main === 'function') instance.exports.main();
  else if (typeof instance.exports.run === 'function') instance.exports.run();
  else throw new Error('no main/run export');
  return stdout.value;
}

async function main() {
  const adeshBin = findAdesh();
  if (!adeshBin) {
    console.error('SKIP: adesh binary missing');
    process.exit(0);
  }

  const srcP1 = path.join(repoRoot, 'examples/phase-21x-wasi/host-http-get/main.adesh');
  const outP1 = path.join(os.tmpdir(), 'p21x_wasi_p1_http.wasm');
  compile(adeshBin, srcP1, outP1, 'wasm32-wasi');
  const out1 = await runWasi(outP1, { preview2: false });
  if (!out1.includes('status=') || !out1.includes('200') || !out1.includes('hello-adesh')) {
    throw new Error(`WASI-P1 unexpected stdout: ${JSON.stringify(out1)}`);
  }
  console.log('WASI-HTTP-01 PASS', JSON.stringify(out1.trim()));

  const srcP2 = path.join(repoRoot, 'examples/phase-21x-wasi/host-http-p2/main.adesh');
  const outP2 = path.join(os.tmpdir(), 'p21x_wasi_p2_http.wasm');
  compile(adeshBin, srcP2, outP2, 'wasm32-wasi-preview2');
  const out2 = await runWasi(outP2, { preview2: true });
  if (!out2.includes('status=') || !out2.includes('200')) {
    throw new Error(`WASI-P2 unexpected stdout: ${JSON.stringify(out2)}`);
  }
  console.log('WASI-HTTP-P2-01 PASS', JSON.stringify(out2.trim()));

  // Async poll path (await = start + poll-until-ready)
  const pollSrc = path.join(os.tmpdir(), 'p21x_wasi_poll.adesh');
  fs.writeFileSync(
    pollSrc,
    `async fn main() {
  let h = await __host_http_request_start("GET", "data:text/plain,poll-ok");
  print("status=");
  print(__host_http_status(h));
  print(" body=");
  print(__host_http_body(h));
}
`
  );
  const pollWasm = path.join(os.tmpdir(), 'p21x_wasi_poll.wasm');
  compile(adeshBin, pollSrc, pollWasm, 'wasm32-wasi-preview2');
  const outPoll = await runWasi(pollWasm, { preview2: true });
  if (!outPoll.includes('status=') || !outPoll.includes('200') || !outPoll.includes('poll-ok')) {
    throw new Error(`WASI poll unexpected: ${JSON.stringify(outPoll)}`);
  }
  console.log('WASI-HTTP-P2-02 PASS', JSON.stringify(outPoll.trim()));

  // Prove Preview2 output is a Component binary (magic/version).
  const p2bytes = fs.readFileSync(outP2);
  if (
    p2bytes.length < 8 ||
    p2bytes[0] !== 0x00 ||
    p2bytes[1] !== 0x61 ||
    p2bytes[2] !== 0x73 ||
    p2bytes[3] !== 0x6d ||
    p2bytes[4] !== 0x0d
  ) {
    throw new Error(
      `expected Component header \\0asm with version low-byte 0x0d, got ${Array.from(p2bytes.subarray(0, 8))}`
    );
  }
  console.log('WASI-HTTP-P2-COMPONENT-01 PASS component header ok');

  console.log(
    JSON.stringify({
      suite: 'phase21x-wasi-http-e2e',
      result: 'PASS',
      mode: 'component-encoded preview2 + host-adapted Env fallback',
      tests: [
        'WASI-HTTP-01',
        'WASI-HTTP-P2-01',
        'WASI-HTTP-P2-02',
        'WASI-HTTP-P2-COMPONENT-01',
      ],
    })
  );
  resetNetHandles();
}

main().catch((e) => {
  console.error('FAIL', e);
  process.exit(1);
});
