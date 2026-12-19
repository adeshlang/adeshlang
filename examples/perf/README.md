# Performance Examples

Examples demonstrating performance optimization techniques in AdeshLang.

## Files

| File | Description |
|------|-------------|
| `fast_map_reduce.adesh` | JIT fast-path optimizations for map/filter/reduce operations. Includes benchmarking and performance tips. |
| `native_optimization_benchmark.adesh` | Deterministic native workload covering reductions, CSE/GVN, strength reduction, raw loops, nested loops, and separated memory updates. |
| `raw_loops.adesh` | Non-foldable scalar loop throughput workload for the debug benchmark harness. |

## Key Concepts

### JIT Fast Paths
The JIT compiler provides optimized code paths for:
- Integer and float arithmetic
- String operations (SSO-aware)
- Array indexing
- Object property access

### Hidden Classes
Objects with consistent property layouts share hidden classes, enabling:
- Fast inline caching for property access
- Efficient polymorphic dispatch

### Tips for Best Performance

1. **Use consistent types**: Avoid mixing types in the same variable or array
2. **Keep object shapes stable**: Initialize all properties in constructors
3. **Prefer simple predicates**: Use inline expressions over function calls
4. **Avoid allocations in hot paths**: Reuse objects where possible

## Running Examples

```bash
# Deterministic optimization parity example
adesh run examples/perf/native_optimization_benchmark.adesh --backend=interpreter --quiet
adesh run examples/perf/native_optimization_benchmark.adesh --njit --quiet
adesh run examples/perf/native_optimization_benchmark.adesh --adesh-njit --quiet

# Add --profile to any debug run for timing output
adesh run examples/perf/native_optimization_benchmark.adesh --adesh-njit --profile

# Raw-loop throughput (debug binary only)
.\examples\perf\loop_bench\run_benchmarks.ps1 -Runs 5 -SkipRef

# Existing fast map/reduce example
adesh run examples/perf/fast_map_reduce.adesh

# The local benchmark commands intentionally use the debug binary. Release
# and optimized certification runs remain pending under AGENTS.md.
```

## Related Documentation

- [JIT Optimizations](../jit/README.md)
- [Examples Index](../../docs/examples.md)
