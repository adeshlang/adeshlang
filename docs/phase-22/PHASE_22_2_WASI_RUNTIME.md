# Phase 22.2 — WASI Runtime Architecture

**Date:** 2026-12-04  
**Primary Sources:** `src/backends/wasm/wasi.rs`, `src/backends/wasm/component.rs`, `src/backends/wasm/compiler.rs`, `src/backends/wasm/encoder.rs`

## 1. WASI Preview 1 (`wasm32-unknown-wasi`)

- Imports `wasi_snapshot_preview1.fd_write(i32, i32, i32, i32) -> i32` (and `env.adesh_*` when `std:http` / `std:websocket` are used).
- In-module adapters (`wasi.rs`): `__adesh_write`, `__adesh_alloc` (exported as `malloc`), `__adesh_print_u64`, `__adesh_print_frac`, `__adesh_print_f64`, and `cabi_realloc` (exported as `cabi_realloc`).
- Verified against `wasmtime 36.0.21` in `tests/wasm_wasi_compiler_test.rs` and `tests/phase22_differential_parity_test.rs`.

## 2. WASI Preview 2 (`wasm32-wasi-preview2`)

- Emits a genuine Component Model binary (`\0asm` version `0x0d`) via `component::wrap_core_as_component`.
- Exports `run: func()` (lifted from core `main`/`run`) and `main-module` (for core-extraction fallback).
- Verified with `wasmtime::component::Component::from_binary` and `wasmtime::component::Linker::instantiate` + `run.call` in `tests/phase22_wit_canonical_abi_test.rs` and `tests/phase22_differential_parity_test.rs`.

## 3. Capability Diagnostics

- Raw OS networking (`std:net`, `std:net:dns`, `std:crypto:tls`, `std:atp`) -> `WASI-NET-E001`.
- OS-threaded async (`std:async`, `std:sync`, `std:channel`) -> `WASM-ASYNC-E001`.
- `Date` and `print(..., { file: ... })` -> explicit compile-time refusal on WASI.
