# Three-backend performance tests

The suite covers the interpreter (`--interp`), Cranelift (`--njit`), and the in-house native JIT (`--adesh-njit`). Shared programs live in `tests/support/performance_cases.rs`.

| Case | Exercises | Expected output |
| --- | --- | --- |
| linear_sum | Loop condition, arithmetic, reassignment | 499500 |
| nested_loops | Nested scopes and loop counters | 600 |
| function_calls | Repeated calls and local argument lookup | 9900 |
| array_lookup | Indexed access and modulo in a loop | 650 |

## Correctness

```powershell
cargo test --offline --test three_backend_performance -- --nocapture
cargo test --offline --lib reset_clears_large_scopes
```

The integration test launches each backend for every case and checks the exit status and output. The scope test checks recycling of oversized interpreter environments.

## Benchmarks

```powershell
cargo build --release --offline --bin adesh
cargo bench --offline --bench three_backends
```

Criterion reports results under `target/criterion/`. The benchmark expects the `adesh` executable alongside the Cargo benchmark directory. Set `ADESH_BENCH_BIN` to an absolute executable path to override it. Build the executable with the same revision and release profile before each comparison.

The `backend_process` group measures end-to-end execution, including startup, parsing, JIT compilation, and output capture. Small cases may be dominated by startup and compilation.

The `adesh_native_execution` group compiles a typed integer loop once and times calls to its native function pointer for 1, 100, and 1000 iterations. It excludes compilation and process startup. Each result includes function-call overhead and represents the entire loop. Run just this group with `cargo bench --offline --bench three_backends -- adesh_native_execution`. Use a profiler for instruction-level analysis.

For comparisons, keep the machine, power settings, build profile, environment, and workload fixed. Run the same command on both revisions and retain Criterion results. To compare native optimization levels, set `ADESH_JIT_OPT_LEVEL` to `O1`, `O2`, or `O3` for separate runs. Record the setting with the results. JIT disk caching can affect file-based runs; these cases use `-e` source.
