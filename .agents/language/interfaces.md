# AdeshLang Interfaces & `extend`

Authoritative sources: `examples/interfaces/`, `examples/extend/`, `src/parsing/lexer.rs`.

AdeshLang does **not** have `trait` or `impl` keywords in surface syntax. Use `interface`, `implements`, and `extend`:

```adesh
interface Printable {
    fn print_details();
}

class Book implements Printable {
    fn Book(title: string) { this.title = title; }
    fn print_details() { print(this.title); }
}

// Add methods to existing types (classes, structs, enums)
extend PointHelpers on Point {
    fn manhattan(): i32 { return this.x + this.y; }
}

// Implement an interface externally
extend on User: Printable { ... }
extend Summary for Point { ... }
```

Inside `extend ... on MyEnum`, `this` exposes `.tag` and `.value`.
Internal Rust `Send` / `Sync` traits exist inside `src/typesystem/traits/mod.rs`.
