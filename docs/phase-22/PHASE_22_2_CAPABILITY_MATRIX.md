# Phase 22.2 — Cross-Environment Capability Matrix

**Date:** 2026-12-04  
**Status:** Authoritative capability specification across all AdeshLang execution targets.

Legend:
- **SUPPORTED**: Implemented, compiled/executed, and verified.
- **HOST_BRIDGED**: Supported via host ABI imports (`env.adesh_*` or `wasi:*`), subject to host/sandbox policy.
- **UNSUPPORTED (DIAG)**: Explicitly rejected at compile time or runtime with a structured diagnostic (`WASM-*-E*` / `WASI-*-E*`). Never silently stubbed.
- **PLANNED**: Designed in WIT/ABI layer, not yet lowered from AdeshLang stdlib.

---

## 1. Networking & Transport Capabilities

| Capability | Interpreter / NJIT / AOT | Browser WASM (`wasm32-unknown-unknown`) | WASI Preview 1 (`wasm32-unknown-wasi`) | WASI Preview 2 (`wasm32-wasi-preview2`) |
|---|---|---|---|---|
| `std:http` Client (`get`, `post`, `put`, `patch`, `delete`, `head`, `request`) | **SUPPORTED** | **HOST_BRIDGED** (`fetch()`) | **HOST_BRIDGED** (`env.adesh_http_*`) | **HOST_BRIDGED** (Component + `env`/`wasi:http`) |
| HTTP Streaming (`read_chunk`, `stream_read_chunk`) | **SUPPORTED** | **HOST_BRIDGED** (`ReadableStream` / chunked) | **HOST_BRIDGED** (`adesh_http_read_chunk`) | **HOST_BRIDGED** |
| HTTP Request Cancellation (`cancel`, `request_cancel`) | **SUPPORTED** | **HOST_BRIDGED** (`AbortController`) | **HOST_BRIDGED** (`adesh_http_cancel`) | **HOST_BRIDGED** |
| `std:http` Server (`server_new`, `serve`, `listen`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) |
| HTTP Connection Pooling (`pool_new`, `pool_close`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) |
| `std:websocket` Client (`connect`, `send_text`, `recv_text`, `close`) | **SUPPORTED** | **HOST_BRIDGED** (Browser `WebSocket`) | **HOST_BRIDGED** (`env.adesh_ws_*`) | **HOST_BRIDGED** |
| `std:websocket` Binary (`send_binary`, `recv_binary`) | **SUPPORTED** | **HOST_BRIDGED** (`flags=1` / `ArrayBuffer`) | **HOST_BRIDGED** (`flags=1`) | **HOST_BRIDGED** |
| `std:websocket` Low-level Ping/Pong (`send_ping`, `send_pong`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** |
| `std:websocket` Server (`server_bind`, `server_accept`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** (`WASM-NET-E004`) | **UNSUPPORTED (DIAG)** |
| Raw TCP (`std:net`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) |
| Raw UDP (`std:net`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E002`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) |
| DNS (`std:net:dns`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) |
| Custom TLS (`std:crypto:tls`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) |
| ATP (`std:atp`) | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) | **UNSUPPORTED (DIAG)** (`WASI-NET-E001`) |
| CORS / Mixed-Content / Opaque Response Policy | N/A | **HOST_BRIDGED** (`WASM-NET-E003`) | N/A | N/A |

---

## 2. Async, Concurrency & Runtime Capabilities

| Capability | Interpreter / NJIT / AOT | Browser WASM | WASI Preview 1 | WASI Preview 2 |
|---|---|---|---|---|
| `async fn` & `await` State Machines | **SUPPORTED** | **SUPPORTED** (`async_sm.rs`) | **SUPPORTED** (`async_sm.rs`) | **SUPPORTED** (`async_sm.rs`) |
| Nested `await async_fn(...)` | **SUPPORTED** | **SUPPORTED** | **SUPPORTED** | **SUPPORTED** |
| `await` in `if` / `while` / blocks | **SUPPORTED** | **SUPPORTED** | **SUPPORTED** | **SUPPORTED** |
| OS Reactor / `spawn` / `std:async` / `std:sync` / `std:channel` | **SUPPORTED** | **UNSUPPORTED (DIAG)** (`WASM-ASYNC-E001`) | **UNSUPPORTED (DIAG)** (`WASM-ASYNC-E001`) | **UNSUPPORTED (DIAG)** (`WASM-ASYNC-E001`) |
| `Date` / Wall Clock | **SUPPORTED** | **HOST_BRIDGED** (`env.date_op`) | **SUPPORTED** (`Date.now()` / `__wasi_clock_now_ms()` via `clock_time_get`) | **SUPPORTED** (`Date.now()` / `__wasi_clock_now_ms()` via `clock_time_get`) |
| `print(..., { file: ... })` | **SUPPORTED** | **HOST_BRIDGED** (`env.file_write_str`) | **UNSUPPORTED (DIAG)** | **UNSUPPORTED (DIAG)** |
| Standard Output (`print`) | **SUPPORTED** | **HOST_BRIDGED** (`env.print_str`, `env.print_f64`) | **SUPPORTED** (`wasi_snapshot_preview1.fd_write`) | **SUPPORTED** (Component `fd-write` + `run`) |
| Canonical WIT ABI (`cabi_realloc`, Component `run`) | N/A | N/A | N/A | **SUPPORTED** (`component.rs`, `wit_abi.rs`) |
