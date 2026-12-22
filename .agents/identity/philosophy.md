# Design philosophy

- Prefer compile-time ownership guarantees over runtime checks when a compile-time guarantee is possible.
- Preserve explicit ownership and a no-GC memory model.
- Keep the compiler as the source of truth for validity.
- AI assistance is optional and must not change interpreter, NJIT, AOT, or WASM behavior.
