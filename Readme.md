<div align="center">

# Adesh

**The ease of a scripting language. The speed of native code. The safety of ownership.**

[![Version](https://img.shields.io/badge/version-v0.4.0-orange)](https://github.com/adeshlang/adeshlang/releases)
[![CI](https://github.com/adeshlang/adeshlang/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/adeshlang/adeshlang/actions/workflows/ci.yml)
[![No garbage collector](https://img.shields.io/badge/garbage_collector-none-brightgreen)](docs/language/memory-safety-guide.md)
[![No LLVM](https://img.shields.io/badge/LLVM%20%2F%20GCC-not_needed-blue)](docs/architecture/ARCHITECTURE.md)
[![License](https://img.shields.io/badge/license-AdeshLang_v2.0-lightgrey)](LICENSE)

[Get started](docs/getting-started.md) · [Tour](docs/tour.md) · [Why Adesh](docs/why-adesh.md) · [Documentation](docs/README.md) · [FAQ](docs/faq.md) · [Status](docs/status.md)

</div>

Adesh is a statically typed, general-purpose programming language. It reads like
TypeScript, checks ownership and borrowing at compile time like Rust, and runs
the same program four ways: interpreted, JIT-compiled, as a small native
executable, or as WebAssembly.

```adesh
enum Shape {
    Circle(radius),
    Square(side)
}

fn area(shape: Shape): f64 {
    return match shape {
        Circle(r) => 3.14159 * r * r,
        Square(s) => s * s
    };
}

for (shape in [Shape.Circle(2.0), Shape.Square(3.0)]) {
    print(`${shape.tag}: ${area(shape):.2f}`);
}
```

```text output
Circle: 12.57
Square: 9.00
```

```bash
adesh run shapes.adesh              # start at once, in the interpreter
adesh run --njit shapes.adesh       # the same program, compiled to machine code as it starts
adesh build shapes.adesh -o shapes  # a native executable, with nothing else to install
```

## Why Adesh

| | |
|---|---|
| **Near the speed of optimized Rust** | Typed programs take 0.98 to 1.52 times as long as `rustc -O` in our eight benchmarks, and Adesh checks every addition for overflow while `rustc -O` does not. [Numbers](#fast) |
| **Memory safety without a garbage collector** | Use after move, conflicting borrows and dangling references are compile errors. There are no collector pauses, and no lifetimes to write. |
| **A complete toolchain of its own** | Code generator, object format, linker and runtime are part of Adesh. It builds executables without LLVM, GCC, Clang or MSVC. |
| **Tiny executables** | `Hello, World!` is **244 bytes** on Linux x86-64 and 3 KB on Windows. |
| **Errors instead of wrong numbers** | Integer overflow, a bad index and division by zero are errors that you can catch, also in optimized executables. |
| **Everything in one download** | Language server, debugger, test runner, formatter, package manager, desktop IDE and terminal editor. |

## Fast

Time to run, on Linux x86-64 with the release compiler at `-O2`, median of 25 runs:

| Benchmark | Adesh | `rustc -O` | Ratio |
|---|---:|---:|---:|
| bubble_sort | 3.76 ms | 3.85 ms | **0.98** |
| matmul | 2.35 ms | 2.30 ms | **1.02** |
| nbody | 2.33 ms | 2.16 ms | **1.08** |
| calls | 10.27 ms | 9.51 ms | **1.08** |
| string_scan | 1.81 ms | 1.65 ms | **1.10** |
| struct_update | 4.09 ms | 3.68 ms | **1.11** |
| binary_trees | 5.94 ms | 4.59 ms | **1.29** |
| array_fill_sum | 7.75 ms | 5.09 ms | **1.52** |

These are small, typed programs, measured on 2026-12-27. The sources are in
[`examples/perf/native_core`](examples/perf/native_core), and the
[performance guide](docs/compiler-and-runtime/performance-guide.md) says how to
run them yourself and what they do not show. CI checks their instruction counts,
so a change that makes them slower is noticed.

## Safe

Assigning a value moves it. The compiler knows who owns what, and says so:

```adesh fails=MEM-E001
let names = ["Ada", "Grace"];
let team = names;
print(names);
```

```text
error[MEM-E001]: use of moved value `names`
  --> main.adesh:3:7
   |
 3 | print(names);
   |       ^~~~~ use of moved value `names`
   |
note: value `names` moved here
  --> main.adesh:2:12
   |
 2 | let team = names;
   |            ^ value `names` moved here
```

Borrow with `&`. There is no `&mut` and there are no lifetime annotations: the
compiler works out which borrows change a value. What cannot be known before the
program runs is checked while it runs:

```adesh
let scores = [90, 85];
try {
    print(scores[7]);
} catch (error) {
    print("caught:", error);
}
```

```text output
caught: index out of bounds
```

More in the [memory safety guide](docs/language/memory-safety-guide.md).

## Pleasant to write

Types are inferred, functions are values, and `async` is part of the language:

```adesh
class Account {
    private balance: int = 0;

    fn deposit(amount: int) {
        if amount <= 0 { throw new Error("amount must be positive"); }
        this.balance += amount;
    }

    fn total(): int { return this.balance; }
}

async fn fetch_bonus(years: int): int { return years * 100; }

async fn main() {
    let account = new Account();
    account.deposit(await fetch_bonus(3));
    print("total:", account.total());

    try { account.deposit(-5); } catch (e) { print("refused:", e.message); }

    let even_squares = [1, 2, 3, 4].filter((n) => n % 2 == 0).map((n) => n * n);
    print(even_squares);
}
main();
```

```text output
total: 300
refused: amount must be positive
[4, 16]
```

The [tour](docs/tour.md) shows the whole language in about ten minutes.

## One language, four engines

| Engine | Command | Use it for |
|---|---|---|
| Interpreter | `adesh run app.adesh` | Scripts, debugging, and every language feature and library |
| JIT | `adesh run --njit` or `--adesh-njit` | Long calculations, without a build step |
| Native executable | `adesh build app.adesh -o app` | Programs you ship |
| WebAssembly | `adesh build --target=wasm32-unknown-wasi` | Browsers and sandboxes, for a subset of the language |

All engines share one parser, type checker and ownership checker. Tests run
random programs on them and compare the results. Where they still differ is
listed under [status](docs/status.md).

## Tools that come with it

- **[Adesh Studio](adesh-studio/README.md)**: a desktop IDE with errors shown in
  the line, a debugger, a test panel, all engines side by side, and a view of
  every compiler stage.
- **Editors**: [VS Code](als-vscode/README.md), [Neovim](als-neovim/README.md),
  [Helix](als-helix/README.md), [Emacs](als-emacs/README.md) and
  [Sublime Text](als-sublime/README.md), through the
  [Adesh language server](als/README.md).
- **Debugger**: breakpoints, stepping, watches and changing variables, in any
  editor that speaks the Debug Adapter Protocol.
- **Testing**: write `test fn` next to your code and run `adesh test`.
- **Packages**: [`adl`](docs/toolchain/ADL_PACKAGE_AND_LOCK_GUIDE.md) with a lock file.
- **Libraries**: HTTP, WebSocket, TLS, cryptography, compression, JSON, files,
  time and more. See the [library guide](docs/stdlib-and-networking/stdlib-guide.md).
- **AI, only if you want it**: [Adesh Intelligence](docs/toolchain/ADI.md) works
  with your own key or a local model. Nothing else needs it.

## Install

Download an installer or archive for Windows, Linux or macOS from the
[releases page](https://github.com/adeshlang/adeshlang/releases). To build the
current version from source you need [Rust](https://rustup.rs) and a C compiler:

```bash
git clone https://github.com/adeshlang/adeshlang.git
cd adeshlang
cargo build -p adesh-runtime
cargo build --bin adesh
./target/debug/adesh run examples/hello.adesh
```

Next: [your first program](docs/getting-started.md).

## Where it stands

Adesh is at **v0.4.0** and under active development. Programs run on Linux,
Windows and macOS, and CI executes them on all three. Before 1.0 the language can
still change. The [status page](docs/status.md) says plainly what works where and
what does not yet. Every Adesh example in this README and in the documentation
runs as part of the tests, so what you read here is what you get.

## Take part

Bug reports, examples, documentation and code are welcome: start with
[CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately, as
[SECURITY.md](SECURITY.md) describes. If you like where this is going, a star
helps others find it.

Adesh is released under the [AdeshLang License v2.0](LICENSE), with
[third-party notices](THIRD_PARTY_LICENSES).
