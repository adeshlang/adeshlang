# Implementation Status Checklist

Legend: [x] done  [~] partial  [ ] not done

## Allocator
- [x] Paths documented
- [x] Reproducible Criterion bench + JSON
- [x] Multiple sizes / lifetimes in benches/tests
- [x] Bump/arena/system/pool comparisons available
- [x] Machine-readable JSON (`benches/allocator_results/latest.json`)

## Memory correctness
- [x] Stress tests (`tests/memory/stress.rs`)
- [x] Alloc/release accounting (MemoryReport)
- [x] Partial moves / closures covered in Phase 28 suites
- [x] Exception cleanup (cli_exception + differentials)
- [x] Resource cleanup (phase28 + memory/resources)
- [x] Failure injection (memory/failure)
- [~] Unexplained growth: no growth in tested workloads; not a formal infinite soak

## Heap profiling
- [x] Counters / live / peak
- [x] Categories (heap/arena/bump/smart ptrs)
- [~] Allocation-site profiling
- [x] JSON report (`--memory-profile=json`)
- [~] Overhead measured (qualitative; not dedicated microbench)

## Fragmentation
- [x] Bump bp + pool snapshot
- [x] Internal vs external distinguished in docs
- [x] Mixed-size bump alignment tests
- [x] Limitations documented

## Arena
- [x] Lifecycle docs + tests
- [x] Reset / alignment / destructor behavior
- [~] Language-level region syntax lifetime checker

## Ownership diagnostics
- [x] MEM-E001–007 registered
- [~] Full emission + related locations on every path
- [x] Positive registry tests

## Cycles
- [x] Shared/Weak audit + detect/break tests
- [~] Concurrent cycle break formal proof
- [x] No false automatic GC claim

## Compaction
- [x] Feasibility report; no unsafe mover

## Backend parity
- [x] Interpreter + Adesh JIT differentials
- [~] AOT when runtime archive / symbols available
- [x] Unsupported AOT stdlib dispatch documented
