Next steps:
1. Diagnose the stalled backend-parity cases.
2. Run the adapted interpreter/AOT conformance tests.
3. Resolve remaining formatting and diff-check findings.
4. Continue the Phase 28 lifecycle, cleanup, profiling, and cross-engine work.

So far, the work has added safer handle and resource lifecycles, limited opt-in allocation reporting, focused tests, and Phase 28 audit, resource-management, and test-matrix docs. The deprecated JIT removals are preserved. Latest checks passed: 902 library tests, 149 runtime unit tests plus its integration and doc tests, and formatting and Clippy checks.

Still pending:
- Finish the architecture and drop-semantics docs, based on the existing implementation.
- Resolve or diagnose the hanging Phase 22 parity test; cross-engine parity is not verified.
- Implement and test complete move-aware destruction across normal exits, early returns, errors, partial initialization, and nested scopes.
- Complete shared/weak ownership, OS-resource cleanup, and handle lifecycle coverage across the active engines.
- Expand allocation profiling and fragmentation measurements beyond the current limited arena/bump reporting.
- Add stress, concurrency, sanitizer, and reproducible benchmark coverage.
- Finish the remaining Phase 28 docs and certification report.

The Phase is not complete or certified. I’m preserving the additional ownership, drop-lowering, and runtime edits already present in the checkout while continuing the audit.