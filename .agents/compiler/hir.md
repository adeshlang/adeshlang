# HIR, LIR, and MIR

- HIR lowering: `src/parsing/hir_lower.rs`
- Type checking: `src/typesystem/`
- ADI can dump AST, HIR, and MIR through `CompilerHost` (`inspect_ast`, `inspect_hir`, `inspect_mir`)

These dumps are inspection tools. They do not change backend execution.
