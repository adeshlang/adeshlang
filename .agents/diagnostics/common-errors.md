# Common Errors & Diagnostic Codes

- Use `adesh --explain <CODE>` or `adesh --explain list` as the source of truth.
- `E0308` — type mismatch (check `: ReturnType` vs `-> ReturnType` for `extern "C"`).
- `E0382` / `MEM-E001` — use after move.
- `E0499` / `E0502` / `E0505` / `E0597` — borrow conflicts (remember: no `&mut` keyword; exclusivity is auto-inferred).
- `AD0001` lexer · `AD0002` parser (check for disallowed `trait`/`impl`/`mut`, `<T: Ord>` bounds, or `..=` instead of `...`) · `AD0003` `await` outside `async` · `AD0004` embedded heap alloc forbidden · `AD0005` corrupt ADOB · `AD0006` relocation error · `AD0007` runtime trap.
- `LNK001–LNK017` — linker symbol, arch, format, relocation, section, entry, W^X, or I/O errors.
- `WASM-ASYNC-E001` / `WASM-NET-E001` — unsupported async/networking on WASM targets.
