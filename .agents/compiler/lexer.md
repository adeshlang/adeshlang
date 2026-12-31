# Lexer (`src/parsing/lexer.rs`)

- Entry: `Lexer::new(source)` → `tokenize()` / `tokenize_recovering()` → `Vec<Token>`.
- Keyword table: `Lexer::ident` (`src/parsing/lexer.rs`).
- Notable tokens: `TokenKind::CImport` (`$cImport`), `TokenKind::TildeSlash` (`~/`), `TokenKind::HashBracket` (`#[`), `TokenKind::DocComment` (`/** ... */`), `TokenKind::Template` (backtick `` `${...}` ``), typed numeric suffixes (`U8Lit`..`U128Lit`, `I8Lit`..`I128Lit`, `F32Lit`, `F64Lit`, `BigIntLit`, `ComplexLit`).
- `trait`, `impl`, and `mut` are **not** keywords in `lexer.rs`.
- `pub` maps to `TokenKind::Public`; both `int` and `Int` map to `TokenKind::Int`.
