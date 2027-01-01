# Phase 28 Runtime Diagnostics

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Current reporting API

`src/utils/memory.rs::MemoryReport` provides counts and byte totals for explicit heap, arena and bump events, current and peak recorded bytes, source breakdown, deallocation/reset counts, allocation failure counts, and live smart-pointer tallies (`active_shared`, `active_unique`, `active_weak`). When bump bookkeeping is available, the report also surfaces a coarse bump fragmentation estimate (`bump_fragmentation_bp`, with live/reserved byte helpers). Counters use saturating arithmetic so diagnostic overflow cannot wrap and present a smaller memory total.

Instrumentation is disabled by default. `set_memory_reporting_enabled(true)` enables per-thread collection by the existing `arena_alloc` and `bump_alloc` helpers and by `Shared`/`Unique`/`Weak` construction and drop. Reset helpers record their prior live payload bytes as release events. `get_memory_report()` snapshots the current thread's report, and `reset_memory_report()` clears it. Direct allocator APIs, Rust/global allocations and other runtime threads are not automatically intercepted.

`adesh run file.adesh --memory-report`, `--profile-allocations`, and `--heap-stats` currently enable the same opt-in counters and print them after execution, including the active smart-pointer counts. The names are accepted for forward compatibility, but the report must be read as instrumented-helper statistics rather than process-wide heap profiling. The legacy `--memory`/`--mem` option prints the interpreter variable estimate and the runtime helper counters.

`--trace-resources` enables the opt-in process/FD/socket lifecycle tracer in `adesh-runtime::resource_trace`. It records a bounded ring of spawn/wait/kill/release/open/close/stale/overflow/shutdown/socket events and prints a report after execution. Interpreter TCP/UDP open and close paths emit socket events. It is not a full OS resource audit and does not intercept arbitrary Rust allocations.

## Validation

`tests/phase28_memory_report.rs` verifies allocation and deallocation accounting by arena/bump source, opt-in behavior, failure counts, counter saturation, active smart-pointer tracking, bump fragmentation reporting, and CLI flag parsing.

## Not yet implemented

- Global/heap allocation interception or per-allocation source file, line and function metadata.
- Full per-resource-type coverage beyond process/FD/socket events (tasks/locks/channels).
- Integration of JIT/AOT handle-slab occupancy into the printed resource report.
- Allocation-size histograms, failed-allocation rates from every allocator, heap capacity and largest free block.
- High-accuracy external fragmentation estimates beyond the bump helper heuristic.
- Cross-thread aggregation of memory-report counters. Resource-trace counters are process-global atomics; memory-report counters remain per-thread.
- Formal Criterion benchmark output and overhead comparison with instrumentation enabled/disabled.

These diagnostics are explicit counters, not a tracing collector. They never scan object graphs, determine liveness, or free memory based on reachability.
