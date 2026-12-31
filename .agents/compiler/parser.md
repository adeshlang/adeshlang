# Parser (`src/parsing/parser/`)

- Entry: `Parser::new(tokens)` → `parse_program()` / `parse_program_recovering()` (`src/parsing/parser/core.rs`) → `Vec<Stmt>` (`src/parsing/ast.rs`).
- Generic parameter lists in `src/parsing/parser/functions.rs` accept **bare identifiers only** (`<T, U>`); bounds like `<T: Ord>` are rejected.
- Struct definitions prefer `;` delimiters (`struct Point { x: i32; y: i32; };`); struct literals use `,`.
- Normal functions accept `: ReturnType`; `extern "C"` accepts `-> ReturnType`.
- Template literal format specs are parsed and validated at parse time.
