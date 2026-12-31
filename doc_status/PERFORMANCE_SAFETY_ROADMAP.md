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

### Phase 1 — Fast and safe foundation (complete)

- [x] Centralize O0/O1/O2/O3/Os/Oz policy across AOT and NJIT.
- [x] Keep size modes free of unnecessary inlining and scheduling.
- [x] Verify Machine IR around LTO in debug builds and when explicitly requested.
- [x] Add compile-time microsecond/millisecond, instruction-count, object-count,
  and serialized ADOB-size telemetry to `CompilerStats`.
- [x] Add regression tests for optimization policy and fast-mode safety policy.

### Phase 2 — Warm compilation

- [x] Persist AST/HIR/type/MIR fingerprints per module with atomic publication.
- [x] Cache only verified, target-keyed ADOB objects.
- [x] Include compiler version, target ABI, feature set, optimization policy,
  standard-library ABI, and safety mode in every cache key.
- [x] Add a compiler-server mode to retain parsed AST/HIR/type/MIR stages in memory.
- [x] Invalidate dependents from the reverse import/interface dependency graph.

### Phase 3 — Parallel compilation

- Compile independent modules/functions in parallel after type checking. The
  codegen driver now parallelizes independent module lowering and object
  emission with one backend instance per worker.
- [x] Give each worker an isolated backend and verifier; merge only verified ADOB.
- [x] Keep deterministic ordering at the merge/link boundary.
- [ ] Bound workers and memory to prevent resource exhaustion.

### Phase 4 — Runtime performance

- [x] Escape analysis and stack promotion, conservatively falling back to heap.
- Escape analysis now exposes `stack_promotable_vars` from HIR and treats
  unknown calls, stores, async capture, sharing, and indexing as escaping.
  Native lowering now consumes the proof for fixed-size local allocations up
  to 4096 bytes and emits a stack-frame address with `noalias` metadata.
  Dynamic and uncertain allocations retain the tracked heap path.
- [x] Constant-index bounds-check elimination with proof guards, including
  constants materialized in a virtual register. General loop range proofs
  remain open.
- Monomorphization/specialization for hot generic and monomorphic calls.
- Devirtualization and direct-call lowering.
- Unboxed scalar representations and allocation-free iterator/string paths.
- Better register-pressure modeling, spill reuse, and target CPU tuning.
- PGO for hot paths, guarded by profile validity and ABI identity.

### Phase 5 — Size reduction

- [x] ThinLTO by default through `DriverConfig`, with FullLTO available via
  explicit `with_lto_mode(LtoMode::Full)`.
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

## Completed implementation ledger

- [x] O2/O3 bounded inlining budgets are centralized in `OptLevel`.
- [x] O0–Oz peephole levels are preserved through post-allocation cleanup.
- [x] Os/Oz skip size-increasing instruction scheduling.
- [x] LTO input and output Machine IR are verified in debug builds and with
  `ADESH_VERIFY_IR`.
- [x] Fast compilation policy keeps cheap correctness-preserving passes and
  disables expensive global, loop, memory, and vector passes.
- [x] AOT cache object and metadata publication is atomic.
- [x] AOT cache objects require a matching digest sidecar before reuse.
- [x] Corrupted cache objects are rejected.
- [x] AOT cache hit/miss counters are exposed through `CacheStats`.
- [x] Independent native modules compile in parallel with isolated backends and
  deterministic output order.
- [x] HIR escape analysis treats unknown calls, stores, async capture, sharing,
  indexing, and explicit frees conservatively.
- [x] Proven fixed-size local allocations up to 4096 bytes use stack storage
  with `noalias` metadata in native lowering.
- [x] Codegen telemetry records compile duration, generated instructions,
  emitted objects, and serialized ADOB bytes.

## Current implementation

Phases 1 and 2 are complete. Phase 2 cache hardening now includes persistent
serialized AST/HIR/type/MIR artifacts, a user-facing JSONL compiler-server
process, and deterministic transitive invalidation across the import/type/ABI
dependency graph. Phase 3 parallel module codegen and the first Phase 4
escape-analysis/native stack-promotion slice are also implemented.

### Phase 2 implementation record — persistent semantic compilation

The next Phase 2 slice persists per-module AST, HIR, type, and MIR fingerprints
in the existing target-local cache. The cache will load defensively, publish
updates atomically, and invalidate reverse dependents when an interface hash
changes. Unknown, malformed, or incomplete cache state must force a rebuild;
it must never be treated as a proof that stale compiler artifacts are valid.

This phase is complete. The cache index and semantic artifacts are target-local,
content-derived, atomically published, and defensive on read; the compiler
server retains and reuses all semantic stages across process restarts; and
reverse dependency invalidation is deterministic and transitive.

## Requested capability checklist

### Runtime track

- [x] typed HIR to compact SSA/Machine IR lowering;
- [x] ownership and escape analysis with conservative stack promotion;
- generic monomorphization and specialization;
- monomorphic devirtualization and direct calls;
- range-based bounds-check elimination;
- spill-aware register allocation improvements;
- profile-guided hot-function and branch optimization;
- x86-64-v3/AVX2/AVX-512, ARM NEON, and RISC-V feature tuning;
- unboxed integers/floats and minimized tagged values;
- allocation-free hot strings, arrays, maps, and iterators;
- [x] compact unwind/debug metadata and size-mode stripping;
- [x] linker GC, ICF, section compression, and function/data merging.

### Compile-time track

- [x] module and function-level incremental compilation;
- [x] persistent content-addressed AST/HIR/type/MIR caches;
- [x] parallel module lowering and native object generation;
- [x] fast mode that skips expensive analyses while retaining safety checks;
- ThinLTO by default and FullLTO only for maximum optimization;
- fewer parser/lowering allocations and clones;
- indexed symbol/type tables instead of repeated global scans;
- permanently cached standard-library ADOB objects;
- cached native objects and final link inputs;
- [x] compiler-server mode for warm builds;
- a fast debug-build profile separate from production optimization.
