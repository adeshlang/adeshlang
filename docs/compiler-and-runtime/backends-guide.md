# Engines

One Adesh program can run in four ways. All of them share the parser, the type
checker and the ownership checker, so a program with errors is refused everywhere.

| Engine | Command | Starts | Runs |
|---|---|---|---|
| Interpreter | `adesh run app.adesh` | At once | Slowest, with every feature |
| Cranelift JIT | `adesh run --njit app.adesh` | After compiling in memory | As machine code |
| Adesh JIT | `adesh run --adesh-njit app.adesh` | After compiling in memory | As machine code, from Adesh's own code generator |
| Native executable | `adesh build app.adesh -o app` | At once | As machine code, optimized with `-O2` or `-O3` |
| WebAssembly | `adesh build --target=wasm32-unknown-wasi app.adesh -o app.wasm` | In a host | A subset of the language |

## Which one?

- While you write: the interpreter. It starts quickly, has every library and the
  [debugger](../toolchain/cli-guide.md#debug-a-program).
- For a long calculation that you run once: a JIT.
- For a program that others run: an executable.

## Executables

```bash
adesh build app.adesh -o app           # optimized with -O3
adesh build app.adesh -O0 --fast       # quick to build
adesh build app.adesh -Os -s -o app    # small
adesh build run app.adesh -- input.txt # build and run
```

No compiler or linker of the system is used. The compiler writes machine code into
[ADOB](../architecture/OBJECT_FORMAT.md) objects and links them with the runtime by
[`adeshlink`](LINKER.md), which leaves out what the program does not use. This is
all it takes:

```adesh
print("Hello, World!");
```

Built with `-Oz`, that is 244 bytes on Linux x86-64, and it runs without any shared
library. A test [keeps it that small](../../tests/compact_output.rs).

If a program uses something that executables do not support yet, `adesh build`
stops and names it. `--emit-boxing-report` lists where a program uses values without
a static type, which are slower.

## Other systems

`adesh target list` shows every target and how well it is tested. To build for
another one:

```bash
adesh build --target=aarch64-unknown-linux-gnu app.adesh -o app
```

This needs the Adesh runtime for that target, which an installed toolchain may bring.

## WebAssembly

```bash
adesh build --target=wasm32-unknown-wasi app.adesh -o app.wasm
adesh run --wasm app.adesh
```

Functions, numbers, strings, arrays and basic classes work. `match`, exceptions and
`spawn` do not yet. [Standalone WebAssembly](WASM_STANDALONE.md) describes an
option for small modules of typed functions.

## Looking inside

```bash
adesh inspect-ir --stage vir app.adesh
```

The stages are `ast`, `hir`, `cfg`, `mir`, `vir`, `lir` and `mlir`. The Compiler Lab
in [Adesh Studio](../../adesh-studio/README.md) shows them beside the code. The
[architecture](../architecture/ARCHITECTURE.md) explains what each is for.

## Where engines differ

See [status](../status.md#language). To check a program on several engines at once,
use `adesh test --runtimes=interpreter,njit,aot FILE`, or the Engines panel of
Adesh Studio.
