# Compatibility

ADI targets the current repository implementation, not historical snapshots.

Known current boundaries, as documented in Phase 29 materials:

- Interpreter, NJIT, and AOT are the primary native execution engines.
- WASM support exists, with documented gaps for some async/channel/`try`/`catch` features.
- Release certification is a separate process from debug development builds.

When a feature is experimental, say so. Cite `docs/phase-29/` and `src/` rather than inventing status.
