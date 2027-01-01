# Why Adesh

Most languages ask you to choose. Scripting languages are quick to write and slow
to run. Systems languages are fast, and ask for lifetimes, build systems and a C
toolchain. Languages in between often bring a garbage collector.

Adesh is an attempt not to choose:

- **Write** code that looks like TypeScript, with inferred types.
- **Check** ownership and borrowing at compile time, without lifetime annotations.
- **Run** it at once in the interpreter, and **ship** it as a native executable.
- **Install** one download, with no LLVM, GCC or MSVC behind it.

## What is unusual about it

**Ownership that stays out of the way.** You write `&value` to borrow. Whether the
borrow may change the value is worked out by the compiler, so there is no `&mut`
and no `'a`. When counted sharing is what you want, `share`, `strong` and `weak`
are words of the language.

**Errors instead of wrong numbers.** Integer overflow, a bad index and division by
zero raise an error you can catch. They are checked in the optimized executable
too. Where the compiler can prove that a check cannot fail, it leaves it out.

**Its own toolchain, down to the linker.** Adesh has its own machine code
generator, object format ([ADOB](architecture/OBJECT_FORMAT.md)) and linker
([`adeshlink`](compiler-and-runtime/LINKER.md)), which write ELF, PE, Mach-O and
WebAssembly. That is why a download is enough, and why `Hello, World!` can be
244 bytes.

**You can look inside.** `adesh inspect-ir` and the Compiler Lab in
[Adesh Studio](../adesh-studio/README.md) show each stage between your source and
machine code. That makes it a good language for learning how compilers work.

## Compared with others

| | Adesh | Rust | Go | TypeScript |
|---|---|---|---|---|
| Memory | Ownership, no collector | Ownership, no collector | Garbage collector | Garbage collector |
| Lifetime annotations | None | Sometimes needed | None | None |
| Integer overflow | Error, also when optimized | Wraps in release builds by default | Wraps | Numbers are floats |
| Run without a build step | Interpreter and JIT | No | `go run` builds first | Needs a JavaScript runtime |
| Native executable | Yes | Yes | Yes | Not by itself |
| External linker or LLVM | Not needed | Needed | Not needed without cgo | Does not apply |
| Maturity | v0.4.0, young | Stable since 2015 | Stable since 2012 | Stable since 2014 |

## Choose Adesh if

- you want native speed and no garbage collector, in code that is easy to read;
- you write tools, services, numeric code or small executables;
- you teach or study languages and compilers;
- you enjoy a young project where your report or patch counts.

## Choose something else for now if

- you need a stable language and a large package ecosystem today;
- your program must compile to WebAssembly and uses the whole language;
- you rely on a library that compiled Adesh programs do not have yet.

[Status](status.md) has the details.
