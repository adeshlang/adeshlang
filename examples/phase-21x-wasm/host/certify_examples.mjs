/**
 * Phase 22.2 — Reproducible WASM & WASI Example Certification Runner.
 *
 * Discovers, compiles, validates, executes, and verifies expected behavior
 * for all AdeshLang-native examples in examples/phase-21x-wasm/adesh and
 * examples/phase-21x-wasi.
 */
import fs from 'fs';
import os from 'os';
import path from 'path';
import { fileURLToPath } from 'url';
import { spawnSync } from 'child_process';
import { createNetImports, resetNetHandles, getHandleStats } from './adesh_net_abi.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../../..');

function findAdesh() {
  if (process.env.ADESH) return process.env.ADESH;
  const exe = process.platform === 'win32' ? 'adesh.exe' : 'adesh';
  for (const c of [
    path.join(repoRoot, 'target/debug', exe),
    path.join(repoRoot, 'target/release', exe),
  ]) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error('adesh binary not found; run `cargo build --bin adesh`');
}

function makeWasiFdWrite(getMemory, getStdout) {
  return (fd, iovsPtr, iovsLen, nwrittenPtr) => {
    const mem = getMemory();
    const view = new DataView(mem.buffer);
    let written = 0;
    for (let i = 0; i < (iovsLen >>> 0); i++) {
      const base = (iovsPtr >>> 0) + i * 8;
      const ptr = view.getUint32(base, true);
      const len = view.getUint32(base + 4, true) >>> 0;
      if (len > 0 && ptr + len <= mem.buffer.byteLength && (fd === 1 || fd === 2)) {
        getStdout().value += new TextDecoder().decode(new Uint8Array(mem.buffer, ptr >>> 0, len));
      }
      written += len;
    }
    view.setUint32(nwrittenPtr >>> 0, written >>> 0, true);
    return 0;
  };
}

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

function extractCoreFromComponent(bytes) {
  if (bytes[4] === 0x01) return { core: bytes, isComponent: false };
  let off = 8;
  while (off < bytes.length) {
    const id = bytes[off++];
    const [size, next] = readLeb128(bytes, off);
    off = next;
    if (id === 1) {
      return { core: Buffer.from(bytes.subarray(off, off + size)), isComponent: true };
    }
    off += size;
  }
  throw new Error('component has no core module');
}

async function runCore(bytes, isWasi) {
  resetNetHandles();
  let memory = new WebAssembly.Memory({ initial: 2 });
  let heap = 2048;
  const stdoutRef = { value: '' };
  const getMemory = () => memory;
  const net = createNetImports(getMemory);
  const imports = isWasi
    ? {
        wasi_snapshot_preview1: { fd_write: makeWasiFdWrite(getMemory, () => stdoutRef) },
        env: { ...net },
      }
    : {
        env: {
          print_f64: (x) => { stdoutRef.value += String(x); },
          print_str: (ptr, len) => {
            stdoutRef.value += new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0));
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
  return stdoutRef.value;
}

const CASES = [
  // Browser WASM Env examples
  { name: 'host_http_get_status', src: 'examples/phase-21x-wasm/adesh/host_http_get_status.adesh', target: 'wasm32-unknown-unknown', expect: 'status=200' },
  { name: 'host_http_get_text', src: 'examples/phase-21x-wasm/adesh/host_http_get_text.adesh', target: 'wasm32-unknown-unknown', expect: 'body=hello-adesh' },
  { name: 'host_http_await_poll', src: 'examples/phase-21x-wasm/adesh/host_http_await_poll.adesh', target: 'wasm32-unknown-unknown', expect: 'status=200' },
  { name: 'host_http_stream', src: 'examples/phase-21x-wasm/adesh/host_http_stream.adesh', target: 'wasm32-unknown-unknown', expect: 'n=19' },
  { name: 'host_http_cancel', src: 'examples/phase-21x-wasm/adesh/host_http_cancel.adesh', target: 'wasm32-unknown-unknown', expect: 'cancelled=1' },
  { name: 'std_http_get', src: 'examples/phase-21x-wasm/adesh/std_http_get.adesh', target: 'wasm32-unknown-unknown', expect: 'status=200' },
  { name: 'async_fn_two_awaits', src: 'examples/phase-21x-wasm/adesh/async_fn_two_awaits.adesh', target: 'wasm32-unknown-unknown', expect: 'live=21s1=200s2=200' },
  { name: 'http_custom_headers_json', src: 'examples/phase-21x-wasm/adesh/http_custom_headers_json.adesh', target: 'wasm32-unknown-unknown', expect: 'status=200' },
  { name: 'http_concurrent_requests', src: 'examples/phase-21x-wasm/adesh/http_concurrent_requests.adesh', target: 'wasm32-unknown-unknown', expect: 's1=200s2=200' },
  { name: 'async_loop_await', src: 'examples/phase-21x-wasm/adesh/async_loop_await.adesh', target: 'wasm32-unknown-unknown', expect: 'count=3' },
  { name: 'nested_async_calls', src: 'examples/phase-21x-wasm/adesh/nested_async_calls.adesh', target: 'wasm32-unknown-unknown', expect: 'total=400' },
  // WASI examples
  { name: 'wasi_hello_p1', src: 'examples/phase-21x-wasi/hello-p1/main.adesh', target: 'wasm32-unknown-wasi', expect: 'hello-wasi-p1sum=42' },
  { name: 'wasi_host_http_get', src: 'examples/phase-21x-wasi/host-http-get/main.adesh', target: 'wasm32-unknown-wasi', expect: 'status=200' },
  { name: 'wasi_host_http_p2', src: 'examples/phase-21x-wasi/host-http-p2/main.adesh', target: 'wasm32-wasi-preview2', expect: 'status=200' },
  { name: 'wasi_p2_component_run', src: 'examples/phase-21x-wasi/p2-component-run/main.adesh', target: 'wasm32-wasi-preview2', expect: 'p2-status=200' },
  // Expected compile-time capability diagnostics
  { name: 'wasi_unsupported_tcp', src: 'examples/phase-21x-wasi/unsupported-tcp/main.adesh', target: 'wasm32-unknown-wasi', expectDiag: 'WASI-NET-E001' },
  { name: 'wasi_unsupported_http_net', src: 'examples/phase-21x-wasi/unsupported-http/main.adesh', target: 'wasm32-unknown-wasi', expectDiag: 'WASI-NET-E001' },
];

async function main() {
  const adesh = findAdesh();
  const report = {
    suite: 'phase22-2-example-certification',
    nodeVersion: process.version,
    adeshBin: adesh,
    results: [],
    passed: 0,
    failed: 0,
  };

  for (const c of CASES) {
    const srcPath = path.join(repoRoot, c.src);
    const outPath = path.join(os.tmpdir(), `p22_cert_${c.name}.wasm`);
    const entry = {
      name: c.name,
      src: c.src,
      target: c.target,
      compile: 'PENDING',
      validate: 'PENDING',
      execute: 'PENDING',
      status: 'FAILED',
      actual: '',
    };

    try {
      const r = spawnSync(adesh, ['build', '--target', c.target, srcPath, '-o', outPath], {
        encoding: 'utf8',
        cwd: repoRoot,
      });
      const combined = `${r.stdout || ''}${r.stderr || ''}`;

      if (c.expectDiag) {
        if (r.status !== 0 && combined.includes(c.expectDiag)) {
          entry.compile = 'DIAG_EXPECTED';
          entry.validate = 'N/A';
          entry.execute = 'N/A';
          entry.status = 'BEHAVIOR_VERIFIED';
          entry.actual = c.expectDiag;
          report.passed++;
        } else {
          entry.actual = `expected ${c.expectDiag}, got status=${r.status}: ${combined}`;
          report.failed++;
        }
        report.results.push(entry);
        continue;
      }

      if (r.status !== 0) {
        entry.compile = 'FAILED';
        entry.actual = combined;
        report.failed++;
        report.results.push(entry);
        continue;
      }
      entry.compile = 'COMPILED';

      const raw = fs.readFileSync(outPath);
      const isP2 = c.target === 'wasm32-wasi-preview2';
      const { core, isComponent } = extractCoreFromComponent(raw);
      if (isP2 && !isComponent) {
        throw new Error('expected component version 0x0d');
      }
      if (!WebAssembly.validate(core)) {
        throw new Error('WebAssembly.validate(core) returned false');
      }
      entry.validate = 'VALIDATED';

      const out = await runCore(core, c.target.includes('wasi'));
      entry.execute = 'EXECUTED';
      entry.actual = out.trim();
      const normOut = out.replace(/\s+/g, '');
      const normExp = c.expect.replace(/\s+/g, '');
      if (normOut.includes(normExp)) {
        entry.status = 'BEHAVIOR_VERIFIED';
        report.passed++;
      } else {
        entry.status = 'FAILED';
        entry.actual = `expected ${c.expect}, got ${JSON.stringify(out)}`;
        report.failed++;
      }
    } catch (e) {
      entry.status = 'FAILED';
      entry.actual = String(e && e.message ? e.message : e);
      report.failed++;
    }
    report.results.push(entry);
  }

  resetNetHandles();
  console.log(JSON.stringify(report, null, 2));
  if (report.failed > 0) {
    process.exit(1);
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
