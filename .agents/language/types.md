# AdeshLang Type System

Authoritative sources: `src/typesystem/`, `docs/language/type-system-guide.md`, `examples/type_keyword/`, `examples/advanced_types/`.

- **Numeric types:** `i8`–`i128`, `u8`–`u128`, `int`/`Int`, `uint`, `f32`, `f64`, `BigInt` (`100n`), `complex` (`5j`).
- **Numeric literals:** decimal, `0xFF`, `0b1111_0000`, `0o377`, `_` separators, scientific `1.5e-3`, typed suffixes (`255u8`, `100i32`, `1.5f32`).
- **Other primitives:** `bool`, `char`, `string`, `void`, `null`.
- **Composites:** `[T]` (dynamic array), `[T; N]` (fixed), `[T; raw]` (raw), `(T1, T2)` (tuple), `set`, `object` / `{ k: v }`, `fn(A, B): R`, `T?` (nullable), union `A | B`.
- **Type aliases (`type`):**
  ```adesh
  type Port = u16;
  type Endpoint = { host: string, port: Port, timeout?: u32 = 5000 };
  ```
- **Algebraic data types:**
  - `Option<T>`: `Some(v)` / `None()`
  - `Result<T, E>`: `new Result.Ok(v)` / `new Result.Err(e)` (or `Result.Ok(v)`)
  - `struct Point { x: i32; y: i32; };` (definitions prefer `;`, literals use `,`)
  - `enum Status { Ready(code), Failed(msg) }` (instances expose `.tag` and `.value`)
- **Casts & introspection:** `expr as T`, `typeof x`, `type(x)`, `sizeof(x)`, `x instanceof ClassOrInterface`.
- **Static checker:** `src/typesystem/type_system/entry.rs` (`check_ast`, `check_module`, `check_module_in`) with flow-sensitive narrowing in `narrowing.rs`.
