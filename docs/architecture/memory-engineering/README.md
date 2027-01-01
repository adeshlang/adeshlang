# AdeshLang Memory Engineering (P0–P2)

> Design record from the time this was built. For what works today, see [status](../../status.md).

This directory documents the **measured** memory-management foundation for
Interpreter, Adesh Native JIT, and Native AOT. Cranelift is optional and not
required for primary memory semantics.

## Documents

| Doc | Status |
|-----|--------|
| [MEMORY_ARCHITECTURE.md](MEMORY_ARCHITECTURE.md) | Implemented (audit) |
| [ALLOCATOR_BENCHMARKS.md](ALLOCATOR_BENCHMARKS.md) | Implemented |
| [MEMORY_STRESS_TESTING.md](MEMORY_STRESS_TESTING.md) | Implemented |
| [HEAP_PROFILER.md](HEAP_PROFILER.md) | Implemented (incl. `--memory-profile=detailed`) |
| [FRAGMENTATION_ANALYSIS.md](FRAGMENTATION_ANALYSIS.md) | Implemented (bump + pool) |
| [ARENA_LIFECYCLE.md](ARENA_LIFECYCLE.md) | Implemented |
| [OWNERSHIP_DIAGNOSTICS.md](OWNERSHIP_DIAGNOSTICS.md) | Implemented (MEM-E registry + emission) |
| [REFERENCE_CYCLE_MANAGEMENT.md](REFERENCE_CYCLE_MANAGEMENT.md) | Implemented |
| [MEMORY_COMPACTION_RESEARCH.md](MEMORY_COMPACTION_RESEARCH.md) | Research only |
| [MEMORY_SAFETY_REPORT.md](../../../doc_status/memory-engineering/MEMORY_SAFETY_REPORT.md) | Implemented |
| [IMPLEMENTATION_STATUS.md](../../../doc_status/memory-engineering/IMPLEMENTATION_STATUS.md) | Living checklist |

## Quick commands

```bash
cargo test --test memory
cargo test --test memory_engineering_differential
cargo test --test phase28_memory_report
cargo bench --bench allocator_bench
# JSON: benches/allocator_results/latest.json

./target/debug/adesh run --memory-report program.adesh
./target/debug/adesh run --memory-profile=json program.adesh
./target/debug/adesh run --memory-profile=detailed program.adesh
./target/debug/adesh --explain MEM-E001
```

## Non-negotiables

- Ownership model preserved; no mandatory tracing GC.
- Live vs reserved bytes distinguished in reports.
- Default mimalloc builds do **not** install `ProfilingAllocator`; process-heap
  counters require a non-mimalloc binary or instrumented helpers.
