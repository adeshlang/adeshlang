# Phase 28 Test Matrix

Updated: 2026-12-14

This matrix records observed coverage, not feature claims. A passing unit test for a helper does not establish language-level or cross-engine parity. All checks below were run in **debug** builds only.

## Execution-engine matrix

| Area | Interpreter | Cranelift NJIT | Adesh Native JIT | AOT |
|---|---|---|---|---|
| Ownership checks | Partial evidence: full library tests plus `ownership`, ARC and backend-safety integration tests pass. Full soundness is not established. | Deprecated/removed in this checkout; no current execution path to verify. | Type/ownership validation is shared before execution; targeted native memory-lifetime tests pass, but move/drop runtime parity is incomplete. | Shared validation and internal AOT handle tests pass; complete language-level ownership/drop conformance is not established. |
| Borrowing | Tracker regressions pass; complete lifetime and NLL conformance remains open. | Deprecated/removed; not verified. | Compile-time checks run before backend; native borrow behavior is not fully parity-tested. | Compile-time checks run before backend; AOT borrow/drop conformance is not fully verified. |
| Drop semantics | `defer_tests` passes; break/continue defer order verified differentially. | Deprecated/removed; not verified. | LIR/drop lowering unit coverage (`ArcDrop`, `value_drop`); end-to-end reverse-order behavior across all exits remains incomplete. | AOT callbacks and differential share/defer pass when debug runtime archive is present. |
| Handle lifecycle | Ordinary interpreter values do not use the JIT slab. Socket/TLS lifecycle and type validation have focused tests. | Deprecated/removed; not verified. | Handle-slab stale generation, domain and overflow-retirement tests pass. | AOT slab stale generation, domain and overflow-retirement tests pass. |
| Resource cleanup | TCP/UDP/listener drop/close tests pass; interpreter `processRelease` + owner-token drop tests pass; ARC/weak tests pass. | Deprecated/removed; not verified. | Uses shared runtime ABI when linked; no complete language wrapper conformance. | `processRelease`, FD overflow, shutdown reap unit tests pass. |
| Allocation profiling | Opt-in arena/bump helper counters, active smart-pointer counts, bump fragmentation estimate, and CLI output are tested; not heap-wide. | Deprecated/removed; not verified. | No engine-wide allocation attribution yet. | Resource-trace API/tests exist; no engine-wide heap attribution. |

## Checks run in the current continuation (debug)

| Check | Result |
|---|---|
| `cargo test -p adesh-runtime --lib process_handle -- --test-threads=1` | 7 passed |
| `cargo test -p adesh-runtime --lib resource_trace -- --test-threads=1` | 1 passed |
| `cargo test --lib process_release -- --test-threads=1` | 3 passed |
| `cargo test --lib break_emits_arc_drop -- --test-threads=1` | 1 passed |
| `cargo test --lib owned_object_drop -- --test-threads=1` | 1 passed |
| `cargo test --test phase28_resource_lifecycle` | 7 passed |
| `cargo test --test phase28_alloc_stress` | 2 passed |
| `cargo test --test phase28_memory_report` | 5 passed |
| `cargo test --test phase28_ownership_differential` | 2 passed (interp/NJIT/AOT) |
| `cargo test --test phase22_differential_parity_test` | Still incomplete historically (`parity_capability_diagnostics` hang); not re-certified here |

## Test reliability notes

- Prefer debug builds for Phase 28 verification in this branch; release suites were intentionally not used for this continuation.
- AOT differential cases require `scripts/build-runtime-archives.sh --profile debug --targets <host-triple>`; tests skip AOT with a stderr note when the archive is missing.
- Avoid overlapping Cargo test suites when evaluating runtime concurrency stress.
- The hanging phase 22 case must be fixed or isolated before claiming broader cross-engine parity.

## Required coverage still missing

- Deterministic drop order and exact-once cleanup across supported engines and AOT for normal return, early return, errors, panic/abort, loop exits and partial initialization.
- Runtime handle concurrency, stale release, type confusion and shutdown stress across all supported handle domains.
- File/thread/mutex/mapping/FFI-resource lifecycle conformance beyond process/socket paths.
- Heap-wide optional allocation statistics and instrumentation overhead measurements.
- Windows, macOS, WASM, 32-bit, AArch64 and RISC-V validation where supported.
- Sanitizer, fuzz, property-based and benchmark jobs with recorded configurations.
