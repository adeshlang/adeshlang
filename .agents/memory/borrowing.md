# AdeshLang Borrowing & NLL

Authoritative sources: `src/parsing/cfg_borrow/`, `examples/borrow/`, `examples/borrowing/`, `examples/memory_safety/borrowing/`.

- **No `&mut` keyword:** Borrowing uses `&x`. Multiple shared borrows OR one exclusive borrow are allowed; exclusivity is auto-inferred by the compiler from usage.
- NLL (non-lexical lifetimes) releases borrows at last use via the CFG borrow checker (`src/parsing/cfg_borrow/`).
- **Runtime caveat (`examples/memory_safety/borrowing/exclusive_borrow.adesh`):** Avoid indexing directly through a borrow on runtimes that disallow it; mutate the owned array directly.
- Common codes: `E0499` (multiple mutable borrows), `E0502` (mutable + immutable borrow), `E0505` (move while borrowed), `E0597` (dropped while borrowed).
