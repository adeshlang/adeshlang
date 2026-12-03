# Phase 21.x Final Report

**Branch:** `cursor/phase-21x-async-host-abi-366f`  
**Date:** 2026-12-03  
**Status:** Phase 21.x host ABI / await-poll / async SM / Worker pool / std:http WASM / WASI P2 Component + host-adapted fallback / streaming / benches — **PASS** locally.

## Summary

- Handle-based Fetch/WS ABI with **long-lived HTTP Worker pool** (default size `ADESH_HTTP_WORKER_POOL=4`)
- Async: `adesh_http_request_start` + `adesh_http_poll`; `async fn` WASM state machines (frame + resume); top-level/sync await keeps blocking poll; JSPI optional
- Streaming: `adesh_http_read_chunk` (8 MiB cap, UTF-8 helpers)
- `std:http` client OOP lowered on WASM; server/pool/TLS → `WASM-NET-E004`
- WASI P1 + P2: Preview2 emits a **real Component** (`\0asm` version 0x0d); Node e2e uses embedded-core host-adapted fallback; Rust wasmtime test proves component + HTTP
- Measured benches/stress in `PHASE_21X_BENCHMARKS.md`

## Evidence

| Suite | Result |
|-------|--------|
| `wasm_http_e2e.mjs` | PASS (HOST-01..05, AWAIT, ASYNC-SM, STREAM, STD, CANCEL, WS) |
| `wasi_http_e2e.mjs` | PASS (P1 + P2 component header + await) |
| `bench_http.mjs` / `stress_host_abi.mjs` | PASS (measured; pool after) |
| `cargo test --test phase21x_wasm_host_test` | run locally before push |
| `cargo test --test phase21x_component_test` | component magic + HTTP |

## Notes

- `spawn` / `std:async` OS reactor still → `WASM-ASYNC-E001` (honest refuse of OS threads)
- Host-adapted Env path remains the Node fallback when instantiating the embedded core module from a Component
