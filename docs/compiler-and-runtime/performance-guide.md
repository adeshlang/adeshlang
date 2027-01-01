# Performance

## Numbers

Executables built with `-O2`, compared with the same programs in Rust built with
`rustc -O`:

| Benchmark | What it does | Time compared with Rust |
|---|---|---:|
| bubble_sort | Sorts an array in place | 0.98 |
| matmul | Multiplies matrices | 1.02 |
| nbody | Floating-point simulation | 1.08 |
| calls | Recursive calls | 1.08 |
| string_scan | Goes through text | 1.10 |
| struct_update | Changes fields of structs | 1.11 |
| binary_trees | Allocates and frees many objects | 1.29 |
| array_fill_sum | Fills and adds up an array | 1.52 |

Measured on 2026-12-27 on Linux x86-64 with the release compiler, median of 25 runs.
1.00 is as fast as Rust and lower is faster.

What to keep in mind:

- Adesh checks integer overflow in these programs, and `rustc -O` does not.
- They are small and fully typed. A large program can behave differently, and code
  without types is much slower.
- Other machines give other numbers.

Each program has a limit on its number of instructions, which CI checks with a debug
build of the compiler. To do the same:

```bash
python3 examples/perf/native_core/run.py --adesh target/debug/adesh --gate
```

The [native quality guide](NATIVE_QUALITY_GUIDE.md) has the method and all limits.

## Writing fast code

**Write types on functions.** This matters most. With types, a number is a register;
without them, it is a value that carries its type around.

```adesh
fn dot(a: [f64], b: [f64]): f64 {
    let sum = 0.0;
    for (let i = 0; i < a.length; i++) { sum += a[i] * b[i]; }
    return sum;
}

print(dot([1.0, 2.0], [3.0, 4.0]));
```

```text output
11.0
```

**Find what has no type.** `adesh build app.adesh --emit-boxing-report` lists it with
the reason.

**Use structs for small data.** A local struct of numbers lives in registers.

**Let loops run to the length.** In `for (let i = 0; i < a.length; i++)` the compiler
can prove that `a[i]` is inside the array and leaves the check out.

**Build with `-O2` or `-O3`.** `--fast` is for short builds, not fast programs.

**Measure executables, not the interpreter.** The interpreter is for starting quickly.

## Measuring

```bash
adesh bench app.adesh
adesh run app.adesh --profile
adesh run app.adesh --memory-report
```

`adesh monitor` opens the [Observatory](../architecture/observatory/USER_GUIDE.md),
which shows a running program.
