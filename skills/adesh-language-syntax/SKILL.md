---
name: adesh-language-syntax
description: Exact AdeshLang 0.3.0 syntax, lexer keywords, operators, literals, template formatting, type aliases, and common syntax traps vs Rust/TypeScript/Python.
---

# AdeshLang Language Syntax & Traps

**Authoritative sources:** `src/parsing/lexer.rs`, `src/parsing/ast.rs`, `src/parsing/parser/`, `examples/01_Basics/`, `examples/syntax/`, `examples/formatting/`, `examples/type_keyword/`, `examples/ranges/`.

## 1. Exact Reserved Keywords (`src/parsing/lexer.rs`)

- **Declarations & Types:** `let`, `const`, `fn`, `type`, `struct`, `enum`, `class`, `interface`, `implements`, `extend`, `extends`, `abstract`, `sealed`, `static`, `constructor`, `get`, `set`, `operator`, `extern`, `private`, `protected`, `public`, `pub` (alias for `public`), `int`, `Int`, `uint`, `readonly`, `raw`, `vec`, `new`, `this`, `self`, `super`, `on`, `as`.
- **Control Flow & Match:** `if`, `else`, `elif`, `do`, `while`, `for`, `in`, `of`, `break`, `continue`, `jump`, `return`, `match`, `defer`, `try`, `catch`, `throw`.
- **Modules:** `import`, `export`, `from`, `default`.
- **Memory, Async & Concurrency:** `share`, `strong`, `weak`, `region`, `unsafe`, `alloc`, `free`, `async`, `await`, `spawn`, `thread_local`, `atomic`.
- **Values & Boolean/Type Ops:** `true`, `false`, `null`, `and`, `or`, `not`, `instanceof`, `typeof`, `_`.
- **Decorators & Phases:** `decorator`, `compile`, `runtime`, `typecheck`, `emit`, `require`, `proceed`.
- **Testing:** `test`, `ignore`, `expect_fail`.
- **Special Tokens:** `$cImport`, `#[`, `@`, `/** ... */` (doc comment), raw strings `r"..."` / `r#"..."#`.

> **NOT keywords in `lexer.rs`:** `trait`, `impl`, `mut`. Do not emit them in generated `.adesh` code.

## 2. Comments, Literals & Operators

- **Comments:** `// line`, `# line` (except `#[`), `/* block */`, `/** doc comment */`.
- **Numeric literals:** decimal, `0xFF`, `0b1111_0000`, `0o377`, `_` separators, scientific `1.5e-3`.
- **Suffixes:** `u8`/`u16`/`u32`/`u64`/`u128`, `i8`/`i16`/`i32`/`i64`/`i128`, `f32`/`f64`, BigInt `100n`, complex `5j`.
- **Arithmetic:** `+`, `-`, `*`, `/`, `~/` (explicit integer div), `%`, `**` (power), `++`, `--`, compound `+=`, `-=`, `*=`, `/=`, `%=`, `**=`.
- **Bitwise:** `&`, `|`, `^`, `~`, `<<`, `>>`, compound `&=`, `|=`, `^=`, `<<=`, `>>=`.
- **Comparison:** `==`, `!=`, `===`, `!==`, `<`, `<=`, `>`, `>=`.
- **Logical:** `&&`, `||`, `!`, `and`, `or`, `not`.
- **Null/Optional/Range:** `?`, `?.`, `??`, `??=`, `..` (exclusive range), `...` (inclusive range & spread/rest), `=>`.

## 3. Core Forms (Verified Examples)

```adesh
// Bindings (let is mutable by default; const is immutable)
let a = 10;
a = 20;
const PI = 3.14159;
let x, y, z = 10, 20, 30;
let p: i32, q: f64 = 42, 3.14;
x, y = y, x;

// Functions (use `:` for return types, NOT `->`)
fn add(a: i64, b: i64): i64 {
    return a + b;
}
let double = fn(n: i64): i64 { return n * 2; };

// Conditionals & Loops
if x == 1 {
    print("one");
} elif x == 2 {
    print("two");
} else {
    print("other");
}

for (i in 1..5) { print(i); }    // 1, 2, 3, 4 (exclusive)
for (j in 1...5) { print(j); }   // 1, 2, 3, 4, 5 (inclusive)
for (let i = 0; i < 5; i = i + 1) { print(i); }
while (a > 0) { a = a - 1; }

// Template literals (backticks REQUIRED; `${expr:spec}`)
let name = "Adesh";
let score = 98.456;
print(`${name} scored ${score:.1f}`);
print(`${255:HEX}`, `${10:bin}`, `${42:0>6}`);

// TypeScript-style `type` aliases & member types
type Port = u16;
type Endpoint = { host: string, port: Port, timeout?: u32 = 5000 };

// Imports & Exports
import "./utils.adesh" as utils;
import HTTP;
import "std:http" as http;
from "./utils.adesh" import sum, PI;
export fn greet(name: string): string { return `Hello ${name}`; }
```

## 4. Common Syntax Traps vs Rust / TypeScript / Python

| Trap | Wrong | Right in AdeshLang |
|---|---|---|
| Function return type | `fn f(x: i32) -> i32` | `fn f(x: i32): i32` (`->` is used in `extern "C"`) |
| Inclusive range | `1..=5` | `1...5` |
| Mutable binding | `let mut x = 1;` | `let x = 1;` (`const` for immutable) |
| Mutable borrow | `let r = &mut x;` | `let r = &x;` (exclusivity auto-inferred) |
| Trait syntax | `trait Foo {}` / `impl Foo for T` | `interface Foo {}` / `extend Foo on T` or `extend Foo for T` |
| Generic bounds | `fn max<T: Ord>(a: T, b: T)` | `fn max<T>(a: T, b: T)` (bare type params only) |
| String interpolation | `"Hello {name}"` or `f"..."` | `` `Hello ${name}` `` |
| Struct definition | `struct Point { x: i32, y: i32 }` | Prefer semicolons: `struct Point { x: i32; y: i32; };` (literals use `,`) |
| `print` newline | assuming no newline | `print(...)` already appends `\n` by default |
| Integer division | expecting float from `10 / 3` | `10 / 3 == 3` when both operands are ints |
| Top-level `fn main()` | assuming auto-call always | Standalone scripts often call `main();` explicitly (except `adesh test` / async entrypoints) |

## 5. Decorators & Directives

- File-top directives: `@compile aot`, `@compile wasm`, `@compile gpu` (debug-only).
- Decorators: `decorator log(target, meta) { return fn(a, b) { return target(a, b); }; }` applied with `@log fn add(x, y) { ... }`.
- Built-ins include `@memoize`, `@trace`, `@benchmark`, `@deprecated("msg")`, `@retry(n, ms)`, `@timeout(ms)`, `@sealed`, `@test`, `@ignore`.
- Note from `examples/decorators/basic_examples.adesh`: stacking many decorators has O(n²) overhead.
