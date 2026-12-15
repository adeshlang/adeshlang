# Phase 28 Repository Audit

**Audit scope:** checked-out `main` at `d5782bf` (merge of PR #80), plus the current working tree as observed on 2026-12-12. This is an implementation audit, not a certification. Claims below identify concrete source locations; a symbol or example alone is not treated as proof that semantics hold across engines.

## Repository and PR baseline

The local `main` and `origin/main` point to `d5782bf`, which merges PR #80 (`fix(parity): three-engine match/defer/stdlib Cranelift parity`). PR #80 is about three-engine parity, JIT bridge fast paths, cache changes and runtime exports. It adds/contains the native-JIT `HandleSlab` in `src/backends/jit/native/runtime_bridge.rs`; the separate AOT slab is in `src/backends/aot/runtime_bridge.rs`. These are distinct engine-local tables, not one universal runtime table. PR #80 does not itself establish a unified resource lifecycle or the full set of handle guarantees in this phase.

The working tree already contained edits in `examples/arc/02_strong_references.adesh`, `src/backends/common/lir/lower/memory.rs`, `src/backends/common/lir/lower/statements.rs`, `src/backends/jit/native/compiler.rs`, `src/backends/native/lower.rs`, `src/cli/backends.rs`, `src/cli/parsing.rs`, and `src/execution/runtime_core/interpreter/arc_bridge.rs`. These were not created or altered for this audit. Changes in overlapping runtime/backend files must be reconciled with their owner before implementation.

The requested `src/memory/` exists, but substantial memory infrastructure also lives in `src/utils/memory.rs`, `src/typesystem/value_optimized.rs`, `src/execution/`, and `crates/adesh-runtime`. There is no standalone `crates/adesh-runtime/src/handle_slab.rs` or unified handle manager located by the audit.

## Existing implementation and relevant source files

| Area | Located implementation |
|---|---|
| Ownership/borrow runtime support | `src/utils/memory.rs` (`OwnershipTracker`, `BorrowChecker`, `LifetimeTracker`, `Unique`, `Shared`, `Weak`, allocators, tracking); `src/execution/runtime_core/interpreter_impl/statement_helpers.rs`; `src/ir/mir/ownership_graph.rs` |
| Compile-time memory checks | `src/parsing/compile_time_memory_safety/{mod,ownership,borrow,lifetime,state,error,detection,utils}.rs`; `src/parsing/ownership.rs`; `src/parsing/ownership_enhanced.rs` |
| Runtime values | `src/typesystem/value_optimized.rs`; `src/backends/common/builtins.rs`; interpreter implementation under `src/execution/runtime_core/` |
| Interpreter lifecycle | `src/execution/runtime_core/interpreter_impl/scope_management.rs`, `statement_helpers.rs`, `exec/stmt.rs`, `interpreter_core.rs` |
| Native JIT handles | `src/backends/jit/native/runtime_bridge.rs` (`HandleSlab`, thread-local `RUNTIME_VALUES`) |
| AOT handles | `src/backends/aot/runtime_bridge.rs` (`AotHandleSlab`, thread-local `AOT_RUNTIME_VALUES`) |
| Drop/defer/unwind paths | `src/backends/common/lir/lower/{memory,statements}.rs`; `src/backends/native/lower.rs`; `src/backends/wasm_backend/old.rs`; `src/backends/jit/native/compiler.rs`; `crates/adesh-runtime/src/unwind_abi.rs`; `src/memory/raii/mod.rs` |
| Allocators | `src/utils/memory.rs`; `src/memory/allocators/mod.rs`; `crates/adesh-runtime/src/allocator/{mod,arena,pool,system}.rs`; `crates/adesh-runtime/src/allocator_v2.rs`; `src/backends/aot/memory/` |
| FFI/runtime ABI | `crates/adesh-runtime/src/{abi,abi_v1,native_abi,lib}.rs`; `crates/adesh-codegen/src/abi/`; `crates/adesh-object/src/abi.rs`; `linker/src/abi/` |
| CLI stats | `src/cli/memory_stats.rs`; `src/execution/runtime_core/interpreter/memory_stats.rs`; CLI parsing/dispatch in `src/cli/` |
| Existing tests/examples/docs | `tests/ownership.rs`, `tests/borrow/`, `tests/memory/`, `tests/memory_safety/`, `tests/production*_memory_safety_tests.rs`, `tests/native_phase19_memory_lifetime_test.rs`, `tests/native_phase19_win64_seh_test.rs`, `tests/backend_parity_test.rs`; `examples/memory*`, `examples/ownership/`, `examples/arc/`; `docs/memory-safety-guide.md`, `docs/memory/memory_management_research.md`, `docs/ARCHITECTURE_AND_DESIGN.md`, `docs/backends-guide.md`, `linker/docs/architecture.md` |

## Implemented functionality (bounded claims)

- `OwnershipTracker` has atomic ownership/borrow state and APIs for shared and mutable borrow acquisition/release, move and poisoning. It is a runtime tracking primitive; its own module explicitly says it is not a full borrow checker.
- A compile-time memory-safety subsystem has distinct ownership, borrow and lifetime passes/state and diagnostics. MIR has an ownership graph. The presence of these components does not prove whole-program Rust-equivalent borrow checking or consistent invocation by every compilation pipeline.
- `Shared<T>` uses `Arc`-backed storage and `Weak<T>` uses `std::sync::Weak`; final payload destruction follows Rust `Arc` drop semantics. This is an explicit shared-ownership primitive in the host implementation. Strong cycles still leak by reference-counting semantics.
- `Unique<T>` wraps a value and ownership tracker and does not implement `Clone`; its Rust value is dropped with normal Rust drop semantics. This wrapper alone does not establish language-wide move-only enforcement.
- Interpreter scopes carry trackers for non-copy values and have explicit scope cleanup paths. Existing tests cover selected ownership, borrow, drop/defer, and runtime cases.
- Both JIT bridge slabs use a `u64` tagged ABI word with 32-bit slot index and a 28-bit generation. Lookup validates tag, slot existence, generation, and occupied value. The native slab is thread-local, avoiding a global mutex for table access.
- Runtime has explicit allocator interfaces/implementations, including system, pool and arena allocation. `crates/adesh-runtime/src/allocator/arena.rs` checks alignment/overflow and returns null on failed growth; its tests cover large alignment and reset reuse.
- Runtime ABI has drop callbacks for arrays/closures and panic/unwind support with platform-specific behavior. Tests cover selected phase 19/20 resource cleanup and Windows SEH paths.
- Existing memory stats report interpreter/JIT variable/type/layout statistics. They are not the requested allocation-event profiler or heap fragmentation report.

## Partially implemented functionality

- **Lifecycle states:** tracker states include Unique, Shared, Moved, Borrowed, BorrowedMut and Poisoned, but not the full requested initialized/dropping/dropped/invalid state machine. Runtime tracker use is not shown to cover every managed value.
- **Borrow/lifetime analysis:** compiler passes and tests exist, but coverage/integration across all frontends and engines needs end-to-end verification. Dynamic runtime references remain represented in several separate forms.
- **Drop elaboration:** LIR lowering emits cleanup/defer paths, and unwind tests exercise selected control flow. There is no demonstrated unified drop-elaboration pass that handles all composites, partially initialized fields, moves, all exits and all four engines.
- **Generational handles:** lookup checks generation and occupancy, but removal increments with wrap back to generation 1. A sufficiently old stale handle can therefore become valid again after wrap. Slots are reused; no exhaustion/retirement policy prevents that. The two slabs duplicate logic and expose engine-specific semantics.
- **Handle typing:** handle encoding identifies tag/index/generation, while per-operation resource-type compatibility and forged-handle resistance are not generally encoded by a type token. Internal generated-code contracts document assumptions; this is not a hardened FFI capability.
- **Concurrency:** the JIT handle slabs are thread-local; cross-thread use is disallowed by the bridge contract. This avoids same-slab concurrent races but does not provide a portable transferable handle protocol. ARC maps/bridges have separate synchronization.
- **Arena semantics:** raw bump/arena allocation and bulk reset exist. Reset cannot run arbitrary language destructors for objects allocated into raw regions; lifetime/escape exclusion must be proven by compiler or API contract.
- **Instrumentation:** counters and CLI memory stats exist, but no unified optional per-allocation source/type/category profiler or fragmentation estimator was found.
- **Resource RAII:** Rust runtime types naturally use `Drop`, and language examples use scope/defer patterns. A complete language-level owned/borrowed/shared OS-handle abstraction spanning files, sockets, processes, threads, mappings and FFI was not located.
- **Engine parity:** the retired Cranelift NJIT-specific cases were removed from the active tests; retained parity coverage compares interpreter and Adesh NJIT. AOT has its own bridge and tests, but the requested full lifecycle matrix with destruction order/resource cleanup across active engines is not evidenced.

## Missing or unverified functionality

- A single documented, enforced lifecycle contract shared by compiler, interpreter, both JITs, AOT and FFI.
- Non-wrapping handle generation exhaustion behavior, exact-once release/destructor validation, stale/double-release counters, type compatibility enforcement and serialization/architecture-independent public handle conversion.
- Verified, generic drop elaboration for reverse declaration order, partial initialization, moved fields, conditional drops, return/break/continue/error/panic paths and nested composite destructor order across all engines.
- A uniform runtime policy for destructor failure and cleanup continuation; behavior must match existing abort/unwind platform policy.
- Full OS resource ownership/transfer APIs and ownership documentation at FFI boundaries.
- First-class allocation profiling flags for all requested modes, optional source metadata, per-category/per-resource counters, allocation failure counters and fragmentation statistics.
- Reproducible benchmark suite for allocator/handle/destructor/profile overhead and all requested allocation patterns.
- Dedicated handle-generation overflow, concurrency, stale access, double release, partial-init, high-volume resource and four-engine conformance stress tests.
- Phase 28 CI coverage, sanitizer/Miri/fuzzer jobs and a certification record. Existing CI/test names are not certification evidence for these new requirements.

## Existing memory-safety weaknesses and risks to investigate

1. **Generation revival:** both slab algorithms need inspection and tests around wrap; native `HandleSlab::remove` explicitly wraps a 28-bit generation to 1. This violates the no-revival requirement. AOT uses a separate copy and must be assessed independently.
2. **Handle ABI assumptions:** slab handles are tagged `u64` values documented in generated-code terms. Validate tag checks and all conversion paths at C ABI boundaries; do not treat any arbitrary integer as a safe object capability.
3. **OwnershipTracker is advisory runtime state:** atomic counters help detect conflicts, but cannot substitute for compiler borrow checking. Audit all call sites for balanced borrow release and move invalidation, especially error/panic exits.
4. **Manual unsafe allocator/FFI code:** allocator, ABI callbacks, runtime bridge and native backend contain unsafe pointer operations. Each requires local layout/provenance/lifetime and callback ownership arguments; Rust-side safety does not imply source-language soundness.
5. **Raw arena reset:** reset invalidates every allocation in the region. Any escaped reference becomes invalid unless compiler/API invariants prevent escape; raw allocator code cannot enforce this itself.
6. **Parallel cleanup implementations:** interpreter, LIR/native, AOT and WASM have distinct paths. Divergent exceptional exits and destructor ordering remain a likely semantic risk until parity tests directly observe destruction.
7. **Cycle claims in examples/docs:** some materials describe cycle breaking or no leaks as broad guarantees. Ordinary `Arc`/reference counting does not reclaim strong cycles; documentation should state this precisely and use weak back references.

These are audit findings or risks, not a declaration that each path is exploitable. Each requires targeted reproduction/proof before severity is finalized.

## Existing performance bottlenecks / cost centers

- Interpreter ownership tracking allocates `Arc<OwnershipTracker>` per tracked binding in some paths and uses atomic compare/exchange loops for borrow transitions.
- Native/AOT handle tables use `RefCell` around `Vec` plus a free-list; lookup is constant-time and thread-local, but both independently maintain vectors/free-lists and generation encoding/validation.
- `Shared<T>` uses atomic reference counts even where values might be thread-confined; any change requires measurement and preservation of public thread-safety semantics.
- Allocation statistics currently focus on program variables/layout, not allocator events. This makes heap contention, fragmentation and profile overhead impossible to compare reliably from current reports.
- Arena allocators favor cheap bulk release, but are unsuitable where per-object destructors or escapes must be honored. No performance conclusion should be drawn without matching lifetime workloads.

## Execution-engine differences

| Feature | Interpreter | Cranelift NJIT | Adesh NJIT | AOT |
|---|---|---|---|---|
| Ownership | Runtime `OwnershipTracker` attached to selected environment bindings; compiler checks precede execution where wired. Not proven universal. | Source ownership checks are shared with compiler pipeline; JIT bridge values use native runtime handles. Full lifecycle parity unverified. | Native lowering and ARC bridge have dedicated ownership/drop paths; current working tree includes edits in these areas. Full lifecycle parity unverified. | Compiled through AOT lowering/runtime bridge and C ABI; independent handle slab. Full lifecycle parity unverified. |
| Borrowing | `BorrowChecker`/`LifetimeTracker` plus runtime tracker; integration breadth unverified. | Compile-time checks expected before lowering; runtime handle ABI does not encode borrow lifetime. | Native lowering has separate borrow/memory code paths; parity unverified. | Static checks plus ABI/runtime contracts; parity unverified. |
| Drop semantics | Scope management/interpreter cleanup/defer; test coverage is selective. | LIR cleanup/defer and runtime callbacks; exact all-exit behavior unverified. | Native lowering and unwind support, with Windows-specific tests; exact general behavior unverified. | AOT runtime callbacks and separate lowering; exact parity unverified. |
| Handle lifecycle | No equivalent per-value JIT slab identified for ordinary interpreter values. | Native JIT `HandleSlab` in `src/backends/jit/native/runtime_bridge.rs`, thread-local. | Adesh bridge/ARC mechanisms are distinct; do not assume same table. | `AotHandleSlab` in `src/backends/aot/runtime_bridge.rs`, thread-local. |
| Resource cleanup | Host Rust drops plus interpreter scope/defer paths. | JIT bridge handles and generated cleanup paths. | Native bridge/lowering cleanup paths. | AOT bridge/runtime ABI cleanup. Cross-engine observable equivalence not yet demonstrated. |
| Allocation profiling | Variable/layout stats available; allocation event profile not found. | JIT memory stats available; event/source profiler not found. | CLI/JIT stats available; event/source profiler not found. | AOT allocation-event report not found. |

## Architecture inconsistencies

- `src/memory/` exists beside the older/larger `src/utils/memory.rs` memory subsystem, while runtime allocators also live in `crates/adesh-runtime`; ownership of canonical APIs is not obvious.
- Native JIT and AOT have parallel, private slab implementations. This invites drift in generation, reclamation, encoding and diagnostics.
- Compile-time memory safety, MIR ownership graph, interpreter trackers and backend cleanup each model part of lifecycle with no single phase-boundary contract evident from this audit.
- Runtime stats, interpreter stats and JIT stats have different meanings and are not a common allocation instrumentation API.
- Documentation and examples sometimes overstate guarantees (for example cycle reclamation) relative to explicit strong-reference semantics.
- The prompt names the four execution engines, but a few repository docs refer to three-engine parity; AOT conformance must be explicitly separate and then included in the same acceptance matrix.

## Diagnostic registry audit

`src/diagnostics/registry.rs` is the existing structured registry. It already includes ownership/lifetime and borrow-related Rust-compatible codes such as E0106, E0382, E0499, E0502, E0505, E0506 and E0597. No `MEM-E###` entries were found in that registry. Runtime/parser error mapping also has ownership and runtime phases (`src/parsing/error.rs`). New phase-specific diagnostics must therefore be mapped against these existing meanings first; E0382/use-after-move, borrow conflict and outliving-owner concepts must not receive duplicate codes merely because the prompt suggests new labels.

## Feature matrix summary

| Feature | Interpreter | Cranelift NJIT | Adesh NJIT | AOT |
|---|---|---|---|---|
| Ownership | Partial: trackers + compile-time checks; end-to-end scope unverified | Partial: checks and bridge handles; parity unverified | Partial: native lowering/ARC paths; parity unverified | Partial: checks and AOT runtime; parity unverified |
| Borrowing | Partial: borrow/lifetime machinery; coverage incomplete | Partial: static checks; dynamic ABI lifetime unverified | Partial: native-specific lowering; parity unverified | Partial: static checks and ABI contract; parity unverified |
| Drop semantics | Partial: scope/defer cleanup | Partial: LIR cleanup/unwind paths | Partial: native cleanup/unwind paths | Partial: AOT callbacks/cleanup |
| Handle lifecycle | Not equivalent to JIT slab for ordinary values | Partial: generation checked, but wraps; internal thread-local slab | Partial: distinct native mechanisms; verify separately | Partial: separate generation slab; verify wrap and parity |
| Resource cleanup | Partial: interpreter scope and host drops | Partial: generated cleanup/bridge | Partial: generated cleanup/bridge | Partial: AOT ABI/runtime cleanup |
| Allocation profiling | Partial: variable/layout stats only | Partial: JIT memory stats only | Partial: JIT memory stats only | Missing/unverified event profile |

## Recommended implementation order

1. Freeze a precise inventory/API map and protect pre-existing edits; add no competing owner/lifecycle table.
2. Define invariants and failure policy at existing compiler/runtime boundaries. Audit diagnostic registry before reserving codes; avoid string-code duplication.
3. Fix and unify slab lifecycle behavior (retire slots on generation exhaustion, exact-once remove, type/ABI checks) with focused unit/property tests for native and AOT.
4. Trace compiler ownership/borrow/lifetime pass invocation and write regression tests for specific gaps before changing HIR/MIR interfaces.
5. Specify and complete drop elaboration, then test order and every exit path in interpreter, Cranelift, Adesh NJIT and AOT independently.
6. Audit `Shared`/`Unique`/`Weak` semantics and cycle documentation; change only demonstrated defects.
7. Add/complete explicit resource wrappers and FFI ownership contracts.
8. Consolidate allocator interfaces only after mapping existing APIs; improve only measured correctness/performance issues.
9. Add opt-in unified allocation/handle diagnostics, then fragmentation metrics with clearly stated estimator limits.
10. Expand four-engine conformance, stress/concurrency/security testing and CI; establish benchmarks before claiming optimization.
11. Update architecture docs from verified behavior and complete a criterion-by-criterion certification report. Do not certify Phase 28 until all mandatory criteria are evidenced.

## Audit validation and limitations

This stage used repository source inspection, `git` history/state, tracked source inventories, existing tests/docs/examples and the GitHub PR #80 record. No source implementation file was changed. No test suite was run because this stage is a read-only audit; later stages must run targeted tests after specific changes. The audit identifies implementation locations and the current tree state, but does not execute all engine paths or certify soundness, performance, platform coverage or race freedom.

## Post-audit implementation note

### Interpreter socket ownership

Follow-up inspection found the TCP stream, TCP listener and UDP registries retained strong `Arc` references. That could keep OS sockets alive after the language value was gone. TCP stream lookup is needed by TLS, so its registry now stores weak references and prunes expired entries; TLS calls the shared lookup helper and validates the runtime type tag. Listener and UDP registries had no lookup consumers and were removed. TCP/UDP now share a checked monotonic ID allocator that retires on overflow. Focused local-port lifecycle, ID overflow and TLS type-validation regressions passed. See `PHASE28_RESOURCE_MANAGEMENT.md` for exact semantics and remaining gaps.

The AOT/native process-table inspection found that high-level process operations used OS PIDs as language handles. This was changed to opaque monotonic high-level IDs, separate from the returned PID and from the low-level `sys_spawn`/`sys_wait` ABI. Handle overflow fails closed and attempts to terminate and reap a just-spawned child. Focused process-handle and overflow tests passed. Explicit wait is still required after kill; dropping a language wrapper does not yet release the global child table entry. File descriptors are removed on close, with in-flight operations retaining a safe `Arc` lease; descriptor overflow and shutdown cleanup policies remain open.

After the local engine-test cleanup, the full library unit suite passed with 902 passed and 1 ignored. The standalone `adesh-runtime` crate passed all tests serially after process-handle changes (149 unit tests plus its integration targets). A default-parallel run once had a Windows `STATUS_INVALID_HANDLE` exit in the web-protocol integration target; a subsequent stress test also flaked when another Cargo suite ran concurrently, then passed in isolation and in the full serial run. The cause is not established; runtime stress outcomes should be reviewed without concurrent test-suite execution.

Cross-engine testing remains incomplete. The phase 22 differential parity suite passed four tests before `parity_capability_diagnostics` stalled. The case reproduced in isolation; a bounded direct CLI reproduction of its WASM build timed out after 30 seconds with only an unused-import warning. The test process was stopped after the reproduction. Do not count this suite as passing.

Subsequent Phase 28 work changed both JIT and AOT slab removal to retire a slot instead of wrapping its generation, and assigned separate domain bits to native JIT, runtime-crate and AOT handles. Six focused slab tests and five existing native memory-lifetime integration tests passed for those changes. Details are in [PHASE28_HANDLE_LIFECYCLE.md](PHASE28_HANDLE_LIFECYCLE.md). This update supersedes the audit's baseline observation that the checked-in slabs wrapped generations; it does not change the remaining gap analysis or imply Phase 28 certification.

The runtime `OwnershipTracker` was also updated to keep its underlying owner state separate from active borrow indicators. This prevents borrow release from restoring a shared, moved or poisoned value to `Unique`, and makes immutable borrow count saturation fail closed. Six ownership integration tests and the internal saturation unit test have passed. See [PHASE28_OWNERSHIP_MODEL.md](PHASE28_OWNERSHIP_MODEL.md).

The pointer-oriented `adesh-runtime::allocator::SystemAllocator` was changed to reject zero-byte allocation and to expose deallocation/reallocation as unsafe operations with exact-layout safety contracts. Three focused tests initially passed; the expanded allocator-family suite now passes 9/9, and runtime-crate Clippy passed with warnings denied. See [PHASE28_ALLOCATOR_DESIGN.md](PHASE28_ALLOCATOR_DESIGN.md). Obsolete architecture-guide references to a runtime GC were corrected; they were documentation errors, not evidence of a collector implementation.

The language runtime bump allocator was then corrected for actual-address alignment, overflow-aware chunk growth, exact chunk layouts, and deterministic reverse-order destructor execution for typed allocations on reset/drop. Destructor panics no longer interrupt cleanup of other values or chunks. A per-thread opt-in report now instruments the existing arena/bump helper APIs and records source totals, deallocations, failures and saturating counters. Four bump tests and three report tests passed. This does not yet provide heap-wide allocation interception, source locations, stale-handle reporting, fragmentation estimates, or CLI flags; those remain outstanding. See [PHASE28_ALLOCATOR_DESIGN.md](PHASE28_ALLOCATOR_DESIGN.md) and [PHASE28_DIAGNOSTICS.md](PHASE28_DIAGNOSTICS.md).

### 2026-12-14 continuation

Abandoned high-level process wrappers can now call `processRelease` (native ABI + interpreter builtin; stdlib `close`/`release`). FD allocation fails closed on overflow. `--trace-resources` records a bounded process/FD lifecycle ring. Concurrent Shared/Weak and allocation-stress execution tests were added. Phase 28 remains uncertified; see [PHASE28_IMPLEMENTATION_REPORT.md](PHASE28_IMPLEMENTATION_REPORT.md).
