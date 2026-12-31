# AdeshLang Control Flow & Pattern Matching

- **Conditionals:** `if cond { ... } elif cond2 { ... } else { ... }` (parentheses optional).
- **Loops:**
  - `for (let i = 0; i < n; i = i + 1) { ... }`
  - `for (x in arr) { ... }` / `for x in range(0, 10) { ... }`
  - Ranges: `1..5` (exclusive), `1...5` (inclusive — NOT `..=`).
  - `while (cond) { ... }`, `do { ... } while (cond);`
  - `break`, `continue`, `jump <val>;` inside `for` loops.
- **`match`:**
  ```adesh
  let label = match status {
      Ready(code) => `ok:${code}`,
      Failed(msg) => msg,
      _ => "unknown"
  };
  ```
  Unit enum variants omit `()` in `match` arms (`North => ...`).
- **`defer`:** `defer { cleanup(); }` runs in **LIFO** order on scope exit, early return, `break`, `continue`, or unwind.
