# Ownership

Adesh uses exclusive ownership, moves, borrowing, ARC, and deterministic cleanup. There is no tracing collector.

The mandatory compile-time gate is `check_memory_safety_compile_time_in` in `src/parsing/compile_time_memory_safety/mod.rs`. CLI parsing for safety uses `check_ownership_and_parse_in` in `src/cli/parsing.rs`.

`unified_safety_pass.rs` is not the production gate; do not describe it as the enforced path.
