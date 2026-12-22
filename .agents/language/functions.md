# Functions

Functions are parsed as `StmtKind::Function` in `src/parsing/ast.rs`.

`adesh check` validates signatures and statement types after lexing and parsing. Agents must re-run the compiler after proposing a function change.
