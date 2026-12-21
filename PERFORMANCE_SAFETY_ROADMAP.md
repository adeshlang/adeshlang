# AdeshLang Performance and Safety Roadmap

## Goals

1. C/Rust-class native runtime performance for predictable, typed code.
2. Go-class warm incremental build latency.
3. Very small production binaries without weakening ABI, type, ownership, or
   memory-safety guarantees.

The goals are measured independently: runtime throughput/latency, cold and
warm compile time, peak compiler memory, and final image size.

## Safety contract

Every optimization must preserve:

- typed HIR validation before native lowering;
- ownership/borrow and escape facts as conservative proofs (unknown means
  heap/checked behavior, never an unsafe assumption);
- Machine IR verification before and after optimization, allocation, and
  target encoding;
- target ABI, relocation, unwind, TLS, and object-format validation;
- W^X for JIT memory and authenticated cache artifacts;
- deterministic output when deterministic builds are requested.

## Phases

### Phase 1 — Fast and safe foundation (started)

- Centralize O0/O1/O2/O3/Os/Oz policy across AOT and NJIT.
- Keep size modes free of unnecessary inlining and scheduling.
- Verify Machine IR around LTO in debug builds and when explicitly requested.
- Add compile-time, cache-hit, instruction-count, and output-size telemetry.
- Add regression tests for policy boundaries and safety refusals.

### Phase 2 — Warm compilation

- Persist AST/HIR/type/MIR fingerprints per module.
- Cache only verified, target-keyed ADOB objects.
- Include compiler version, target ABI, feature set, optimization policy,
  standard-library ABI, and safety mode in every cache key.
- Add a compiler-server mode to retain parsed modules and type tables in memory.
- Invalidate dependents from an import/type/ABI dependency graph.

### Phase 3 — Parallel compilation

- Compile independent modules/functions in parallel after type checking.
- Give each worker an isolated backend and verifier; merge only verified ADOB.
- Keep deterministic ordering at the merge/link boundary.
- Bound workers and memory to prevent resource exhaustion.

### Phase 4 — Runtime performance

- Escape analysis and stack promotion, conservatively falling back to heap.
- Range analysis and bounds-check elimination with proof guards.
- Monomorphization/specialization for hot generic and monomorphic calls.
- Devirtualization and direct-call lowering.
- Unboxed scalar representations and allocation-free iterator/string paths.
- Better register-pressure modeling, spill reuse, and target CPU tuning.
- PGO for hot paths, guarded by profile validity and ABI identity.

### Phase 5 — Size reduction

- ThinLTO by default; full LTO only on request.
- Function/data section GC, safe/all ICF according to mode, and constant-pool
  merging.
- Compact unwind/debug metadata and symbol stripping in Oz.
- Remove runtime helper duplication and use size-aware intrinsic lowering.
- Measure padding and alignment waste per output section.

### Phase 6 — Certification

- Cross-target debug test matrix.
- Fuzz parser, type checker, object reader, linker relocations, and cache input.
- Differential tests against the interpreter and checked runtime.
- Benchmark gates for speed, size, compile time, peak memory, and determinism.
- Release certification remains pending until this matrix is complete.

## Current implementation

The codegen pipeline now propagates the complete optimization level to machine
peephole optimization, uses bounded O2/O3 inlining, and avoids size-increasing
scheduling in Os/Oz. The next code change is the verified-cache and compiler
telemetry layer; no cache result may bypass IR verification or ABI validation.

## Requested capability checklist

### Runtime track

- typed HIR to compact SSA/Machine IR lowering;
- ownership and escape analysis with conservative stack promotion;
- generic monomorphization and specialization;
- monomorphic devirtualization and direct calls;
- range-based bounds-check elimination;
- spill-aware register allocation improvements;
- profile-guided hot-function and branch optimization;
- x86-64-v3/AVX2/AVX-512, ARM NEON, and RISC-V feature tuning;
- unboxed integers/floats and minimized tagged values;
- allocation-free hot strings, arrays, maps, and iterators;
- compact unwind/debug metadata and size-mode stripping;
- linker GC, ICF, section compression, and function/data merging.

### Compile-time track

- module and function-level incremental compilation;
- persistent content-addressed AST/HIR/type/MIR caches;
- parallel parsing, type checking, lowering, and code generation;
- fast mode that skips expensive analyses while retaining safety checks;
- ThinLTO by default and FullLTO only for maximum optimization;
- fewer parser/lowering allocations and clones;
- indexed symbol/type tables instead of repeated global scans;
- permanently cached standard-library ADOB objects;
- cached native objects and final link inputs;
- compiler-server mode for warm builds;
- a fast debug-build profile separate from production optimization.
