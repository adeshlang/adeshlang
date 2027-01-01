# AdeshLang Error Handling

AdeshLang supports both algebraic error values and exceptions:

1. **Algebraic (`Result<T, E>` & `Option<T>`):**
   - `Option<T>`: `Some(v)` / `None()`.
   - `Result<T, E>`: `new Result.Ok(v)` / `new Result.Err(e)` (or `Result.Ok(v)`).
   - Handled via `match` and postfix `?` propagation.
2. **Exceptions (`try` / `catch` / `throw`):**
   ```adesh
   try {
       throw error("failed");
   } catch (e) {
       print(e.message);
       if e instanceof "UserError" { print("user error"); }
   }
   ```
   Built-in error types: `Error`, `UserError`, `RuntimeError`, `TypeError`, `ParseError`, `LexicalError`, `IoError`.

> **WASM caveat:** `try`/`catch` is not supported on some WASM targets; check `doc_status/phase-21x/` and `TARGET_MATRIX.md`.
