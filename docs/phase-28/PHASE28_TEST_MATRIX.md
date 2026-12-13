# Phase 28 Test Matrix

Updated: 2026-12-13

This matrix records observed coverage, not feature claims. A passing unit test for a helper does not establish language-level or cross-engine parity.

## Execution-engine matrix

| Area | Interpreter | Cranelift NJIT | Adesh Native JIT | AOT |
|---|---|---|---|---|
| Ownership checks | Partial evidence: full library tests plus `ownership`, ARC and backend-safety integration tests pass. Full soundness is not established. | Deprecated/removed in this checkout; no current execution path to verify. | Type/ownership validation is shared before execution; targeted native memory-lifetime tests pass, but move/drop runtime parity is incomplete. | Shared validation and internal AOT handle tests pass; complete language-level ownership/drop conformance is not established. |
| Borrowing | Tracker regressions pass; complete lifetime and NLL conformance remains open. | Deprecated/removed; not verified. | Compile-time checks run before backend; native borrow behavior is not fully parity-tested. | Compile-time checks run before backend; AOT borrow/drop conformance is not fully verified. |
| Drop semantics | `defer_tests` passes 11/11; this is not proof for every destructor, error or panic path. | Deprecated/removed; not verified. | LIR/drop lowering unit coverage exists; end-to-end reverse-order behavior across all exits remains incomplete. | AOT callbacks and internal tests exist; end-to-end parity remains incomplete. |
| Handle lifecycle | Ordinary interpreter values do not use the JIT slab. Socket/TLS lifecycle and type validation have focused tests. | Deprecated/removed; not verified. | Handle-slab stale generation, domain and overflow-retirement tests pass. | AOT slab stale generation, domain and overflow-retirement tests pass. |
| Resource cleanup | TCP/UDP/listener drop tests pass; ARC and weak-reference tests pass. Other OS resources remain incomplete. | Retired; its engine-specific tests were removed. | `test_all_backends_input` includes native-JIT parity, but no complete resource cleanup conformance. | Runtime crate process/allocator/I/O suites pass serially; language-level resource cleanup parity is incomplete. |
| Allocation profiling | Opt-in arena/bump helper counters and CLI output are tested; not heap-wide. | Deprecated/removed; not verified. | No engine-wide allocation attribution yet. | No engine-wide allocation attribution yet. |

## Checks run in the current continuation

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed. |
| `cargo check --lib` | Passed after the socket and ID allocator changes. |
| `cargo clippy --lib -- -D warnings` | Passed. |
| `cargo clippy -p adesh-runtime --lib -- -D warnings` | Passed after process-handle changes. |
| `cargo test --lib` | 902 passed, 1 ignored. |
| `cargo test -p adesh-runtime -- --test-threads=1` | 149 unit tests and all listed integration/doc-test targets passed serially after process transaction cleanup. |
| `cargo test --test ownership` | 6 passed. |
| `cargo test --test arc_tests` | 18 passed. |
| `cargo test --test defer_tests` | 11 passed. |
| `cargo test --test native_phase19_memory_lifetime_test` | 5 passed. |
| `cargo test --test production_memory_safety_tests` | 3 passed. |
| `cargo test --test production_backend_memory_safety_tests` | 6 passed. |
| `cargo test --test test_all_backends_input` | 10 passed, including native-JIT input parity. |
| `cargo test --test phase22_differential_parity_test` | Incomplete: four tests passed; `parity_capability_diagnostics` hung. Isolated rerun also hung; bounded direct reproduction timed out after 30 seconds. |

## Test reliability notes

- The runtime crate has intermittently exited with Windows `STATUS_INVALID_HANDLE` in the web-protocol integration target under earlier runs. Isolated reruns and the latest full serial run passed. A task stress assertion also flaked once while another Cargo suite was running at the same time, then passed isolated and in the serial full suite. The cause is not established.
- Avoid overlapping Cargo test suites when evaluating runtime concurrency stress.
- The hanging phase 22 case must be fixed or isolated before claiming cross-engine parity. Its failure is unrelated to a passing unit test count.

## Required coverage still missing

- Deterministic drop order and exact-once cleanup across supported engines and AOT for normal return, early return, errors, panic/abort, loop exits and partial initialization.
- Runtime handle concurrency, stale release, type confusion and shutdown stress across all supported handle domains.
- File/process/thread/socket/mutex/mapping/FFI-resource lifecycle conformance, including abandoned process wrappers.
- Heap-wide optional allocation statistics, per-resource counters, trace output, fragmentation measurements and instrumentation overhead.
- Windows, Linux, macOS, WASM, 32-bit, AArch64 and RISC-V validation where supported.
- Sanitizer, fuzz, property-based and benchmark jobs with recorded configurations.
