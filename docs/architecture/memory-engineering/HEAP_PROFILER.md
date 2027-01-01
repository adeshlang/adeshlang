# Heap Profiler

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Levels

1. **Disabled** (default) — TLS flag check only on instrumented paths
2. **Lightweight** — `--memory-report` / `--memory-profile` enables MemoryReport + heap profiling flag
3. **JSON** — `--memory-profile=json`
4. **Detailed allocation-site** — `--memory-profile=detailed` or `allocations` / `sites`

Detailed mode attributes instrumented arena/bump/heap helper allocations to an
optional TLS `AllocationSite` (file, line, column, function, category). Callers
can set sites via `set_current_allocation_site` / `with_allocation_site`. Sites
are capped (top 64 by bytes) to bound overhead. Disabled by default.

## CLI

```
adesh run --memory-report program.adesh
adesh run --memory-profile program.adesh
adesh run --memory-profile=summary program.adesh
adesh run --memory-profile=json program.adesh
adesh run --memory-profile=detailed program.adesh
adesh run --memory-profile=allocations program.adesh
adesh run --trace-resources program.adesh
```

## Categories

Instrumented: heap / arena / bump / active shared|unique|weak.
Bump reserved vs live separated (`bump_reserved_bytes`, `bump_live_bytes`).
JSON includes `allocation_sites` when detailed profiling recorded any sites.

## Mimalloc note

Default feature `mimalloc` installs mimalloc as GlobalAlloc, so `ProfilingAllocator`
in `main.rs` is inactive (`cfg(not(feature = "mimalloc"))`). Process-heap counters
then stay at zero unless rebuilt without mimalloc. Thread-local instrumented helpers
still work.

## Overhead

Disabled: flag checks only. Enabled: atomic increments on GlobalAlloc (when installed)
and TLS updates on arena/bump helpers. Detailed: additional site map updates (bounded).
No recursive profiling of profiler metadata.
