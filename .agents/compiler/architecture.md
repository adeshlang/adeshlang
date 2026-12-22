# Compiler architecture

Pipeline:

1. Lexer (`src/parsing/lexer.rs`)
2. Parser (`src/parsing/parser/`)
3. AST (`src/parsing/ast.rs`)
4. HIR lowering (`src/parsing/hir_lower.rs`)
5. Type checking (`src/typesystem/`)
6. Compile-time memory safety (`src/parsing/compile_time_memory_safety/`)
7. Backends: interpreter, JIT/NJIT, AOT, WASM

`adesh check` runs semantic indexing, type checking, and ownership/memory-safety validation.

ADI exposes these stages through structured diagnostics. It does not replace them.
