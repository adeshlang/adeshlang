# AdeshLang Classes & OOP

Authoritative sources: `docs/language/oop-guide.md`, `examples/oop/`.

- Constructors use either `ClassName(...)` or `fn init(...)`; subclass constructors call `super(...)`.
- Instance field access uses `this` (almost all examples; `self` is also a reserved keyword).
- Single inheritance via `extends`, interface conformance via `implements`.
- Modifiers: `abstract`, `sealed`, `static`, `readonly`, `get`, `set`, `operator`.
- Visibility: `public` / `pub` (default), `protected`, `private`.
- Method/constructor overloading by arity is supported inside classes.

```adesh
class Animal {
    fn Animal(name: string) { this.name = name; }
    fn speak(): string { return "..."; }
}
class Dog extends Animal {
    fn Dog(name: string) { super(name); }
    fn speak(): string { return `${this.name}: woof`; }
}
```
