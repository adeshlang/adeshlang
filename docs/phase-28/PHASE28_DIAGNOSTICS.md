# Phase 28 Runtime Diagnostics

## Current reporting API

`src/utils/memory.rs::MemoryReport` provides counts and byte totals for explicit heap, arena and bump events, current and peak recorded bytes, source breakdown, deallocation/reset counts, and allocation failure counts. Counters use saturating arithmetic so diagnostic overflow cannot wrap and present a smaller memory total.

Instrumentation is disabled by default. `set_memory_reporting_enabled(true)` enables per-thread collection by the existing `arena_alloc` and `bump_alloc` helpers. Reset helpers record their prior live payload bytes as release events. `get_memory_report()` snapshots the current thread's report, and `reset_memory_report()` clears it. Direct allocator APIs, Rust/global allocations and other runtime threads are not automatically intercepted.

`adesh run file.adesh --memory-report`, `--profile-allocations`, and `--heap-stats` currently enable the same opt-in counters and print them after execution. The names are accepted for forward compatibility, but the report must be read as instrumented-helper statistics rather than process-wide heap profiling. The legacy `--memory`/`--mem` option prints the interpreter variable estimate and the runtime helper counters. `--trace-resources` is not implemented yet.

## Validation

`tests/phase28_memory_report.rs` verifies allocation and deallocation accounting by arena/bump source, opt-in behavior, failure counts, counter saturation and CLI flag parsing. Targeted runtime report tests passed before the CLI parser regression was added; rerun the file to validate the combined suite.

## Not yet implemented

- `--trace-resources` and detailed resource lifecycle traces.
- Global/heap allocation interception or per-allocation source file, line and function metadata.
- Per-resource-type counts and integration with JIT/AOT handle occupancy/stale-release events.
- Allocation-size histograms, failed-allocation rates from every allocator, heap capacity and largest free block.
- Internal/external fragmentation estimates with documented accuracy limits.
- Cross-thread aggregation. Current counters are per-thread and do not scan or stop other threads.
- Benchmark output and overhead comparison with instrumentation enabled/disabled.

These diagnostics are explicit counters, not a tracing collector. They never scan object graphs, determine liveness, or free memory based on reachability.
