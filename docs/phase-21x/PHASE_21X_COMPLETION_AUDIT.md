# Phase 21.x Completion Audit

**Date:** 2026-12-03  
**Working branch:** `cursor/phase-21x-async-host-abi-366f`

## Gap inventory (post-implementation)

| Gap | Status |
|-----|--------|
| Sync-only `__host_http_get_status/text` | **PASS** — handle ABI + POST/headers |
| Fixed scratch | **PASS** — alloc-backed reads |
| Methods / headers / POST | **PASS** |
| Promise/`await` suspension | **PASS** — poll loop + optional JSPI detect (Worker+SAB default) |
| `std:http` OOP on WASM | **PASS** — get/post/request_*/response_*/client_*/stream; server/TLS → E004 |
| Browser WebSocket from AdeshLang | **PASS** — `__host_ws_*` |
| WASI Preview 2 HTTP | **PASS** — host-adapted wasi:http + WIT; not Component-encoded |
| Streaming chunks | **PASS** — `adesh_http_read_chunk` / `__host_http_read_chunk` |
| Part E stress/perf | **PASS** — measured in `PHASE_21X_BENCHMARKS.md` |

## Async architecture decision (updated)

| Option | Decision |
|--------|----------|
| Worker+SAB | **Default sync path** |
| Poll API (`request_start`/`poll`) | **Adopted for await** |
| JSPI | **Optional** when `WebAssembly.Suspending` exists |
| Asyncify | Rejected |

## WASI decision (updated)

- Preview 1: `fd_write` + env host HTTP/WS — **PASS**
- Preview 2: host-adapted outgoing-handler + WIT world — **PASS** (e2e)
- Component Model emitter — Phase 22
