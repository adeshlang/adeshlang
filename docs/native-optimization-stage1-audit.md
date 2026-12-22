# Native Optimization Infrastructure — Stage 1 Audit

This is a source-based audit of the current native optimization infrastructure.
It records the state after the shared-pipeline and Machine IR verification
foundation work in this checkout. It does not claim full SIMD, linker, or
cross-architecture certification.

## Current architecture

```text
Adesh source
  -> AST / HIR / MIR
  -> native lowering (`src/backends/native`)
  -> target-neutral Machine IR (`crates/adesh-codegen/src/machine_ir`)
  -> shared optimization pipeline (`crates/adesh-codegen/src/opt`)
  -> linear-scan allocation (`register_alloc`)
  -> x86-64 / AArch64 / RISC-V encoders
  -> ADOB object emission
  -> NJIT loader or `adeshlink`
```

The native lowering path and the codegen crate are separate from the existing
Cranelift-backed paths. NJIT and AOT still have integration points that need to
be unified further; this change does not remove or replace those existing
backends.

## Inspected subsystems

- `AGENTS.md` and workspace/crate manifests.
- `crates/adesh-codegen/src/machine_ir/` and Machine IR consumers.
- `crates/adesh-codegen/src/opt/` including CFG, loop, scalar, memory,
  register-coalescing, scheduling, and vectorization passes.
- `crates/adesh-codegen/src/register_alloc/`.
- x86-64, AArch64, and RISC-V target encoders and tests.
- `src/backends/native/` and `src/backends/jit/native/`.
- `crates/adesh-object/` and `linker/`.
- Existing debug tests and native SIMD/vector spill tests.

## Implemented in this stage

### Shared pass policy

`OptimizationPipelineConfig` now provides one pass policy for the shared
Machine IR pipeline. Individual scalar, memory, loop, coalescing, and
auto-vectorization passes can be enabled or disabled with
`OptimizationPassKind`. `OptimizationPipeline::with_config` also allows a
caller to provide an explicit CPU feature profile rather than using host
detection.

### Host CPU feature detection

`CpuFeatures::detect_host` reports x86 SSE/AVX features using Rust's runtime
feature queries and reports AArch64 NEON conservatively. RVV remains explicit
because a stable runtime query is not available in this codebase. The pipeline
still keeps auto-vectorization fail-closed; detecting a feature does not by
itself authorize an unsafe lowering.

### Reusable target description

`TargetDescription` now materializes the architecture, ABI, pointer and stack
properties, register counts, supported fixed/scalable vector widths, resolved
CPU features, and conservative relative instruction costs. Explicit target
features are normalized with ISA prerequisites (for example, AVX2 implies AVX
and SSE2). RISC-V vector width remains marked scalable rather than being
advertised as a fixed-width implementation.

### Machine IR vector verification

The verifier now validates vector shape, vector register class, optional vector
width metadata, and memory-only operands for vector loads/stores. Invalid
vector IR fails with a compiler diagnostic instead of reaching an encoder as
an unchecked generic instruction. `MachineFunction::alloc_vector_vreg` records
the vector lane type and byte width so later passes can preserve that contract.

## Gaps found and deliberately still pending

- Auto-vectorization remains analysis-only/fail-closed; it does not transform
  scalar loops into vector loops.
- Alias/dependence analysis is not yet strong enough to prove general loop
  legality, alignment, masked operations, or runtime alias checks.
- Register allocation remains linear scan. Live-range splitting and vector
  allocation support exist in parts, but graph coloring and complete target
  pressure/cost modeling are pending.
- x86-64 vector lowering has partial SSE/AVX paths; AArch64 and RISC-V vector
  execution coverage is incomplete and must not be marked fully supported
  without hardware or validated-emulator execution.
- NJIT and AOT do not yet expose a single end-to-end native compilation driver
  with shared pass reports, cache policy, and identical target configuration.
- ADOB and `adeshlink` have substantial implementations, but full PE/ELF/
  Mach-O ABI, dynamic linking, multi-object, and relocation certification
  remain separate work.
- Reproducible 15-run benchmark certification and cross-backend differential
  results are not established by this stage.

## Validation

Executed with the debug profile only:

```text
cargo check --workspace
cargo test -p adesh-codegen
```

Both commands passed after the Stage 3 changes, including 192 library tests and
all codegen integration tests. Release certification remains pending per
`AGENTS.md`.

Stage 3 debug validation also passed `native_phase6_compiler_e2e_test` (5
tests), `native_phase9_fuzz_regression_test` (3 tests), and the full
`adesh-codegen` suite (192 tests plus integration suites). The workspace check
continues to report only the existing unused-dependency warnings for `p384`,
`p521`, and `notify`.

## Stage 2 implementation status

Stage 2 now has a shared, conservative analysis layer in
`crates/adesh-codegen/src/opt/analysis.rs`. It reuses the existing dominator,
loop, and induction analyses; collects typed memory accesses; classifies
provenance conservatively; records dependency and reduction facts; and exposes
content-revision caching with invalidation and timing counters. The
auto-vectorizer consumes matching shared facts only for legality diagnostics
and remains fail-closed, so this stage does not introduce a SIMD transform.

The current implementation intentionally leaves general affine subscripts,
trip-count proofs, runtime alias checks, full provenance propagation, and
loop/reduction/memory transform integration for follow-up work. Unknown,
volatile, atomic, loop-carried, pointer-arithmetic, and unsupported arithmetic
cases reject vector legality rather than being guessed safe.

## Next todo list — Stage 2

Stage 2 is the next implementation milestone. It must establish trustworthy,
architecture-independent legality facts before Stage 3 performs any SIMD
transformation.

### Repository and design audit

- [x] Re-audit `machine_ir`, `opt`, vectorization, loop, memory, allocator,
  native NJIT, and native AOT integration points.
- [x] Record existing analyses and their owners before adding new ones.
- [x] Do not duplicate existing loop, reduction, or memory passes.

### Shared analysis framework

- [x] Add an analysis context with typed results and declared dependencies.
- [x] Add CFG and Machine IR revision tracking.
- [x] Add invalidation after transformations that change instructions, blocks,
  or memory effects.
- [x] Add safe caching keyed by function identity and IR revision.
- [x] Ensure stale analysis facts cannot be consumed after invalidation.

### Alias and memory facts

- [x] Implement conservative `MustAlias`, `MayAlias`, `NoAlias`, and `Unknown`
  classifications.
- [ ] Track stack, heap, global, immutable, argument, external, copied, and
  derived-pointer provenance.
- [x] Represent memory reads, writes, size, offset, alignment, region,
  volatility, atomicity, and ordering.
- [x] Keep volatile and atomic accesses outside ordinary load/store
  optimizations.
- [ ] Add tests for same allocation, distinct allocations, copies, derived
  pointers, overlap, and unknown external pointers.

### Loop dependence and reduction facts

- [x] Reuse existing loop and induction analyses.
- [ ] Add affine access handling for `a[i]`, `a[i + constant]`, `a[2*i]`, and
  `a[i + offset]`.
- [x] Record RAW, WAR, WAW, and scalar/memory loop-carried dependencies.
- [x] Reject unsupported or ambiguous pointer arithmetic conservatively.
- [x] Integrate existing reduction recognition without duplicating it.
- [x] Record identity, associativity, commutativity, overflow, floating-point,
  conditional, break, and continue constraints.

### Shared facts and reporting

- [x] Introduce a typed loop-facts result containing induction variables,
  trip-count information, memory accesses, aliases, dependencies, reductions,
  alignment, vector legality, and typed rejection reasons.
- [ ] Add optimization reports for successful facts and rejection reasons.
- [x] Report analysis time and cache hit/miss information.

### Integration and validation

- [x] Feed shared facts into vectorization legality; loop, reduction, and
  memory transform integration remains pending.
- [x] Keep auto-vectorization fail-closed; no aggressive SIMD transformation in
  Stage 2.
- [x] Preserve the existing four-way multi-accumulator reduction optimization.
- [x] Run codegen debug tests; NJIT/AOT debug coverage remains to be expanded.
- [x] Measure analysis overhead, cache effectiveness, structural cache memory,
  and existing raw-loop benchmarks in debug builds.

The measurement hooks are now covered by
`opt::analysis::tests::analysis_metrics_report_overhead_cache_and_memory` and
the deterministic Adesh workload at
`examples/perf/native_optimization_benchmark.adesh`. The analysis test reports
cold analysis time, warm-cache time, hit rate, fact counts, and a structural
memory lower bound. The debug loop harness covers both `raw_loops.adesh` and
the new optimization workload; it intentionally excludes release and external
optimized-reference runs.

### Explicitly pending after Stage 2

- [ ] SIMD loop transformation and scalar remainder generation (later SIMD
  stage; packed Machine IR exists but auto-vectorization remains fail-closed).
- [ ] Full target-specific vector register allocation.
- [ ] Cross-architecture execution certification.
- [ ] Release/performance certification; prohibited by `AGENTS.md` during local
  development and therefore remains pending.

## Next todo list — Stage 3: scalar optimization improvements

The source roadmap defines Stage 3 as scalar optimization work. This stage
must improve optimization quality without weakening the conservative Stage 2
legality boundary or changing checked/observable program semantics.

### Implemented in the current Stage 3 pass

- [x] Make local CSE memory-aware for repeated ordinary stack/symbol loads;
  avoid unsound rewrites of two-address arithmetic.
- [x] Improve stack dead-store elimination using access widths and overlap;
  unrelated stack loads no longer flush every candidate store.
- [x] Restrict load/store forwarding to matching ordinary widths and safe
  register/immediate sources.
- [x] Add zero/one/self arithmetic identities to strength reduction.
- [x] Expand move coalescing operand rewriting to memory and vector operands,
  including derived base/index registers.
- [x] Improve reduction facts by separating induction updates, deduplicating
  accumulators, and recording floating-point/conditional/reassociation
  constraints.
- [x] Make supported scalar unroll tiers configurable through
  `ADESH_LOOP_UNROLL_FACTOR` (`2`, `4`, or `8`) while retaining the existing
  four-way reduction path by default.
- [x] Remove speculative loop-rotation/peeling/unrolling reports where the
  generic Machine IR pass cannot prove a safe remainder/control-flow rewrite.

### Remaining Stage 3 work

- [x] Add SSA-aware global CSE/value numbering for two-address Machine IR;
  arithmetic rewrites carry current-value versions through the dominator tree.
- [x] Use the existing guarded native counted-loop lowering for canonical
  preheaders, explicit exits, and scalar remainder paths.
- [x] Use proven partial/full unrolling for register-promoted loops and add
  guarded Machine IR peeling plus invariant-guard unswitching; unproven
  multi-block forms remain unchanged.
- [x] Make reduction factor selection use body size, register-pressure caps,
  target-independent supported tiers, and existing reduction semantics.
- [x] Add profitability/pass reports with instruction counts and timing
  counters to `OptimizationPipeline::report`.
- [x] Expand debug parity coverage with native Phase 6/9 tests and codegen
  tests for GVN, DSE, forwarding, strength reduction, and unroll tiers.

General multi-block loop transformations remain fail-closed when explicit
side-effect, trip-count, and early-exit proofs are unavailable in lowered IR.

### Stage 4 and later

- [ ] Enable proven SIMD loop transformation and scalar remainder generation.
- [ ] Complete target-specific vector lowering and cross-architecture
  execution certification.
