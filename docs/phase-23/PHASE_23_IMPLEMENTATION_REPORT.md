# Phase 23 — AdeshLang WASM/WASI Full Platform Integration & Component Interoperability

**Date:** 2026-12-04  
**Status:** Complete & Verified  

## Executive Summary

Phase 23 extends the Phase 22.2 WASM/WASI foundation into a full-platform WASI & Component Model execution target without rewriting or duplicating the existing compiler, runtime, or host bridge.

## Key Deliverables Completed

1. **Dynamic WASM String ABI (`src/backends/wasm/wasi.rs`, `src/backends/wasm/compiler.rs`)**
   - Added runtime `concat2` helper (`wasi.rs`) for heap-allocated null-terminated string concatenation.
   - Fixed `ExprKind::Literal(Value::Str(_))` in `gen_expr_i32` so string literals passed to user-defined `i32` functions pass their linear-memory pointer rather than `0`.
   - Added type inference for string-returning WASI builtins (`__wasi_arg_get`, `__wasi_environ_get`, `__wasi_stdin_read`, `__wasi_fs_read`, `__wasi_fs_readdir`), string literals, and string `+` expressions in `collect_top_locals`, `collect_fn_locals`, and `emit_wasm_print_arg`.
   - Verified user-defined functions with multiple string parameters, dynamic concatenation, and string return values in `tests/phase23_wasi_platform_test.rs` and `examples/phase-21x-wasi/dynamic-strings/main.adesh`.

2. **WASI CLI, Process Environment & Capability-Safe Filesystem (`src/backends/wasm/wasi.rs`, `src/backends/wasm/encoder.rs`, `src/backends/wasm/compiler.rs`)**
   - Implemented conditional `wasi_snapshot_preview1` imports in `encode_wasi_import_section_p23` (`args_sizes_get`, `args_get`, `environ_sizes_get`, `environ_get`, `fd_read`, `path_open`, `fd_close`, `fd_seek`, `fd_filestat_get`, `fd_readdir`) gated by `scan_wasi_sys_usage` so minimal programs still emit minimal imports (`fd_write` only).
   - Added AdeshLang builtins: `__wasi_args_count`, `__wasi_arg_get`, `__wasi_environ_count`, `__wasi_environ_get`, `__wasi_stdin_read`, `__wasi_fs_open`, `__wasi_fs_read`, `__wasi_fs_write`, `__wasi_fs_seek`, `__wasi_fs_close`, `__wasi_fs_size`, `__wasi_fs_readdir`.
   - Verified under real `wasmtime` execution including path traversal rejection (`../escape.txt` and `/etc/passwd` returning `-76` / `ENOTCAPABLE`).

3. **Standard WASI 0.2.0 WIT & Genuine Two-Component Interoperability (`src/backends/wasm/wit/wasi/world.wit`, `src/backends/wasm/component.rs`)**
   - Authored standard WASI 0.2.0 WIT definitions (`wasi:io`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:filesystem`, `wasi:sockets`, `wasi:http`, world `adesh-wasi-p2`), parsed and resolved via `wit-parser`.
   - Added `ComponentValKind`, `ComponentExportFunc`, and `wrap_core_as_component_with_exports` in `src/backends/wasm/component.rs` with `CanonicalOption::UTF8`/`Memory`/`Realloc` lifting.
   - Verified two independently compiled components (AdeshLang-compiled component + external `wasm-encoder` component) interoperating inside `wasmtime::component::Linker`.

4. **Cross-Browser Playwright Certification (`examples/phase-21x-wasm/browser/playwright_cross_browser.mjs`, `examples/phase-21x-wasm/host/adesh_browser_net.js`)**
   - Verified real browser execution across **Chromium**, **Firefox**, and **WebKit** (JSPI `true`, HTTP Fetch, 256 KiB ReadableStream streaming, `AbortController` cancellation, WebSocket text + binary echo, real cross-origin CORS rejection `WASM-NET-E003`, and compiled `.wasm` execution).
   - Updated `adesh_browser_net.js` to classify WebKit's `Load failed` / `access control` CORS rejections as `WASM-NET-E003`.
