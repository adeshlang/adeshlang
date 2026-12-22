# Scalar Baseline for A/B SIMD Comparisons

Retained 15-run median scalar baselines (Adesh Native JIT 4-way multi-accumulator ILP, **0 loops SIMD-transformed**). Compare future SIMD transformations against these exact inputs, flags, and cache settings.

## `raw_80m.adesh` — 80,250,000 non-foldable iterations

| Build | Engine | Flags | Cache | Median Time | Median M iter/s |
| :--- | :--- | :--- | :--- | ---: | ---: |
| Debug | Adesh NJIT | `--adesh-njit --profile` | `ADESH_JIT_CACHE=0` | `19.176 ms` | **4,184.92** |
| Debug | Cranelift NJIT | `--njit --profile` | `ADESH_JIT_CACHE=0` | `21.700 ms` | **3,698.24** |
| Release* | Adesh NJIT | `--adesh-njit --profile` | default | `18.059 ms` | **4,443.77** |
| Release* | Cranelift NJIT | `--njit --profile` | default | `21.448 ms` | **3,741.66** |

## `examples/perf/raw_loops.adesh` — 8,250,000 non-foldable iterations

| Build | Engine | Flags | Cache | Median Time | Median M iter/s |
| :--- | :--- | :--- | :--- | ---: | ---: |
| Debug | Adesh NJIT | `--adesh-njit --profile` | `ADESH_JIT_CACHE=0` | `2.109 ms` | **3,912.55** |
| Debug | Cranelift NJIT | `--njit --profile` | `ADESH_JIT_CACHE=0` | `2.336 ms` | **3,532.43** |
| Debug | Interpreter | `--backend=interpreter --profile` | — | `514.976 ms` | **16.02** |
| Release* | Adesh NJIT | `--adesh-njit --profile` | default | `1.994 ms` | **4,137.62** |
| Release* | Cranelift NJIT | `--njit --profile` | default | `2.291 ms` | **3,601.05** |
| Release* | Interpreter | `--backend=interpreter --profile` | — | `70.261 ms` | **117.42** |

## Re-run

```powershell
.\examples\perf\loop_bench\run_benchmarks.ps1
```

\* Release numbers were measured on the user's pre-built `target\release\adesh.exe` (no release builds launched by the agent per `AGENTS.md`).
