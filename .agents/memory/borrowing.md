# Borrowing

Adesh uses exclusive ownership and borrowing. The production compile-time gate is `check_memory_safety_compile_time_in` in `src/parsing/compile_time_memory_safety/`. CFG borrow checking lives in `src/parsing/cfg_borrow/`.

See `docs/MEMORY_SAFETY.md`. Backend coverage is uneven; treat compiler diagnostics as authoritative.
