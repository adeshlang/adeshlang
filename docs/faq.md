# Questions and answers

### What is Adesh?

A statically typed, general-purpose programming language with compile-time
ownership checks and no garbage collector. One program runs in an interpreter, in
a JIT, as a native executable and, for a subset, as WebAssembly. It is also called
AdeshLang. Files end in `.adesh`.

### Is it fast?

Yes, when code is typed. In eight small benchmarks its executables take 0.98 to
1.52 times as long as the same programs in Rust with `rustc -O`, with overflow
checks on. Code without types is much slower. See the
[performance guide](compiler-and-runtime/performance-guide.md).

### Is it just a wrapper around LLVM, or does it compile to C?

Neither. Adesh has its own code generator, object format, linker and runtime. One
of its two JITs, `--njit`, uses Cranelift; the other, `--adesh-njit`, uses the
code generator of Adesh.

### Is it interpreted?

Only if you want that. `adesh run` interprets by default, because that starts at
once and supports everything. `adesh build` makes a native executable.

### How is memory managed?

By ownership. Each value has one owner and is released when the owner goes away.
The compiler refuses programs that use a moved value, mix conflicting borrows or
return a reference to a local. For shared values there is explicit reference
counting. See [memory safety](language/memory-safety-guide.md).

### Does it guarantee memory safety?

Code without `unsafe` and foreign functions is meant to be memory safe: ownership
is checked at compile time, and indices, arithmetic and types while it runs. This
is tested, not formally proven. A way around it is a bug we want to
[hear about](../SECURITY.md).

### Does it have null?

Yes. A type like `string?` can be null, and `?.` and `??` handle it. `Option` and
`Result` exist as well.

### Which systems does it run on?

Linux x86-64, Windows x64 and macOS on Apple silicon and Intel run programs in CI.
Linux on AArch64, RISC-V 64 and i686 is tested in an emulator. [Status](status.md)
has the table.

### Is it ready for production?

It is v0.4.0. The core language is tested widely, on every engine, but it can still
change, and there are known gaps. Use
it for tools, experiments and learning now; for critical systems, read
[status](status.md) first and test well.

### Does it need AI or an account?

No. [Adesh Intelligence](toolchain/ADI.md) is optional, and off until you set it up.

### How can I be sure that this documentation is right?

The Adesh programs in the README and in `docs/` are run by
[a test](../tests/docs_examples_test.rs), on every engine that they are
said to work on. If you find a mistake, please report it.
