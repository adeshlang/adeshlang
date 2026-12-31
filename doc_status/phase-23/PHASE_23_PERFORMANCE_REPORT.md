# Phase 23 — Performance & Stress Benchmark Report

**Date:** 2026-12-04  

## HTTP Host ABI Benchmark (`examples/phase-21x-wasm/host/bench_http.mjs`, `iters=40`, `ADESH_HTTP_WORKER_POOL=4`)

| Workload | Samples | Mean (ms) | p50 (ms) | p95 (ms) | Throughput (ops/s) |
| --- | --- | --- | --- | --- | --- |
| `sync_get_small` | 40 | 136.844 | 138.322 | 208.809 | 7.31 |
| `async_start_poll_small` | 40 | 140.754 | 134.898 | 196.647 | 7.10 |
| `sync_get_large_256kib` | 40 | 160.187 | 149.540 | 236.591 | 6.24 |

Memory after benchmark: `rssBytes = 152,301,568`, `heapUsedBytes = 15,358,016`.

## Stress Suite (`examples/phase-21x-wasm/host/stress_host_abi.mjs`)

- `concurrencyOverlapping` (16 requests): `457.804 ms` — PASS
- `largeResponse` (524,288 bytes streamed): `115.892 ms` — PASS
- `cancelRaces` (20 cancellations): `41.702 ms` — PASS
- `repeatedConnect` (50 sequential HTTP): `1809.804 ms` — PASS
- `wsRepeatedConnect` (10 WebSocket cycles): `1031.956 ms` — PASS
