# ARC

Adesh has first-class ARC (`share`, `strong`, `weak`) documented in the project README and `docs/MEMORY_SAFETY.md`. There is no tracing garbage collector.

Introspection methods such as `.strong_count()` are interpreter/JIT facilities in the current status notes. Do not claim AOT or WASM coverage without checking `CURRENT_STATE.md`.
