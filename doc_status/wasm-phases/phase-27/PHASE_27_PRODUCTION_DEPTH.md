# Phase 27 — WASM Production Depth

**Branch:** `cursor/wasm-production-depth-b4ec`  
**Depends on:** Phases 24–26 (opcode opts, SIMD/bulk/atomics/tail-call, certification)

## Goals

Close the remaining production gaps after Phases 24–26 without replacing AdeshLang’s custom WASM compiler with Cranelift, and without making Binaryen mandatory.

| Area | Deliverable |
| --- | --- |
| Shared memory | `encode_memory_section_ex` emits limits flag `0x03` when `--features=atomics`; Wasmtime `wasm_threads` Tier‑1 validate+execute in `phase27` |
| Bulk memory adapters | `cabi_realloc` / `concat2` use `memory.copy` when `--features=bulk-memory` |
| Module DCE / inline | Stub dead bodies + inline tiny leaves in `WasmOptPipeline::optimize_module` |
| Standalone MIR opts | `OptimizationPipeline` on standalone Machine IR via `-O*` |
| Auto-vectorize | Fail-closed AST analysis → SIMD128 loops with scalar remainder |
| Async frames | Dense 4-byte packing for i32/handles; 8-byte aligned f64 slots |
| Native HTTP host | Wasmtime `env.adesh_http_*` host (data:/http://) + WIT wasi:http world docs |

## Architectural rules (unchanged)

1. AdeshLang owns AST→WASM instruction selection (`src/backends/wasm/`).
2. Cranelift/Wasmtime are **execution** infrastructure only.
3. `adesh-codegen` OptimizationPipeline may rewrite **standalone MIR** only.
4. Capability gates refuse unsupported features; no silent unsafe emulation.

## Validation

- `tests/phase27_production_depth_test.rs`
- Existing Phase 24–26 suites remain authoritative for regression.

## WASI HTTP note

Guest code continues to lower through the stable handle ABI (`adesh_http_*`). The WIT world `adesh:http/http-client` imports `wasi:http/outgoing-handler@0.2.0` for Component Model packaging. The native Wasmtime host in `wasi_http_host.rs` implements the handle ABI without Node `env` shims for CLI/tests; full canonical-ABI HTTP builders remain a follow-on once component canonical lowering covers outgoing-handler end-to-end.
