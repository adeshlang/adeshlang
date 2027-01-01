# Command line

`adesh --help` lists all commands, `adesh COMMAND --help` explains one, and
`adesh help language` gives a short overview of the language.

| Command | What it does |
|---|---|
| [`run`](#run-a-program) | Runs a program |
| [`build`](#build-an-executable) | Makes an executable or a library |
| [`check`](#check-and-format) | Looks for errors without running |
| [`test`](#test) | Runs tests |
| [`format`](#check-and-format) | Formats code |
| `lint` | Gives hints on style and safety |
| `bench` | Measures a program |
| `repl` | Runs what you type, line by line |
| `docs` | Makes documentation from comments |
| `init`, `new` | Start a project |
| [`inspect-ir`](#look-into-the-compiler) | Shows a stage of the compiler |
| `adob`, `inspect`, `size`, `symbols` | Look into object files and executables |
| `target` | Lists systems to build for |
| `doctor`, `env`, `repair` | Check, show and repair the installation |
| `update`, `rollback` | Change the installed version |
| `monitor` | Watches running programs |
| `editor` | Opens the [terminal editor](EDITOR.md) |
| `ai` | [Adesh Intelligence](ADI.md), optional |

## Run a program

```bash
adesh run app.adesh
adesh run app.adesh -- first second   # arguments for the program
adesh run -e "print(6 * 7)"
```

| Option | Meaning |
|---|---|
| `--interpreter` | The interpreter (default) |
| `--njit` | Compile with Cranelift and run |
| `--adesh-njit` | Compile with the code generator of Adesh and run |
| `--wasm` | Compile to WebAssembly and run |
| `-O0` to `-O3` | How much a JIT optimizes |
| `--timeout 15s` | Stop after this time |
| `--profile`, `--memory-report` | Print time or memory use |
| `--fast-recursion` | Remember results of pure recursive functions |
| `-q`, `--no-color`, `--no-warnings` | Print less |

## Build an executable

```bash
adesh build app.adesh -o app
adesh build run app.adesh
```

| Option | Meaning |
|---|---|
| `-O0` to `-O3`, `-Os`, `-Oz` | Speed or size; `-O3` is the default |
| `--fast` | Build quickly, without optimizing |
| `-s` | Leave out symbols |
| `--target=TRIPLE` | Build for another system |
| `--shared`, `--lib` | Make a library |
| `-c --emit-header FILE` | Make an object and a C header |
| `-L DIR`, `-l LIB` | Link with a C library |
| `--deterministic` | The same input gives the same bytes |
| `--emit-boxing-report` | List values without a static type |
| `--codegen=cranelift` | Use Cranelift instead of Adesh's code generator |
| `--force` | Ignore the cache |

See [engines](../compiler-and-runtime/backends-guide.md).

## Check and format

```bash
adesh check app.adesh
adesh format app.adesh
adesh --explain E0308
```

`check` prints errors with the place, the reason and often a fix. `--explain` tells
more about a [code](../language/error-codes.md).

## Test

```bash
adesh test app.adesh
adesh test app.adesh name_of_test
adesh test --runtimes=interpreter,njit,aot app.adesh
```

See [testing](testing-guide.md).

## Debug a program

[Adesh Studio](../../adesh-studio/README.md) has a debugger built in: set a
breakpoint and press `Alt+F5`. Other editors use `adesh debug-adapter`, which speaks
the Debug Adapter Protocol over standard input and output. The pages of the
[VS Code](../../als-vscode/README.md), [Neovim](../../als-neovim/README.md),
[Emacs](../../als-emacs/README.md) and [Helix](../../als-helix/README.md) extensions
say how.

It has breakpoints with conditions, hit counts and messages, steps, pause, stops at
errors, variables and expressions. It runs programs in the interpreter. Only the main
thread stops, and the program has no standard input.

## Look into the compiler

```bash
adesh inspect-ir --stage mir app.adesh
adesh inspect-ir --stage cfg --format json app.adesh
```

Prints the `ast`, `hir`, `cfg`, `mir`, `vir`, `lir` or `mlir` of a program without
running it.

## Environment variables

| Variable | Meaning |
|---|---|
| `ADESH_HOME` | Where the toolchain is installed |
| `ADESH_RUNTIME_DIR` | Where runtimes for other targets are |
| `ADESH_RUN_TIMEOUT_MS` | Time limit for `run` |
| `ADESH_FAST_COMPILE=1` | Always build with `--fast` |
| `ADESH_BACKTRACE=1` | Show a backtrace for errors inside the compiler |
| `NO_COLOR` | Print without colors |
