# Phase 28 Continuation Checkpoint

Updated: 2026-12-13 (resumed work)

This note records where implementation paused so work can resume without repeating the repository audit or disturbing existing local changes.

## Working-tree instructions

- Continue in the existing checkout at `D:\Projects\AdeshLang`.
- The user confirmed that the removed Cranelift/adaptive/tiered JIT modules are deprecated and their removals are intentional. Keep those removals; do not restore them.
- Preserve all current staged and unstaged edits. Do not reset, clean, or stage unrelated changes.
- Work locally. Do not create or update a pull request unless the user asks.
- Phase 28 is incomplete; do not describe it as certified or production-complete.

## Implemented so far

- Completed and recorded the initial repository audit in `PHASE28_AUDIT.md`, including the PR #80 handle-slab context and the execution-engine feature matrix.
- Added initial Phase 28 architecture, ownership, handle lifecycle, allocator and diagnostics documents.
- Added the Phase 28 resource-management and test-matrix documents; the matrix explicitly records the retired Cranelift JIT path and incomplete cross-engine evidence.
- Corrected stale documentation that described AdeshLang as using garbage collection. The language remains GC-less and ownership-driven.
- Hardened native JIT and AOT generational handles against generation wrap/revival and cross-domain handle confusion, with focused tests.
- Fixed `OwnershipTracker` borrow-state accounting and added regressions.
- Hardened the runtime system allocator API, including zero-size behavior, unsafe contracts for raw pointer operations and an owned RAII allocation wrapper.
- Improved the bump/arena allocator's alignment, overflow/failure handling and deterministic destruction of initialized values, including cleanup behavior when a destructor panics.
- Added opt-in thread-local memory report counters for existing arena/bump helpers. This does not intercept all process allocations.
- Added CLI aliases `--memory-report`, `--profile-allocations` and `--heap-stats`. They currently enable the same limited helper counters and print a report after execution. Help and diagnostics documentation state this scope. `--trace-resources` is not implemented.
- Removed unintended strong ownership from interpreter socket registries: TCP stream lookup is now weak and prunes expired entries; unused TCP listener and UDP registries were removed. TLS uses the common lookup helper, which drops the registry lock before locking the stream. Added TCP stream/listener and UDP drop/rebind regression tests.
- TCP and UDP now share a checked monotonic socket ID allocator; allocation refuses to wrap. Socket identifier exhaustion tests pass.
- Hardened the TLS FFI boundary to require a `TcpStream` type tag before resolving its ID, with regressions for foreign and missing type tags.
- Audited the AOT/native I/O tables. Process handles currently alias OS PIDs; kill does not reap/remove the record, timeout leaves running children registered, and PID reuse can confuse stale IDs. File close removes the table owner while in-flight operations retain `Arc` leases. These are documented findings, not fixes.
- Separated high-level process handles from OS PIDs with a checked monotonic `u64` allocator and a dedicated process table. High-level wait, timeout, kill and stdio operations now use the opaque handle; low-level `sys_spawn`/`sys_wait` remain PID-based. Handle exhaustion fails closed and makes a best-effort kill/reap. A failed wait restores the table entry for retry. Added process ABI spawn/wait, stale-handle and overflow tests.
- Process spawn now tears down and reaps the child if it cannot allocate the result object or store its required fields, avoiding a partially registered orphan.
- Removed tests that invoked the retired Cranelift NJIT, retained interpreter/Adesh native-JIT parity coverage, and updated the differential harness to run only active engines. Renamed the parity tests and harness to remove the obsolete three-engine designation. Updated Phase 28 audit/test-matrix notes accordingly.
- Kept compiler drop/ownership integration edits and their localized compile fixes; cross-engine completeness is not established.

## Verification at pause

- `cargo fmt --all -- --check` passed.
- `cargo check --bin adesh` passed.
- `cargo test --test phase28_memory_report` passed 4/4, including the CLI flag parser regression.
- `cargo test --test phase28_bump_allocator` passed 4/4.
- `cargo test --lib lifecycle_tests` passed 3/3 focused TCP/UDP lifecycle tests.
- `cargo test --lib resource_type_tests` passed 2/2 TLS resource-type tests.
- `cargo test --lib immutable_borrow_count_saturates_without_corrupting_state` passed 1/1.
- `cargo test --lib` passed: 902 passed, 1 ignored.
- `cargo clippy --lib -- -D warnings` and `cargo clippy -p adesh-runtime --lib -- -D warnings` passed.
- `cargo test -p adesh-runtime -- --test-threads=1` passed all package unit, integration and doc-test targets after process-handle and transactional result-cleanup changes (149 unit tests plus integration suites).
- Process handle lifecycle tests passed 4/4, including real high-level spawn/wait and registered-child cleanup checks.
- `cargo test --test ownership` passed 6/6; `cargo test --test arc_tests` passed 18/18; `cargo test --test defer_tests` passed 11/11; `cargo test --test native_phase19_memory_lifetime_test` passed 5/5; and `cargo test --test production_memory_safety_tests` passed 3/3.
- `cargo test --test production_backend_memory_safety_tests` passed 6/6; `cargo test --test test_all_backends_input` passed 10/10.
- In `cargo test --test phase22_differential_parity_test`, four tests passed before the capability-diagnostic case hung. Running that case alone reproduced the hang. A bounded direct CLI reproduction of its WASM build timed out after 30 seconds, printing only an unused-import warning. The parity case remains unresolved and unverified; the test process was stopped after the bounded repro.
- A default parallel runtime-package run once exited with Windows `STATUS_INVALID_HANDLE` during the web-protocol target; that target passed serially. A subsequent stress test flaked once while another Cargo suite was running concurrently (1,999/2,000 tasks), then passed isolated and in the full serial package run. The cause is not established; avoid concurrent test-suite invocations when evaluating runtime stress results.
- A sample `adesh run ... --memory-report` completed and printed both the interpreter estimate and the instrumented-helper report. The report showed zero helper allocations for that sample, consistent with the current instrumentation coverage.
- Earlier targeted checks are summarized in the conversation checkpoint; rerun relevant checks after resuming if code changes.
- The full `cargo test --lib` suite has not been run in this continuation. A filtered lib test target compiled successfully with 901 other unit tests filtered out. Keep deprecated JIT removals intact and update only tests that still assert obsolete modules.

## Next implementation steps

1. Re-read current `git status` and inspect staged/unstaged diffs before edits.
2. Continue the audit-led roadmap with remaining resource findings, especially deterministic process cleanup when a high-level wrapper is abandoned, file/process shutdown cleanup and descriptor overflow; TCP/UDP interpreter wrappers and high-level PID-independent process handles have focused coverage.
3. Add `--trace-resources` only when it reports real lifecycle events; do not make it a misleading alias for allocation counters.
4. Expand profiling with explicit allocator/resource hooks and honest aggregation semantics. Do not claim global heap coverage until implemented and verified.
5. Continue handle validation/reclamation tests, drop elaboration and cross-engine/AOT conformance within the currently supported backend set.
6. Complete the remaining Phase 28 documents, tests, CI coverage, benchmarks and certification only after each criterion has evidence.

## Known limitations

- Runtime reporting is currently opt-in, thread-local, and limited to existing arena/bump helper calls and their reset hooks. It is not process-wide heap instrumentation and does not include arbitrary Rust/global allocator calls or other threads.
- The `--heap-stats` and `--profile-allocations` switches are aliases over this limited report, not complete implementations of their eventual names.
- `--trace-resources`, resource-type counts, stale-handle metrics, heap fragmentation measurements and performance benchmarks remain unimplemented.
- OS resource cleanup is still explicit for high-level processes: callers must wait/reap, and dropping a language wrapper does not release its process-table entry. Other native/FFI resource APIs still need audit.
- Runtime stress runs showed intermittent failures only under parallel/concurrent test execution; isolated reruns and the full serial package run passed. The cause is not established.
- Deterministic drop behavior across interpreter, native JIT and AOT has not been fully certified; the deprecated JIT deletions remain intentional.
- Windows, Linux, macOS, WASM, 32-bit, AArch64 and RISC-V verification remains incomplete.
