---
name: adesh-types-oop-generics
description: AdeshLang type system, primitives, collections, type aliases, structs, enums, classes, interfaces, extend blocks, generics, Option/Result, match, and error handling.
---

# AdeshLang Types, OOP, `extend` & Generics

**Authoritative sources:** `src/typesystem/`, `docs/language/type-system-guide.md`, `docs/language/oop-guide.md`, `examples/advanced_types/`, `examples/structures/`, `examples/enum/`, `examples/oop/`, `examples/interfaces/`, `examples/extend/`, `examples/generics/`, `examples/errors/`.

## 1. Type System Overview

- **Primitives:** `i8`–`i128`, `u8`–`u128`, `int`/`Int`, `uint`, `f32`, `f64`, `bool`, `char`, `string`, `void`, `null`, `BigInt` (`n`), `complex` (`j`).
- **Composites:** `[T]` (dynamic array), `[T; N]` (fixed), `[T; raw]` (raw), `(T1, T2)` (tuple), `set`, `object` / `{ k: v }`, `fn(A, B): R`, `T?` (nullable), union `A | B`.
- **Casts & Introspection:** `expr as TargetType`, `typeof x`, `type(x)`, `sizeof(x)`, `x instanceof ClassOrInterface`.
- **Type aliases (`type`):**
  ```adesh
  type UserId = u64;
  type Container<T> = { value: T, tag?: string = "box" };
  ```
- **Static checking:** `src/typesystem/type_system/entry.rs` (`check_ast`, `check_module`, `check_module_in`) runs before execution across backends. Flow-sensitive narrowing is implemented in `src/typesystem/type_system/narrowing.rs`.

## 2. Structs & Enums

```adesh
// Structs (definitions prefer `;`, literals use `,`)
struct Point { x: i32; y: i32; };
let p = Point { x: 3, y: 4 };

// Enums (unit and payload variants)
enum Status { Ready(code), Failed(message) }
let s1 = new Status.Ready(200);
let s2 = Status.Ready(200);      // Also valid without `new`
// Unit variants use `()` when constructed: Direction.North()
// Enum values expose `.tag` and `.value`.
```

## 3. Classes, Inheritance & Interfaces

```adesh
interface Printable {
    fn print_details();
}

abstract class Shape {
    abstract fn area(): f64;
}

class Circle extends Shape implements Printable {
    private radius: f64;

    fn Circle(r: f64) {          // Constructor: ClassName(...) or fn init(...)
        this.radius = r;
    }

    fn area(): f64 {
        return 3.14159 * this.radius * this.radius;
    }

    fn print_details() {
        print(`Circle r=${this.radius}`);
    }
}
```

- Visibility: `public` / `pub` (default), `protected`, `private`.
- Modifiers: `abstract`, `sealed`, `static`, `readonly`, `get`, `set`, `operator`.
- Subclass constructors call `super(...)`.
- Method/constructor overloading by arity is supported inside classes.

## 4. `extend` Blocks (No `impl` / `trait` Keywords)

```adesh
// Add methods to an existing struct/class/enum
extend PointHelpers on Point {
    fn manhattan(): i32 {
        return this.x + this.y;
    }
}

// Implement an interface externally
extend on User: Printable {
    fn print_details() { print(this.name); }
}
// Rust-like extend form also observed in examples/extend/06_interface_extend.adesh:
extend Summary for Point {
    fn summarize(): string { return `(${this.x}, ${this.y})`; }
}
```

Inside `extend ... on MyEnum`, `this` provides `.tag` and `.value`.

## 5. Generics

```adesh
fn identity<T>(value: T): T { return value; }
let n: int = identity<int>(100);

class BoxHolder<T> {
    BoxHolder(val: T) { this.value = val; }
    fn transform<U>(f): U { return f(this.value); }
}
```

> **Parser Constraint:** Generic parameter lists accept **bare identifiers only** (`<T, U>`). Trait/interface bounds (`<T: Ord>`) are rejected by `src/parsing/parser/functions.rs`.

## 6. `match`, `Option<T>`, `Result<T, E>` & Errors

```adesh
let label = match status {
    Ready(code) => `ok:${code}`,
    Failed(msg) => msg,
    _ => "unknown"
};

// Exceptions
try {
    throw error("something failed");
} catch (e) {
    print(e.message);
    if e instanceof "UserError" { print("user error"); }
}
```

- `Option<T>`: `Some(v)` / `None()`.
- `Result<T, E>`: `new Result.Ok(v)` / `new Result.Err(e)` (or `Result.Ok(v)`).
- In `match` arms, unit variants omit `()` (`North => ...`).
- Built-in error types: `Error`, `UserError`, `RuntimeError`, `TypeError`, `ParseError`, `LexicalError`, `IoError`.
- Note on collection methods: some native datatype methods return a new value unless written back (`arr = arr.push(x)`), while `Collections.Vec<T>` mutates in place.
