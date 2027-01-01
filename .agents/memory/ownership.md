# AdeshLang Ownership & Move Semantics

Authoritative sources: `src/parsing/compile_time_memory_safety/mod.rs`, `src/memory/`, `docs/language/memory-safety-guide.md`, `doc_status/phase-28/`, `doc_status/phase-29/`.

- **Zero-GC, deterministic drop:** Single owner per non-copy value. Primitives copy; heap/compound values move.
- Use-after-move triggers `E0382` / `MEM-E001`.
- Drop runs in reverse declaration order at scope exit; `DropFlags` handle conditional moves & partial field init (Phase 29).
- Small-value optimizations: SSO (strings ≤ 22B), SAO (arrays ≤ 7 elems).
- **Regions / arenas:** `region Temp { ... }` provides O(1) bulk cleanup; references cannot escape and `share` (ARC) is forbidden inside regions.
- **Embedded mode (`--embedded`):** disables heap allocation, `share`, and `weak` (`AD0004`); stack + arena only.
- **Mandatory gate:** `parsing::compile_time_memory_safety::check_memory_safety_compile_time_in` (`src/parsing/compile_time_memory_safety/mod.rs`). Note: `src/parsing/unified_safety_pass.rs` is NOT wired into any compile path.
- **RAII asymmetry:** `memory::raii::transform_ast_with_raii` runs for interpreter/AOT/WASM, but **Native JIT deliberately skips it** because its handle slab owns lifecycle.
