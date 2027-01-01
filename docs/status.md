# Status

Adesh v0.4.0, January 2027. This page says what works, where, and what does not yet.

## Platforms

| Platform | Evidence |
|---|---|
| Linux x86-64 | Programs run on every engine in CI, also random ones |
| Windows x64 | Programs run in CI |
| macOS, Apple silicon and Intel | Programs run in CI |
| Linux AArch64, RISC-V 64, i686 | Run in the QEMU emulator; i686 supports a subset |
| 8086, AVR, DSP56000 | Experimental; small programs and encoding tests |
| WebAssembly | A subset of the language, run in V8 and Wasmtime |
| GPU | Experimental; writes MLIR, and only in debug builds |

## Language

These give the same result in the interpreter, both JITs and executables, and are
tested that way: functions, closures, default and rest parameters, generics,
structs, classes, inheritance, overloads by number of arguments, enums, `match`,
`Option`, `Result`, exceptions, `defer`, ownership and borrowing, counted sharing,
destructors, arrays, objects, templates, big integers, `async`, `await` and
`spawn`.

These need the interpreter:

| Feature | In compiled code |
|---|---|
| Operators of your own (`operator +`) | Raises an error |
| Getters (`get name()`) | Reads `null` |
| `private`, `const`, `sealed`, `abstract` and missing interface methods | Not enforced; use the interpreter or `adesh run` in your tests |
| `@memoize`, `@retry`, `@benchmark` and other built-in decorators | Refused; decorators of your own work |
| `Promise.all`, `Promise.race` and promises kept in module variables | Refused or an error |
| Channels from `makeChannel` | Refused or an error |

Also open:

- **Passing a borrow to a function without types can give a wrong result in compiled
  code.** In `fn total(numbers)`, called as `total(&numbers)`, a loop may see no
  elements. Pass the array itself, or give the parameter a type: then the compiler
  refuses what it cannot do.
- Static fields of classes, and converting text to a number with `as`, do not work
  in compiled code.
- With `--njit`, `typeof` of a module variable can give the smallest type that fits its
  value instead of the type that was written.
- A nullable return type (`fn f(): int?`) is refused when the function returns a value.
- Borrowed arrays as typed parameters (`&[int]`) and `region` work in the
  interpreter, but not in executables.
- A cycle of counted references is not freed unless one link is `weak`.
- In some cases a destructor does not run in the interpreter or a JIT. It never
  runs twice or too early.
- Generic parameters take no bounds (`<T: Ord>`).
- WebAssembly has no `match`, exceptions, `spawn` or networking yet.

## Libraries

The interpreter has all of them. The JITs have most, except
parts of `Time` and `Regex`. Executables have `Math`,
`fs`, the HTTP router and the `std:` modules. `adesh build` refuses a library
function it does not have and names it. The
[library guide](stdlib-and-networking/stdlib-guide.md) marks each example. `HTTP.Server(...).listen()` fails to start;
`std:http` servers work on every engine.

## Tools

| Tool | State |
|---|---|
| Language server, formatter, test runner | In daily use, tested |
| Debugger | On the interpreter; stops the main thread; the program has no standard input |
| Adesh Studio | Tested on Linux; tests pending on Windows and macOS |
| `adl` | Creates projects and manages dependencies. `adl run` and `adl build` only print the build plan; use `adesh run` and `adesh build` |
| Adesh Intelligence | Tested with a simulated provider |

## Releases

The newest release is on the
[releases page](https://github.com/adeshlang/adeshlang/releases). This
documentation describes v0.4.0. Certification of its release builds is pending.

Engineers keep a detailed log in [`doc_status`](../doc_status/README.md).
