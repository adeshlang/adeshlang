# Heap Profiler

## Levels

1. **Disabled** (default) — TLS flag check only on instrumented paths
2. **Lightweight** — `--memory-report` / `--memory-profile` enables MemoryReport + heap profiling flag
3. **JSON** — `--memory-profile=json`
4. **Detailed allocation-site** — **not** fully implemented (no per-file/line attribution yet)

## CLI

```
adesh run --memory-report program.adesh
adesh run --memory-profile program.adesh
adesh run --memory-profile=json program.adesh
adesh run --trace-resources program.adesh
```

## Categories

Instrumented: heap / arena / bump / active shared|unique|weak.
Bump reserved vs live separated (`bump_reserved_bytes`, `bump_live_bytes`).

## Mimalloc note

Default feature `mimalloc` installs mimalloc as GlobalAlloc, so `ProfilingAllocator`
in `main.rs` is inactive (`cfg(not(feature = "mimalloc"))`). Process-heap counters
then stay at zero unless rebuilt without mimalloc. Thread-local instrumented helpers
still work.

## Overhead

Disabled: flag checks only. Enabled: atomic increments on GlobalAlloc (when installed)
and TLS updates on arena/bump helpers. No recursive profiling of profiler metadata.
