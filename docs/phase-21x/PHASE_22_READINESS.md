# Phase 22 Readiness Report

**Date:** 2026-12-03  
**Branch:** `cursor/phase-21x-async-host-abi-366f`  
**Prerequisite:** Phase 21 (#53) + Phase 21.x host ABI / await-poll / WASI P2 host-adapted path

## Do not start a Phase 22 rewrite yet

Phase 21.x pending items that blocked readiness are implemented on this branch.
Phase 22 should focus on deeper architecture, not redoing the host ABI.

## 1. WASM async architecture — PASS (Phase 21.x)

| Item | Status |
|------|--------|
| Worker+SAB sync Fetch | Default path — PASS |
| `adesh_http_request_start` + `adesh_http_poll` | PASS — await emits poll loop |
| JSPI feature-detect in loader | PASS (optional; falls back when unavailable) |
| True async state-machine compiler | Still a Phase 22 candidate for non-HTTP futures |

## 2. Native async architecture

Phase 20 reactor (`adesh-runtime` async_rt) remains the native path (epoll/kqueue/IOCP).
Browser/WASI must not call `adesh_async_block_on`.

## 3. WASI execution architecture — PASS (host-adapted P2)

| ABI | Status |
|-----|--------|
| Preview 1 `fd_write` | Implemented |
| Host-bridged Fetch/WS (`env.*`) | PASS |
| Preview 2 host-adapted `wasi:http` | PASS via `wasi_http_e2e.mjs` + WIT world (not Component Model encoded) |
| Full Component Model binary emitter | Remaining Phase 22 item |

## 4. Shared standard-library abstractions — PASS (client surface)

- Native: full `std:http` / `std:websocket` OOP
- WASM Env/WASI: `__host_http_*` / `__host_ws_*` + lowered `http.get` / `response_*` / request builder / stream chunk
- Server/pool/TLS on WASM → `WASM-NET-E004` (clear refuse)

## 5. Runtime lifecycle / memory

- HTTP bodies in host handle table; alloc-backed reads; 8 MiB max
- Streaming via `adesh_http_read_chunk`
- Child-process servers required under parent `Atomics.wait`

## 6. Host ABI stability

Stable import names in `src/backends/wasm/net_host.rs` (`NET_IMPORT_NAMES`, count=14).

## 7. Backend parity

Interpreter + native: Phase 21 suites.  
Browser/WASI: `wasm_http_e2e.mjs`, `wasi_http_e2e.mjs` — including await/poll, std:http OOP, stream, cancel.

## 8. Performance — measured

See `PHASE_21X_BENCHMARKS.md` (real numbers from bench/stress harnesses).

## 9. Security

- CORS → `WASM-NET-E003`
- Raw sockets → `WASM-NET-E001` / `WASI-NET-E001`
- No silent stub success for TCP/UDP
- UTF-8 validation helper on text paths; bounded body size

## 10. Remaining Phase 22 items (honest)

1. Full Component Model binary encoding (WIT world exists; host-adapted P2 works today)
2. General WASM async state machines beyond host HTTP poll/JSPI
3. Long-lived Worker pool to cut per-request spawn cost (see benchmarks)
4. Browser main-thread Fetch without Worker when COI + JSPI are both present end-to-end
