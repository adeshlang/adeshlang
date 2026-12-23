# Objects

Object lifetime, ARC (`share` / `strong` / `weak`), and virtual dispatch are implemented across the interpreter and native runtime. See `src/memory/object_lifetime.rs` and `docs/phase-29/PHASE29_ARCHITECTURE.md`.

Strong cycles are not collected automatically. Prefer Weak back-references where the ownership docs require them.
