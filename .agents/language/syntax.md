# AdeshLang Syntax Reference

Authoritative sources: `src/parsing/lexer.rs`, `src/parsing/ast.rs`, `src/parsing/parser/`, `examples/01_Basics/`, `examples/syntax/`, `examples/formatting/`, `examples/ranges/`.

## Exact Reserved Keywords (`src/parsing/lexer.rs`)

- **Declarations & types:** `let`, `const`, `fn`, `type`, `struct`, `enum`, `class`, `interface`, `implements`, `extend`, `extends`, `abstract`, `sealed`, `static`, `constructor`, `get`, `set`, `operator`, `extern`, `private`, `protected`, `public`, `pub`, `int`, `Int`, `uint`, `readonly`, `raw`, `vec`, `new`, `this`, `self`, `super`, `on`, `as`.
- **Control flow & match:** `if`, `else`, `elif`, `do`, `while`, `for`, `in`, `of`, `break`, `continue`, `jump`, `return`, `match`, `defer`, `try`, `catch`, `throw`.
- **Modules:** `import`, `export`, `from`, `default`.
- **Memory & concurrency:** `share`, `strong`, `weak`, `region`, `unsafe`, `alloc`, `free`, `async`, `await`, `spawn`, `thread_local`, `atomic`.
- **Values & logic:** `true`, `false`, `null`, `and`, `or`, `not`, `instanceof`, `typeof`, `_`.
- **Decorators & testing:** `decorator`, `compile`, `runtime`, `typecheck`, `emit`, `require`, `proceed`, `test`, `ignore`, `expect_fail`.
- **Special tokens:** `$cImport`, `#[`, `@`, `/** ... */`, raw strings `r"..."` / `r#"..."#`.
- **Not keywords in lexer:** `trait`, `impl`, `mut`.

## Core Forms

```adesh
// Bindings (`let` is mutable by default; `const` is immutable)
let a = 10;
const PI = 3.14159;
let x, y = 1, 2;
x, y = y, x;

// Functions (`:` return type; `->` is used in `extern "C"`)
fn add(a: i64, b: i64): i64 { return a + b; }

// Classes & Imports
class Person {
    fn Person(name) { this.name = name; }
    fn greet() { print(`Hello ${this.name}`); }
}
import utils as math;
import { name } from Module;
```

## Key Traps

- Integer division: `10 / 3 == 3` when both operands are ints; explicit `~/` also exists.
- Ranges: `1..5` (exclusive), `1...5` (inclusive — NOT `..=`).
- Equality: both `==`/`!=` and strict `===`/`!==`.
- Template literals: backticks `` `${expr:spec}` `` (e.g., `` `${score:.1f}` ``, `` `${n:HEX}` ``, `` `${price:currency(USD)}` ``).
- `print(...)` appends `\n` by default.
- Comments: `//`, `#` (except `#[`), `/* ... */`, `/** ... */`.
