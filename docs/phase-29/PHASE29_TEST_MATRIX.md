# Phase 29 test matrix

Observed Windows x86-64 debug evidence. A build or structural emission check is insufficient for runtime certification.

| Suite | Observed result |
|---|---|
| adeshlang library | 933 passed, 1 ignored, 0 failed |
| Phase 29 ownership execution | 3 passed; actual Interpreter/JIT/AOT on positive path, MEM-E001 rejection on all three entry points |
| Phase 29 ownership stress | 2 passed |
| Phase 28 allocation stress | 2 passed |
| Phase 28 bump allocator | 4 passed |
| Phase 28 certification | 5 passed |
| Phase 28 resource lifecycle | 10 passed |
| adesh-runtime library | 165 passed; includes pool, arena and ARC protocol tests |
| Language ARC shared-object tests | 17 passed (included in library total) |
| MIR DropFlags transitions | 1 passed (partial initialization, move-out, idempotent destroy) |
| Scheduler cancellation | 1 passed (cooperative token and explicit join) |

## Timing sample

Windows debug, 100,000 operations in a single correctness-oriented run. System allocation includes zero initialization; pool allocation reuses a slot. Bump destruction measures reset of 100,000 payloads and verifies exactly 100,000 destructor calls. These measurements include debug checking and loop overhead and do not establish optimized comparative throughput.

| Workload | Elapsed |
|---|---:|
| System owned allocation and release | 3.9353 ms |
| Pool allocation and release | 1.1955 ms |
| Bump allocation | 6.6135 ms |
| Bump destructor/reset | 2.0639 ms |

Pool exhaustion also exercised 16 rounds of 4,096 slots with duplicate free attempts.

## Host CI integration

The existing Linux x86-64, macOS x86-64 and Windows host gates now invoke the debug ownership execution and stress fixtures after building the host runtime archive. These steps are local configuration changes and have not been executed on remote runners.

## Pending evidence

- Full conditional initialization, nested aggregate/enum and constructor failure parity.
- Repeated task creation and cancellation, exhaustive failure injection, fuzzing and Miri/sanitizer execution (Miri component unavailable on installed nightly).
- Native executable tests on Linux and macOS.
- Release certification and release performance validation, deferred under the debug-only development policy.
