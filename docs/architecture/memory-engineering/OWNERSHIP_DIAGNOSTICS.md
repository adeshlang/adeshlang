# Ownership Diagnostics (MEM-E)

> Design record from the time this was built. For what works today, see [status](../../status.md).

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

Existing Rust-compatible codes (E0382, etc.) remain in the registry for
`--explain`. Primary compiler emission for ownership/move/lifetime/cycle
paths now uses the MEM-E namespace, with E-code aliases recorded in notes.

## Emission map (implemented)

| Path | Code |
|------|------|
| Use after move / borrow after move / moved in loop | MEM-E001 |
| Invalid transfer / borrow conflicts (HIR + unified safety) | MEM-E002 |
| Lifetime / region escape | MEM-E003 |
| Use after free / double free | MEM-E004 |
| Potential reference cycle leak | MEM-E005 |

## Status

- Registry + explain: **implemented**
- Compiler emission on primary ownership paths: **implemented**
- Every niche runtime/interpreter string path: **partial** (some still free-form)
- Tests: `tests/memory/ownership.rs` (registry + MEM-E001 emission)
