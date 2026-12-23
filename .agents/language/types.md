# Types

Authoritative sources: `src/typesystem/`, `docs/type-system-guide.md`.

The type checker entry point used by `adesh check` is `check_module_in` in `src/typesystem/type_system/entry.rs`.

Primitive integer types documented by the project include `i32`, `i64`, `u8`, and related widths. Use the repository type-system guide and compiler diagnostics rather than guessing conversions.
