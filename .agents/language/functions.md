# AdeshLang Functions & Closures

Authoritative sources: `src/parsing/parser/functions.rs`, `examples/functions/`, `examples/decorators/`.

- Named functions use `: ReturnType` (NOT `->`):
  ```adesh
  fn add(a: i64, b: i64): i64 { return a + b; }
  ```
- Untyped parameters and return types are supported when type inference applies.
- Default params (`fn f(a, b = 10)`), rest/variadic params (`fn sum(...nums)`).
- Anonymous / higher-order functions: `fn(x: i64): i64 { return x * 2; }` or `fn(x) => x * 2`.
- Decorators: `decorator log(target, meta) { return fn(a, b) { return target(a, b); }; }` applied via `@log`. Stacking many decorators has O(n²) overhead.
- `extern "C"` declarations use `->` for return types: `extern "C" fn strlen(s: ptr<u8>) -> usize;`.
