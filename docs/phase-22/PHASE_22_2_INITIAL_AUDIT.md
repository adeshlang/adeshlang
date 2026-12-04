# Phase 22.2 Initial Audit — WASM / WASI Architecture, Canonical WIT ABI, Async Futures & Browser Interop

**Date:** 2026-12-04  
**Baseline Commit / Branch:** `main` (post Phase 21.x)  
**Audit Method:** Direct inspection of compiler, runtime, host bridge, test harnesses, CI, and execution of baseline Rust/Node/wasmtime/Playwright suites.

---

## 1. Existing Implementation Inventory

| Area | Primary Files | Classification | Notes |
|------|---------------|----------------|-------|
| Core WASM Compiler (`WasmAbi::Env`) | `src/backends/wasm/compiler.rs`, `encoder.rs`, `instructions.rs`, `dates.rs`, `static_calls.rs` | **PARTIALLY_IMPLEMENTED** | Compiles functions, structs, control flow, strings, async SMs, and host net calls. Bump-only allocator (`alloc`), no `free`/reclamation, `wasm_arg_str` restricts host net args to static/literal strings. |
| Standalone Scalar WASM | `src/backends/wasm/standalone.rs`, `crates/adesh-codegen/src/targets/wasm/standalone.rs` | **COMPLETE** (for scalar subset) | Opt-in `codegen_backend = "wasm-standalone"` for `bool/i32/i64/f32/f64`. |
| WASM Linker | `linker/src/` (`wasm_*` tests) | **COMPLETE** | Links WASM object files; tested via Node & wasmtime (`wasm_wasmtime_execution_test`). |
| Browser Editor WASM (`adesh-wasm`) | `crates/adesh-wasm/src/lib.rs` | **COMPLETE** | C-ABI bindings (`adesh_wasm_check_full`, `adesh_wasm_run`, `adesh_wasm_format`) for web editor. |
| Host Net ABI (`env.adesh_*`) | `src/backends/wasm/net_host.rs`, `examples/phase-21x-wasm/host/adesh_net_abi.mjs` | **PARTIALLY_IMPLEMENTED** | 14 `env.*` imports (`adesh_http_*`, `adesh_ws_*`). Missing binary WebSocket imports, runtime-string support, handle generation tags, and true non-blocking main-thread browser Fetch without Worker/SAB. |
| Browser Host Bridge | `examples/phase-21x-wasm/host/adesh_browser_net.js` | **PARTIALLY_IMPLEMENTED** | `fetch()` + `AbortController` + `AdeshWebSocket`. Unbounded WS `_queue`, no `bufferedAmount` backpressure, CORS detection relies on `TypeError` string matching, `fetch-get`/`websocket-echo`/`cors-denied` HTML harnesses do not actually instantiate compiled `.wasm` modules. |
| Node Worker Pool | `examples/phase-21x-wasm/host/sync_http_worker.mjs`, `sync_ws_worker.mjs` | **BROKEN** (on Windows / bench) | `sync_http_worker.mjs` shells out to `curl` via `spawnSync`; `bench_http.mjs` fails on Windows (`Error: bad status` at line 117). `sync_ws_worker.mjs` uses `ws` with `Atomics.wait`. |
| WASM Async State Machine | `src/backends/wasm/async_sm.rs`, `compiler.rs` | **PARTIALLY_IMPLEMENTED** | Only top-level `await` statements become SM sites; awaits in `while`/`if`/blocks fall back to blocking poll loop (`emit_http_poll_until_ready`). Coroutine frames are `alloc`'d and never freed. No general Future handle table, timers, or cancellation propagation. |
| WASI Preview 1 | `src/backends/wasm/wasi.rs`, `encoder.rs` | **PARTIALLY_IMPLEMENTED** | Only `wasi_snapshot_preview1.fd_write` + in-module adapters (`__adesh_write`, `__adesh_alloc`, `__adesh_print_f64`). Missing `args_sizes_get`/`args_get`, `environ_sizes_get`/`environ_get`, `clock_time_get`, `random_get`, `proc_exit`, `fd_read`, filesystem (`path_open`, `fd_close`, etc.). |
| WASI Preview 2 Component | `src/backends/wasm/component.rs`, `wit/adesh-http.wit`, `examples/phase-21x-wasi/wit/world.wit` | **PARTIALLY_IMPLEMENTED** | Emits `\0asm` version `0x0d` wrapping core module + exporting `"main-module"`. **No Canonical ABI** (`canon lift`/`canon lower`, `cabi_realloc`, component imports/exports, WIT resource handles, or `wasi:cli`/`wasi:http` component wiring). |
| Standard Library Integration | `src/stdlib/HTTP.adesh`, `WebSocket.adesh`, `compiler.rs` | **PARTIALLY_IMPLEMENTED** | `http.get/post/...` and `ws.connect/send_text/recv_text/close` lowered only for literal/static args. `ws.send_binary`/`recv_binary` wrongly rejected as `WASM-NET-E004`. `std:fs`, `std:env`, `std:time`, `std:crypto` random not wired to WASI. |

---

## 2. Existing Architecture and Execution Flow

1. **CLI (`src/cli/build.rs`)**:
   - `--target wasm32-unknown-unknown` → `WasmAbi::Env`
   - `--target wasm32-wasi` / `wasm32-unknown-wasi` → `WasmAbi::WasiPreview1`
   - `--target wasm32-wasi-preview2` / `wasm32-wasi-p2` → `WasmAbi::WasiPreview2`
2. **Compiler (`src/backends/wasm/compiler.rs`)**:
   - Scans AST for capability violations (`std:async` → `WASM-ASYNC-E001`, `std:net`/`std:net:dns`/`std:crypto:tls`/`std:atp` → `WASM-NET-E001` or `WASI-NET-E001`, `Date` on WASI → error).
   - Emits core WASM module with either `env.*` imports (`Env`) or `wasi_snapshot_preview1.fd_write` + `env.adesh_*` (`WasiPreview1` / `WasiPreview2`).
   - For `WasiPreview2`, calls `component::wrap_core_as_component`, which wraps the core module in `ComponentSectionId::CoreModule` and exports `"main-module"`.
3. **Execution**:
   - **Node (`wasm_http_e2e.mjs`)**: Instantiates core WASM with `adesh_net_abi.mjs` (`Worker` + `SharedArrayBuffer` + `Atomics.wait`).
   - **WASI P2 (`wasi_http_e2e.mjs`, `phase21x_component_test.rs`)**: Extracts the embedded core module from the component and instantiates it as a core module with mock/Node `env.*` imports. True `wasmtime::component::Linker` instantiation is **not** performed because the component has no canonical ABI exports/imports.
   - **Browser (`examples/phase-21x-wasm/browser/*`)**: HTML pages test `adesh_browser_net.js` directly in JS without instantiating any AdeshLang `.wasm` binary.

---

## 3. Existing Host Imports and Exports

### Core `env` Imports (Base)
- `env.print_f64(f64) -> ()`
- `env.print_str(i32, i32) -> ()`
- `env.alloc(i32) -> i32`
- `env.concat2(i32, i32, i32, i32) -> i32`
- `env.file_write_str(i32, i32, i32, i32) -> ()`
- Optional `env.date_op(...)`

### Networking `env` Imports (`NET_IMPORT_NAMES`, count = 14)
- `adesh_http_request(9×i32) -> i32`
- `adesh_http_status(i32) -> i32`
- `adesh_http_body_len(i32) -> i32`
- `adesh_http_read_body(i32, i32, i32, i32) -> i32`
- `adesh_http_header_get(i32, i32, i32, i32, i32) -> i32`
- `adesh_http_free(i32) -> ()`
- `adesh_http_cancel(i32) -> ()`
- `adesh_ws_connect(i32, i32) -> i32`
- `adesh_ws_send_text(i32, i32, i32, i32) -> i32`
- `adesh_ws_recv_text(i32, i32, i32, i32) -> i32`
- `adesh_ws_close(i32, i32) -> ()`
- `adesh_http_request_start(9×i32) -> i32`
- `adesh_http_poll(i32) -> i32`
- `adesh_http_read_chunk(i32, i32, i32) -> i32`

### WASI Imports
- `wasi_snapshot_preview1.fd_write(i32, i32, i32, i32) -> i32`

### Core Exports
- `main: () -> ()`
- `memory: Memory`
- `malloc: (i32) -> i32` (WASI only)

---

## 4. Existing WIT Interfaces

- `examples/phase-21x-wasi/wit/world.wit`: Defines `package adesh:phase21x@0.1.0` with `interface outgoing-handler`, `interface types`, and `world adesh-http-client { import outgoing-handler; import types; export run: func(); }`.
- `src/backends/wasm/wit/adesh-http.wit`: Defines `package adesh:http@0.1.0; world http-client { import wasi:http/outgoing-handler@0.2.0; }`.
- **Gap**: Neither world is actually lowered/lifted into the generated `.wasm` component. `wit-parser` is only called to check if `world.wit` parses, and errors are downgraded to `eprintln!("warning: ...")`.

---

## 5. Missing, Incorrect, or Incomplete Implementations

1. **Canonical WIT ABI & Component Model**:
   - Missing `cabi_realloc` export in core module.
   - Missing `ComponentTypeSection`, `ComponentImportSection`, `ComponentInstanceSection`, `CoreInstanceSection`, `CanonicalFunctionSection` (`canon lift`, `canon lower`, `resource.new`, `resource.rep`, `resource.drop`), and `ComponentExportSection` for `run: func()` / `wasi:cli/run`.
   - Missing Canonical ABI memory/string/list/record/variant/result/option/enum/flags/tuple layout & conversion engine.
   - Missing WIT package discovery, dependency resolution, version compatibility diagnostics, and AdeshLang <-> WIT type mapping.
2. **Async Futures & State Machines**:
   - Awaits inside `if`, `while`, `for`, and nested blocks are not state-machine suspension points.
   - `emit_coro_await_stmt` still executes a busy-wait `emit_http_poll_until_ready` loop instead of true cooperative suspension (`POLL_PENDING` return + host/scheduler wakeup) and leaks coroutine frames.
   - No unified Future handle table supporting timers (`sleep`), WebSocket `connect`/`recv`, HTTP, or cancellation propagation (`CancellationToken` / `adesh_future_cancel`).
3. **Browser & Host Bridge**:
   - Browser HTML tests (`fetch-get`, `websocket-echo`, `cors-denied`) do not load compiled AdeshLang `.wasm` binaries.
   - `sync_http_worker.mjs` uses `curl` subprocess, which failed in `bench_http.mjs` on Windows (`Error: bad status`).
   - `compiler.rs` `wasm_arg_str` rejects runtime string variables/expressions for HTTP/WS calls.
   - `ws.send_binary` / `ws.recv_binary` are erroneously blocked on WASM.
   - `HOST_HANDLE_SLOT` / `HOST_PTR_SLOT` / `HOST_LEN_SLOT` are single global slots, unsafe for concurrent/nested operations.
   - Unbounded WS receive queue and missing `bufferedAmount` backpressure in `adesh_browser_net.js`.
4. **WASI Preview 1 & Preview 2**:
   - Missing `args`, `environ`, `clock_time_get`, `random_get`, `proc_exit`, `fd_read`, and filesystem capabilities.
   - Missing `wasi:cli`, `wasi:clocks`, `wasi:random`, `wasi:io`, `wasi:filesystem`, `wasi:http` component interfaces.
5. **Memory & Handle Lifecycle**:
   - Bump allocator only (`__adesh_alloc`); no `free` / free-list, causing unbounded memory growth on streaming or repeated requests.
   - Host handles lack generation counters / stale-handle detection and double-free/double-close diagnostics in WASM linear memory / host bridge.

---

## 6. Baseline Test & Tooling Status (Observed 2026-12-04)

- `cargo test --test phase21x_component_test`: **1 passed, 0 failed** (only tests component header + extracted core module).
- `cargo test --test phase21x_wasm_host_test -- --test-threads=1`: **6 passed, 1 failed** (`host_bench_and_stress_smoke` failed at `bench_http.mjs:117:49`: `Error: bad status`). Note: without `--test-threads=1`, concurrent `npm ci` fails with `EBUSY` on Windows.
- `cargo test --test wasm_wasi_compiler_test`: **3 passed, 0 failed**.
- `cargo test --test wasm_wasmtime_execution_test`: **7 passed, 0 failed**.
- Playwright (`node examples/phase-21x-wasm/browser/playwright_fetch_get.mjs`): **FAILED** (`chrome-headless-shell.exe` not installed; `npx playwright install` required).
- External CLI tools: `wasmtime`, `wasm-tools`, `jco`, `playwright` are not on global `PATH`; `wasmtime 36.0.21`, `wasm-encoder 0.236.1`, and `wit-parser 0.236.1` are compiled in via Cargo.

---

## 7. Implementation Sequence (Stages 1–9)

1. **Stage 1 — Canonical WIT ABI & Component Pipeline**: Implement Canonical ABI representation/layout engine, WIT resolver & type mapper, `cabi_realloc`, and real `canon lift`/`canon lower`/resource component generation in `src/backends/wasm/component.rs` + `wit_abi.rs`, validated with `wasmtime::component::Component`.
2. **Stage 2 — WASM Async Futures & Scheduling**: Extend `async_sm.rs` + `compiler.rs` for control-flow awaits (`if`/`while`/blocks), cooperative future state machine (`Pending`/`Ready`/`Error`/`Cancelled`), frame cleanup, timers, and cancellation propagation.
3. **Stage 3 — Browser Fetch & WebSocket Bridges**: Fix `wasm_arg_str` for runtime strings, add binary WebSocket support, bounded WS queues + backpressure, browser-safe async/JSPI/Worker execution, and real `.wasm` Playwright browser tests.
4. **Stage 4 — WASI P1/P2 & Capability Model**: Implement WASI P1 (`args`, `environ`, `clocks`, `random`, `proc_exit`, `fd_read`/FS) and P2 component interfaces (`wasi:cli`, `wasi:clocks`, `wasi:random`, `wasi:io`, `wasi:http`), plus `PHASE_22_2_CAPABILITY_MATRIX.md`.
5. **Stage 5 — Memory & Handle Lifecycle**: Add free-list allocator/reclamation, generational handle validation, double-free/stale-handle protection, and failure-injection tests.
6. **Stage 6 — AdeshLang-Native Examples**: Update existing examples and build comprehensive `examples/wasm/` and `examples/wasi/` suites + certification runner.
7. **Stage 7 — Differential, Node, WASI & Browser Testing**: Execute differential parity tests (Interpreter, NJIT, WASM, AOT), Node, wasmtime component, and Playwright browser tests.
8. **Stage 8 — CI & Certification**: Extend `.github/workflows/ci.yml` and produce `PHASE_22_2_EXAMPLE_CERTIFICATION.md` & `PHASE_22_2_TEST_MATRIX.md`.
9. **Stage 9 — Final Documentation**: Complete all `docs/phase-22/PHASE_22_2_*.md` reports.
