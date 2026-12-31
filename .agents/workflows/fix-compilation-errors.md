# Workflow: Fix Compilation Errors

1. Run `adesh check <file>` (or `adesh test <file>`) to capture real compiler diagnostics.
2. Explain unfamiliar codes with `adesh --explain <CODE>`.
3. Check the most common AdeshLang traps first:
   - `:` vs `->` on function return types (`extern "C"` uses `->`)
   - `trait` / `impl` / `mut` / `&mut` (not valid surface syntax)
   - Generic bounds `<T: Ord>` (bare `<T>` only)
   - Inclusive range `..=` (use `...`)
   - Missing backticks on template interpolation `` `${expr}` ``
   - `await` outside `async fn` (`AD0003`)
4. Make the minimal fix and re-run `adesh check <file>` (plus `adesh run` / `adesh test` to verify behavior).
5. In repository development, use debug builds only (`cargo test` / `cargo build`).
