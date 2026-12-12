# Phase 28 Continuation Checkpoint

Updated: 2026-12-13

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
- Corrected stale documentation that described AdeshLang as using garbage collection. The language remains GC-less and ownership-driven.
- Hardened native JIT and AOT generational handles against generation wrap/revival and cross-domain handle confusion, with focused tests.
- Fixed `OwnershipTracker` borrow-state accounting and added regressions.
- Hardened the runtime system allocator API, including zero-size behavior, unsafe contracts for raw pointer operations and an owned RAII allocation wrapper.
- Improved the bump/arena allocator's alignment, overflow/failure handling and deterministic destruction of initialized values, including cleanup behavior when a destructor panics.
- Added opt-in thread-local memory report counters for existing arena/bump helpers. This does not intercept all process allocations.
- Added CLI aliases `--memory-report`, `--profile-allocations` and `--heap-stats`. They currently enable the same limited helper counters and print a report after execution. Help and diagnostics documentation state this scope. `--trace-resources` is not implemented.
- Kept compiler drop/ownership integration edits and their localized compile fixes; cross-engine completeness is not established.

## Verification at pause

- `cargo fmt --all -- --check` passed.
- `cargo check --bin adesh` passed.
- `cargo test --test phase28_memory_report` passed 4/4, including the CLI flag parser regression.
- `cargo test --test phase28_bump_allocator` passed 4/4.
- A sample `adesh run ... --memory-report` completed and printed both the interpreter estimate and the instrumented-helper report. The report showed zero helper allocations for that sample, consistent with the current instrumentation coverage.
- Earlier targeted checks are summarized in the conversation checkpoint; rerun relevant checks after resuming if code changes.
- The broad `cargo test --lib` suite has test-only references to the intentionally removed JIT modules and is not currently a clean validation path. Do not restore deprecated modules just to satisfy stale tests; inspect and update affected tests to the supported engine set when that work is resumed.

## Next implementation steps

1. Re-read current `git status` and inspect staged/unstaged diffs before edits.
2. Continue the audit-led roadmap with resource lifecycle findings, especially runtime socket/file/process registries and deterministic cleanup ownership.
3. Add `--trace-resources` only when it reports real lifecycle events; do not make it a misleading alias for allocation counters.
4. Expand profiling with explicit allocator/resource hooks and honest aggregation semantics. Do not claim global heap coverage until implemented and verified.
5. Continue handle validation/reclamation tests, drop elaboration and cross-engine/AOT conformance within the currently supported backend set.
6. Complete the remaining Phase 28 documents, tests, CI coverage, benchmarks and certification only after each criterion has evidence.

## Known limitations

- Runtime reporting is currently opt-in, thread-local, and limited to existing arena/bump helper calls and their reset hooks. It is not process-wide heap instrumentation and does not include arbitrary Rust/global allocator calls or other threads.
- The `--heap-stats` and `--profile-allocations` switches are aliases over this limited report, not complete implementations of their eventual names.
- `--trace-resources`, resource-type counts, stale-handle metrics, heap fragmentation measurements and performance benchmarks remain unimplemented.
- OS resource RAII and cleanup are inconsistent across runtime APIs and need further audit and tests.
- Deterministic drop behavior across interpreter, native JIT and AOT has not been fully certified; the deprecated JIT deletions remain intentional.
- Windows, Linux, macOS, WASM, 32-bit, AArch64 and RISC-V verification remains incomplete.
