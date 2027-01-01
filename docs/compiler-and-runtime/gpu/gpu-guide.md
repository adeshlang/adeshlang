# GPU

GPU support is an experiment. The compiler can write a program as MLIR with GPU
kernels, in debug builds of the toolchain. It does not run programs on a GPU, and
nothing else in Adesh depends on it.

```bash
adesh gpu-check
adesh run --dump-mlir --mlir-gpu kernel.adesh
```

`adesh gpu-check` shows the devices and tools it finds.

For parallel work on the CPU, use [`Parallel`](../../language/async-concurrency-guide.md#parallel-arrays)
and `Simd`, which work today. Plans and measurements are in
[`doc_status`](../../../doc_status/README.md).
