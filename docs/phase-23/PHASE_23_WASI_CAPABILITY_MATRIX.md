# Phase 23 — WASI & WASM Capability Matrix

**Date:** 2026-12-04  

| Capability | Browser WASM (`wasm32-unknown-unknown`) | WASI Preview 1 (`wasm32-unknown-wasi`) | WASI Preview 2 (`wasm32-wasi-preview2`) |
| --- | --- | --- | --- |
| Dynamic strings, params, concat, returns | SUPPORTED | SUPPORTED | SUPPORTED |
| WASI CLI (`args_*`, `environ_*`, `stdin`, `exit`) | N/A | SUPPORTED (`wasi_snapshot_preview1`) | HOST_BRIDGED / WIT (`wasi:cli@0.2.0`) |
| Capability-safe FS (`path_open`, `fd_*`, traversal block) | N/A | SUPPORTED (`ENOTCAPABLE` `-76`) | HOST_BRIDGED / WIT (`wasi:filesystem@0.2.0`) |
| Clocks & Random (`__wasi_clock_now_ms`, `__wasi_random_u32`) | Browser Host | SUPPORTED (`clock_time_get`, `random_get`) | WIT (`wasi:clocks@0.2.0`, `wasi:random@0.2.0`) |
| HTTP Client (`std:http` / `fetch`) | HOST_BRIDGED (`fetch()`, `ReadableStream`, `AbortController`) | HOST_BRIDGED (`env.adesh_http_*`) | HOST_BRIDGED (`wasi:http@0.2.0` + `env.adesh_http_*`) |
| WebSocket Client (`std:websocket`) | HOST_BRIDGED (`Browser WebSocket`) | HOST_BRIDGED (`env.adesh_ws_*`) | HOST_BRIDGED (`env.adesh_ws_*`) |
| Component Model Interop & Lifting | N/A | N/A | SUPPORTED (`wrap_core_as_component_with_exports`, `wasmtime::component::Linker`) |
| Raw TCP / UDP / DNS / TLS / ATP | UNSUPPORTED (DIAG) (`WASM-NET-E001`/`E002`) | UNSUPPORTED (DIAG) (`WASI-NET-E001`) | UNSUPPORTED (DIAG) (`WASI-NET-E001`) |
| OS Reactor / `spawn` / threads | UNSUPPORTED (DIAG) (`WASM-ASYNC-E001`) | UNSUPPORTED (DIAG) (`WASM-ASYNC-E001`) | UNSUPPORTED (DIAG) (`WASM-ASYNC-E001`) |
