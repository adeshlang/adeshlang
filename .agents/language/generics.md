# AdeshLang Generics

Authoritative sources: `src/parsing/parser/functions.rs`, `examples/generics/`.

```adesh
fn identity<T>(value: T): T { return value; }
let n: int = identity<int>(100);

class BoxHolder<T> {
    BoxHolder(val: T) { this.value = val; }
    fn transform<U>(f): U { return f(this.value); }
}
```

**Parser constraint:** Generic parameter lists accept **bare identifiers only** (`<T, U>`). Trait/interface bounds like `<T: Ord>` are rejected by `src/parsing/parser/functions.rs`.
