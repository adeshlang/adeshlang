# Phase 25 — WASM SIMD & Advanced Codegen Report

**Date:** 2026-12-07  
**Status:** Complete with binary inspection + Wasmtime validation  

## SIMD128

- Opcode helpers in `src/backends/wasm/simd.rs` (`0xFD` prefix only).  
- Language entry via explicit builtins (internal vector IR, not scalar pollution):
  - `__wasm_simd_i32x4_add(dst, a, b)`
  - `__wasm_simd_i32x4_mul(dst, a, b)`
- Requires `--features=simd128`. Without the flag → `WASM-SIMD-E001` (no silent scalar fallback).  
- Verified: `adesh wasm inspect` reports `simd128: present`; Wasmtime `Config::wasm_simd(true)` accepts the module (`phase25_simd_builtin_emits_fd_prefix`).

## Automatic vectorization

- Conservative analyzer in `vectorize.rs` (aliasing, trip count, stride, FP reassociation fail-closed).  
- Does **not** rewrite unsafe loops; emits optimization remarks via decision enum.  
- Unit tests cover accept/refuse paths.

## Bulk memory

- `memory.copy` / `memory.fill` emitters + builtins `__wasm_memory_copy` / `__wasm_memory_fill`.  
- Gated by `--features=bulk-memory`.  
- Validated under Wasmtime with bulk-memory enabled.

## Atomics

- Standardized `0xFE` atomic load/store/rmw helpers.  
- Builtins require `--features=atomics`.  
- Missing feature → `WASM-ATOMIC-E001` (never emulated with non-atomic ops).  
- Status: **runtime-dependent** (SharedArrayBuffer / threads-capable WASI). Emission is capability-gated; execution requires a shared-memory host.

## Tail calls

- `return_call` emitted for self-recursive `return f(...)` when `--features=tail-call` and no pending defers.  
- Engines may disable the proposal by default — feature is explicit.  
- Verified opcode presence in code section (`phase25_tail_call_emits_return_call`).

## Target profiles / CLI

```text
adesh target features wasm32-unknown-wasi
adesh build --target=wasm32-unknown-wasi --features=simd128,bulk-memory -O3 app.adesh
adesh wasm inspect|validate|benchmark|report|features
```

Profiles distinguish: supported / enabled / disabled / runtime-dependent / unsupported.

## Examples

- `examples/phase-25-wasm/simd_i32x4_add.adesh`  
- `examples/phase-25-wasm/bulk_memory_copy.adesh`  
- `examples/phase-25-wasm/tail_fib.adesh`  
- `examples/phase-25-wasm/atomic_counter.adesh`

## Limitations

- Reference types / multi-value remain **unsupported**.  
- Full language-level `v128` types are not exposed in surface syntax (builtins + internal analysis preferred).  
- Auto-vectorization does not yet rewrite AST loops into SIMD builtins automatically; analyzer is in place for gated lowering.
