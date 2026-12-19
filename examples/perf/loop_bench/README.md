# Loop Throughput Benchmark Suite

Cross-engine debug benchmark suite measuring median throughput (`M iter/s`), execution latency, and JIT compile latency across:
- **Debug only** (`target\debug\adesh.exe`)
- **Interpreter**, **Cranelift NJIT (`--njit`)**, and **Adesh Native JIT (`--adesh-njit`)**
- The raw-loop workload and `native_optimization_benchmark.adesh`

## Run

```powershell
# Debug-only suite (5 runs by default)
.\examples\perf\loop_bench\run_benchmarks.ps1

# Faster debug pass
.\examples\perf\loop_bench\run_benchmarks.ps1 -Runs 2
```

Release and optimized reference measurements are intentionally not part of
the local workflow. `AGENTS.md` marks release/performance certification as
pending.
