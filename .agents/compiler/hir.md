# HIR & Middle-End IRs

- **HIR:** `src/parsing/hir.rs`, `src/parsing/hir_lower.rs` (`ast_to_hir`), `src/parsing/hir_passes.rs`, `src/parsing/hir_type_verify.rs`.
- **MIR:** `src/ir/mir/` (ownership graph, CFG definite-init drop insertion, ARC insertion).
- **VIR:** `src/ir/vir/` (backend-neutral SSA; opt-in `ADESH_USE_VIR=1`).
- **LIR:** `src/backends/common/lir/` (used by Cranelift NJIT / AOT).
- **Machine IR (`NativeModule`):** `src/backends/native/lower.rs` → `crates/adesh-codegen` (used by Adesh Native JIT and Native AOT).
- Inspect any IR via `adesh run --dump-ast|--dump-hir|--dump-mir|--dump-vir|--dump-lir|--dump-cfg <file>`.
