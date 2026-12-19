# Plan: Closing the Gap to C `-O3` Speed and Rust-Grade Safety

Grounded in the verified 15-run median baselines on `raw_80m.adesh` (`80.25M` iterations):

| Toolchain | Median Time | Median M/s | Status |
| :--- | ---: | ---: | :--- |
| `clang++ -O3` / `clang -O3` / `rustc -O3` | `6.28–6.94 ms` | `11,572–12,777` | Target ceiling (SIMD + SCEV) |
| **Adesh NJIT** (release, scalar 4-way ILP) | `18.06 ms` | `4,444` | Already matches `g++ -O3` (`18.19 ms`) |
| **Adesh NJIT** (debug, scalar 4-way ILP) | `19.18 ms` | `4,185` | Current debug baseline |
| `Cranelift NJIT` (debug / release) | `21.70 / 21.45 ms` | `3,698 / 3,742` | Already beaten |
| `gcc -O3` | `27.45 ms` | `2,923` | Already beaten |

> [!IMPORTANT]
> Per [AGENTS.md](file:///d:/Projects/AdeshLang/AGENTS.md), all agent-run implementation and validation stays on **debug builds and debug tests only**. Release builds, release benchmarks, and cross-architecture execution certification are tracked as **pending** gates.

---

## Phase 1 — Real-Source SIMD & Masked Control Flow

**Goal:** Move SIMD from synthetic `MachineIR` unit tests to real Adesh source loops that measurably beat the scalar baseline in [SCALAR_BASELINE.md](file:///d:/Projects/AdeshLang/examples/perf/loop_bench/SCALAR_BASELINE.md).

1. **Contiguous array load/store vectorization**
   - Files: [lower.rs](file:///d:/Projects/AdeshLang/src/backends/native/lower.rs), [vectorization.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/opt/vectorization.rs), [analysis.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/opt/analysis.rs)
   - Lower typed contiguous numeric arrays (`i32[]`, `f32[]`) with direct raw base pointer + byte offset in `native/lower.rs` when bounds and disjointness are proven.
   - Extend `match_canonical_counted_loop` to emit `VectorLoad` / `VectorStore` with pointer stride `lanes * elem_bytes` and scalar remainder cleanup.
   - Gate on `SharedLoopFacts` proving zero aliasing (`AliasResult::NoAlias`) and no volatile/atomic accesses.

2. **Masked `if`/`else` lowering (if-conversion)**
   - Reuse `analyze_if_convertible_branch()` in [vectorization.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/opt/vectorization.rs#L1018-L1077).
   - Emit `VectorCmp` + `VectorBlend` for pure diamond/triangle loops with side-effect-free arms so `multi_block_body` rejections drop safely.
   - Add x86_64 `VectorBlend` (`blendvps` / `pblendvb`) and `VectorCmp` byte-verified encoders in [encoder.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/targets/x86_64/encoder.rs).

3. **Integer horizontal reductions & `vpmulld` for AVX2**
   - Add `vpmulld_ymm` (`VEX.256.66.0F38.WIG 40 /r`) in [encoder.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/targets/x86_64/encoder.rs) so 256-bit `v8i32` multiply loops stop falling back to 128-bit.
   - Implement exact 2-lane/4-lane/8-lane integer `VectorReduceAdd` on x86_64 (instead of the current `f32`-only `shufps` + `addps` sequence in [x86_64/mod.rs](file:///d:/Projects/AdeshLang/crates/adesh-codegen/src/targets/x86_64/mod.rs#L2878-L2894)).

4. **Default optimization tier decision**
   - Decide whether `adesh run --adesh-njit` should default to `-O2` (enabling `AutoVectorizePass` without requiring explicit `-O2`/`-O3`) or remain conservative by default.

**Exit gate:** At least one real `.adesh` array/reduction loop reports `transformed >= 1`, `vec_insts >= 1`, passes differential parity against Interpreter and Cranelift NJIT, and measurably beats Adesh scalar ILP in debug A/B testing.

---

## Phase 2 — Whole-Program Native Codegen

**Goal:** Bring general application code (structs, arrays, helper calls, non-loop functions) up to the same register speed as tight loops.

1. **Function inlining & escape analysis**
   - Inline small non-recursive hot callees before register allocation so loop bodies calling helpers stop hitting `contains_call` rejections.
   - Use escape analysis to stack-allocate non-escaping objects/tuples instead of heap-boxing through `aot_make_*`.

2. **Unboxed structs, arrays, and `v2i64` / `i128` native lowering**
   - Eliminate boxing/unboxing around typed local array/struct reads and writes in [lower.rs](file:///d:/Projects/AdeshLang/src/backends/native/lower.rs).
   - Scope register-pair `(lo, hi)` `i128`/`u128` lowering in `adesh-codegen` (currently 64-bit word only in `native/lower.rs`, whereas the Interpreter supports `execute_i128` in [fast_int_loop.rs](file:///d:/Projects/AdeshLang/src/execution/runtime_core/fast_int_loop.rs)).

3. **Compile-time & `1billion.adesh` parity**
   - Close the small `1billion.adesh` execution-path delta vs Cranelift NJIT (`22.8 µs` vs `30.4 µs` release) and keep warm `.ajc` cache hits sub-millisecond in release (verified `1.6–1.8 ms` in debug after the `compiler_exe_stamp()` fix).

**Exit gate:** Multi-function and array-heavy benchmarks show reduced FFI/boxing calls and parity across Interpreter, Cranelift NJIT, and Adesh NJIT.

---

## Phase 3 — Rust-Grade Safety & Soundness Hardening

**Goal:** Ensure zero silent miscompilations and airtight compile-time guarantees across safe Adesh code.

1. **Alias & provenance soundness**
   - Connect Adesh's compile-time borrow/mutability annotations directly into `SharedLoopFacts` so exclusive mutable references yield `AliasResult::NoAlias` safely (unlocking optimizations C cannot prove without `restrict`).

2. **Differential fuzzing & regression suite**
   - Expand [loop_perf_parity_test.rs](file:///d:/Projects/AdeshLang/tests/loop_perf_parity_test.rs) and [native_optimization_benchmark_test.rs](file:///d:/Projects/AdeshLang/tests/native_optimization_benchmark_test.rs) with randomized trip counts, negative strides, overflow boundaries, IEEE NaN/`-0.0` edge cases, and `if`/`else` masks comparing Interpreter vs Cranelift NJIT vs Adesh NJIT.

3. **Pre-existing test hygiene**
   - Investigate the unrelated debug failure seen in `adesh-codegen`: `aarch64_scalar_fp_exec::scalar_fp_widths_results_and_exceptions_execute` (`Physical register class mismatch for FP op dst (r32): expected Float, found Gpr in 'fadd_4'`).

**Exit gate:** Zero mismatches in differential tests, every unsupported optimization remains fail-closed with a structured `VectorizationRejectReason`, and `cargo test -p adesh-codegen` passes cleanly.

---

## Phase 4 — Cross-Architecture & Certification (Pending Release Gate)

1. **AArch64 (NEON):** Add `VectorBroadcast` for `v2i64`, `VectorCmp`/`VectorBlend`, and full `VectorReduceAdd` coverage; validate via QEMU/hardware.
2. **RISC-V (RVV 1.0):** Add scratch-GPR address materialization for unit-stride `VLE32.V`/`VSE32.V` and masked tail handling; validate via QEMU/hardware.
3. **x86_64 AVX2:** Verify 32-byte YMM spill/reload under heavy register pressure on real hardware, then run an A/B SSE2 vs AVX2 vs Scalar ILP comparison.
4. **Release certification (user-run per `AGENTS.md`):** Rebuild `target\release\adesh.exe` and run `.\examples\perf\loop_bench\run_benchmarks.ps1` to measure final release throughput and warm `.ajc` compile latency.

---

## Recommended Execution Order

```mermaid
flowchart LR
  P1["Phase 1: Real-Source SIMD\n(arrays, masked if/else, vpmulld, int reduce)"] --> P2["Phase 2: Whole-Program Native\n(inlining, escape analysis, unboxed aggregates)"]
  P1 --> P3["Phase 3: Safety & Fuzzing\n(borrow->alias proofs, differential parity)"]
  P2 --> P4["Phase 4: Cross-Arch & Release Gate\n(NEON, RVV, YMM spill exec, release bench)"]
  P3 --> P4
```

### Open Decisions Before Starting Phase 1
1. Should `adesh run --adesh-njit` default to `-O2` (so `AutoVectorizePass` runs automatically without passing `-O2`)?
2. Should Phase 1 start with **contiguous array load/store vectorization** (`i32[]`/`f32[]`) or **masked `if`/`else` lowering** (`VectorCmp` + `VectorBlend`)?
