# Phase 24 — WASM Performance Engineering Report

**Date:** 2026-12-07  
**Status:** Complete with measured evidence  
**Compiler ownership:** AdeshLang AST→WASM path (`src/backends/wasm/`); Cranelift/Wasmtime remain execution-only.

## Baseline

Prior to this phase, CLI `-O0`…`-Oz` were parsed but ignored for default WASM emit. Only AST-level folding (`ast_optimizer`) ran. Host HTTP ABI latency existed (Phase 23) but no codegen microbench suite.

## Implementations

| Area | Change |
| --- | --- |
| Opt levels | `WasmOptPipeline` maps `-O0`…`-Oz` to real opcode peephole passes |
| Constant folding | `i32.const` binop folding (add/sub/mul/and/or/xor/shifts); traps preserved for div/rem |
| Strength reduction | `mul` by power-of-two → `i32.shl` |
| Local opts | `local.set`+`local.get` → `local.tee`; redundant get/set removal |
| DCE | Instructions after `return`/`unreachable` trimmed within blocks |
| Allocator | LIFO bump reuse on `free` of the most recent bump block (`wasi.rs`) |
| Startup | Existing usage-gated WASI imports retained (no eager unused imports) |
| Reports | `--wasm-opt-report` + `adesh wasm report` |

Pass pipeline by level:

- **O0:** none  
- **O1:** tee / redundant local  
- **O2 / Os:** + const fold, identities, strength reduction, return-tail trim (3 iterations)  
- **O3 / Oz:** same with 6 iterations  

Binaryen/`wasm-opt` was **not** made mandatory.

## Benchmark methodology

- Same AdeshLang source for every opt level  
- Target: `wasm32-unknown-wasi`  
- Execute under Wasmtime; compare stdout  
- Record compile time, binary size, output  

### Arithmetic / loop microbench (integration test)

Source computes `sum_{i=0..999}(i*3)` plus folded constants.

| Level | Bytes | Compile (ms) | Output |
| --- | ---: | ---: | --- |
| O0 | 1344 | 13.112 | `1498500` |
| O3 | 1338 | 7.552 | `1498500` |

Release CLI sizes for a related arithmetic program (same machine):

| Level | Bytes |
| --- | ---: |
| O0 | 1418 |
| O1 | 1412 |
| O2 | 1412 |
| O3 | 1412 |
| Os | 1412 |
| Oz | 1412 |

Semantics identical across `-O0`…`-Oz` (`phase24_opt_levels_preserve_semantics`).

## Memory / startup / async

- **Memory:** LIFO free path reduces free-list churn for nested allocate/free; first-fit free list retained for non-top blocks.  
- **Startup:** Unchanged minimal import policy from Phase 23 (still usage-gated).  
- **Async:** No second runtime; existing `async_sm` frames unchanged. Stress coverage remains Phase 21.x/22 host suites.

## Regressions discovered

- Missing `BTreeMap` import in `adesh-runtime` net policy (pre-existing CI break) — fixed during this programme so WASM tests can build.

## Remaining limitations

- Peephole does not yet perform whole-module dead-function elimination or cross-function inlining on the AST WASM path.  
- Standalone MIR path still does not consume `adesh-codegen` OptimizationPipeline (documented; optional follow-on).  
- Absolute speedups vs native backends are workload-dependent; this phase proves correctness-preserving size/opt wiring with measured byte deltas, not fabricated %-gains.
