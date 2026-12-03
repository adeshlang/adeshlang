# Phase 22 Readiness Report

**Date:** 2026-12-03  
**Branch:** `cursor/phase-21x-async-host-abi-366f`  
**Prerequisite:** Phase 21 (#53) + Phase 21.x host ABI work

## Do not start a Phase 22 rewrite yet

This document records architecture evidence so Phase 22 can be scoped after the
host ABI and certification stabilize.

## 1. WASM async architecture

| Item | Evidence |
|------|----------|
| Decision | **No JSPI / Asyncify** in the custom WASM encoder today |
| Current model | Handle-based host ABI + Worker + SharedArrayBuffer (`Atomics.wait`) |
| `await` in WASM | Still unwrap-only in `compiler.rs` (not true suspension) |
| Phase 22 candidate | Compile async state machines **or** optional JSPI layer over the same host ops |

## 2. Native async architecture

Phase 20 reactor (`adesh-runtime` async_rt) remains the native path (epoll/kqueue/IOCP).
Browser/WASI must not call `adesh_async_block_on`.

## 3. WASI execution architecture

| ABI | Status |
|-----|--------|
| Preview 1 `fd_write` | Implemented |
| Host-bridged Fetch/WS (`env.*` alongside WASI) | Implemented in this branch |
| Preview 2 / Component Model / `wasi:http` | **Not implemented** — requires component emitter + WIT |

## 4. Shared standard-library abstractions

- Native: full `std:http` / `std:websocket` OOP via interpreter/native bridges
- WASM Env/WASI: `__host_http_*` / `__host_ws_*` host ABI (alloc-backed bodies)
- Unified source still partial for OOP method lowering on WASM

## 5. Runtime lifecycle / memory

- HTTP bodies live in a host handle table; copied into caller `alloc` buffers
- No fixed `HTTP_TEXT_SCRATCH` in the production ABI
- Host grows WASM memory when read targets exceed current pages
- WS workers must outlive connect; servers under test must run in **child processes** (parent `Atomics.wait` blocks in-process accept loops)

## 6. Host ABI stability

Stable import names in `src/backends/wasm/net_host.rs` (`NET_IMPORT_NAMES`).
Treat as the Phase 21.x contract; version bumps go through that module.

## 7. Backend parity

Interpreter + native JIT/AOT: Phase 21 suites.  
Browser/WASI: host ABI e2e (`wasm_http_e2e.mjs`) — BR-HTTP-HOST-01..05, BR-WS-HOST-01.

## 8. Performance

Measure before claiming Phase 22 wins. Compare Worker+SAB sync Fetch latency vs
native `std:http` on loopback; do not invent numbers.

## 9. Security

- CORS → `WASM-NET-E003`
- Raw sockets → `WASM-NET-E001` / `WASI-NET-E001`
- No silent stub success for TCP/UDP
- Native TLS verification unchanged

## 10. Remaining limitations (honest)

1. True Promise/`await` suspension on WASM
2. Full `std:http` OOP lowering to host ABI
3. WASI Preview 2 Component Model
4. Browser main-thread Fetch without Worker (needs JSPI or async continuation exports)
5. Streaming body pipes end-to-end in AdeshLang source (host Fetch reads full body today)

## Proposed Phase 22 themes (after evidence)

1. WASM async state-machine / JSPI optional path  
2. Component Model + `wasi:http` target  
3. Complete `std:http` OOP → host ABI lowering  
4. Measured performance & streaming
