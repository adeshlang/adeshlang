# Phase 21.x Benchmarks (measured)

**Date:** 2026-12-03  
**Branch:** `cursor/phase-21x-async-host-abi-366f`  
**Host:** Linux cloud agent VM, Node.js v22, debug `adesh` binary  
**Harness:** `examples/phase-21x-wasm/host/bench_http.mjs` + `stress_host_abi.mjs`  
**Rule:** Numbers below are from a real run — not invented.

## How to reproduce

```bash
cargo build -p adeshlang --bin adesh
cd examples/phase-21x-wasm && npm ci
BENCH_ITERS=20 NODE_PATH=./node_modules node host/bench_http.mjs
NODE_PATH=./node_modules node host/stress_host_abi.mjs
```

Loopback HTTP/WS servers run in **child processes** (parent `Atomics.wait` would otherwise block accept).

## HTTP host ABI latency / throughput

### Before (per-request `new Worker` + `terminate`)

Captured earlier on this branch (`BENCH_ITERS=20`):

| Sample | n | mean ms | p50 ms | p95 ms | ops/s |
|--------|---|--------:|-------:|-------:|------:|
| `sync_get_small` (Worker+SAB) | 20 | 53.933 | 51.229 | 76.029 | 18.54 |
| `async_start_poll_small` | 20 | 49.241 | 49.113 | 52.043 | 20.31 |
| `sync_get_large_256kib` (+ chunk stream) | 20 | 50.738 | 50.583 | 56.802 | 19.71 |

### After (long-lived pool, `ADESH_HTTP_WORKER_POOL` default 4)

Re-measured 2026-12-03 (`BENCH_ITERS=20`):

| Sample | n | mean ms | p50 ms | p95 ms | ops/s |
|--------|---|--------:|-------:|-------:|------:|
| `sync_get_small` (pooled Worker+SAB) | 20 | 38.813 | 38.237 | 43.978 | 25.76 |
| `async_start_poll_small` | 20 | 37.930 | 37.668 | 42.375 | 26.36 |
| `sync_get_large_256kib` (+ chunk stream) | 20 | 40.959 | 40.409 | 46.228 | 24.41 |

Memory after bench (Node `process.memoryUsage()`):

| Metric | Bytes |
|--------|------:|
| RSS | 145,735,680 |
| heapUsed | 9,904,304 |
| external | 11,184,354 |

Max retained HTTP body on host: **8 MiB** (`MAX_HTTP_BODY_BYTES`).

### Notes vs native baseline

- Native `std:http` loopback (Phase 21 interpreter/JIT) typically completes sub-millisecond to low-ms GETs on the same machine class; it does not pay Worker/SAB sync.
- The WASM Env host path now **reuses a long-lived HTTP Worker pool** (`acquire`/`release`; cancel poisons + replaces). Pool size from `ADESH_HTTP_WORKER_POOL` (default 4). Measured mean latency dropped ~28% vs per-request spawn on the same harness.
- JSPI (`WebAssembly.Suspending`) is feature-detected in the loader; this measurement run used the pooled Worker+SAB path (JSPI unavailable on this Node).

## Stress results

Captured from `stress_host_abi.mjs`:

| Scenario | Detail | ms | PASS |
|----------|--------|---:|:----:|
| Concurrent overlapping `request_start`+`poll` | n=16 | 283.669 | yes |
| Large response 512 KiB + `read_chunk` stream | bodyLen=524288 | 65.624 | yes |
| Cancel races | cancelled=20 | 26.247 | yes |
| Repeated HTTP connect | n=50 | 2418.988 | yes |
| Repeated WebSocket connect/echo | n=10 | 406.482 | yes |

Post-stress memory: RSS **113,352,704** bytes; heapUsed **7,701,504** bytes.

## Raw JSON artifacts

Re-run harnesses and paste into CI logs; representative JSON is also produced on stdout by the scripts above.
