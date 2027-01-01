# Getting started with Adesh

## Install

Take an installer or archive for your system from the
[releases page](https://github.com/adeshlang/adeshlang/releases). It contains the
compiler `adesh`, the package manager `adl`, the language server `als`, the
editors and the native toolchain. Using Adesh needs no C compiler and no LLVM.

To build Adesh itself, install [Rust](https://rustup.rs) and a C compiler, then run:

```bash
git clone https://github.com/adeshlang/adeshlang.git
cd adeshlang
cargo build -p adesh-runtime
cargo build --bin adesh
```

The compiler is then `target/debug/adesh`. Build the runtime first and in its own
command, because executables are linked with it. [Docker](toolchain/DOCKER_GUIDE.md)
works too.

`adesh doctor` checks an installation.

## Your first program

Write this to `hello.adesh`:

```adesh
fn greet(name: string): string {
    return `Hello, ${name}!`;
}

print(greet("world"));
```

```text output
Hello, world!
```

Run it:

```bash
adesh run hello.adesh
```

Make an executable of it:

```bash
adesh build hello.adesh -o hello
./hello
```

## See what the compiler catches

```adesh fails=E0308
fn double(n: int): int { return n * 2; }
print(double("two"));
```

```text
error[E0308]: argument 1 expects i32, found String
```

Type and ownership errors stop a program before it starts, on every engine.
`adesh check hello.adesh` looks for them without running anything, and
`adesh --explain E0308` explains a code.

## Add a test

```adesh test
fn double(n: int): int { return n * 2; }

test fn doubles_a_number() {
    assert_eq(double(21), 42);
}
```

```bash
adesh test hello.adesh
```

## Start a project

```bash
adl new my_app
cd my_app
adesh run src/main.adesh
adesh build src/main.adesh -o my_app
```

## Set up your editor

Install the extension for [VS Code](../als-vscode/README.md),
[Neovim](../als-neovim/README.md), [Helix](../als-helix/README.md),
[Emacs](../als-emacs/README.md) or [Sublime Text](../als-sublime/README.md), or
use [Adesh Studio](../adesh-studio/README.md), which needs no setup.

## Next

- [Tour of the language](tour.md)
- [Language reference](language/language-reference.md)
- [Command line](toolchain/cli-guide.md)
- [Examples](../examples/README.md)
