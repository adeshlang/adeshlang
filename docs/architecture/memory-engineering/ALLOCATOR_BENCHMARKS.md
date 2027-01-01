# Allocator Benchmarks

> Design record from the time this was built. For what works today, see [status](../../status.md).

## How to run

```bash
cargo bench --bench allocator_bench
```

Writes `benches/allocator_results/latest.json` with throughput samples.

Criterion HTML reports appear under `target/criterion/` when Criterion runs.

## Workloads covered

- Bump: 8 B–16 KiB `alloc_raw` + reset
- SystemAllocator: allocate/deallocate loops
- PoolAllocator: fixed chunk 16/64/256
- ArenaAllocator: 1k alloc + reset
- Shared clone/drop; Unique into_inner

## Methodology

- Criterion warm-up + repeated samples for latency groups
- Separate timed throughput samples for JSON (50k iters default)
- Reports ops/sec; pool JSON includes external_frag_bp / reserved / live

## Sample results (debug smoke, linux/x86_64, 5k iters)

Captured by `cargo test --test memory write_allocator_benchmark_json_smoke`:

| Sample | ops/sec (approx) | Notes |
|--------|------------------|-------|
| bump_64B_mixed_reset | ~1.6e7 | includes periodic reset |
| pool_64B_alloc_free | ~5.5e7 | external_frag_bp=0 |
| shared_clone_drop | ~1.7e7 | Arc clone/drop |

Full Criterion: `cargo bench --bench allocator_bench` (release; heavy).

## Limitations

- Wall-clock noise on shared CI runners
- Default `mimalloc` feature means process GlobalAlloc path differs from `ProfilingAllocator`
- Large (>1 MiB) sizes omitted from Criterion groups to keep debug benches practical
- Before/after optimization baselines: re-run and compare `latest.json`

## Reproducibility

Record OS/arch from JSON `env`, rustc version, and whether `mimalloc` feature is enabled.
