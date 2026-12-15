# Ownership Diagnostics (MEM-E)

Registered in `src/diagnostics/registry.rs`. Explain via:

```
adesh --explain MEM-E001
adesh --explain list
```

| Code | Title |
|------|-------|
| MEM-E001 | Use of moved value |
| MEM-E002 | Invalid ownership transfer |
| MEM-E003 | Reference outlives its region |
| MEM-E004 | Resource already released |
| MEM-E005 | Shared ownership cycle detected |
| MEM-E006 | Invalid arena reset |
| MEM-E007 | Potential retained allocation |

Existing Rust-compatible codes (E0382, etc.) remain. MEM-E is the memory-engineering namespace.

## Status

- Registry + explain: **implemented**
- Full compiler emission of MEM-E for every ownership failure: **partial** (many paths still emit legacy messages / E-codes)
- Tests: `tests/memory/ownership.rs` registry presence
