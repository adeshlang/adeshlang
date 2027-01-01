# Destructor / Unwind Panic Policy (Phase 28)

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Rule (all engines)

1. **Never unwind out of a destructor / `Drop` / cleanup pad into foreign frames.**
2. While running cleanup (defer bodies, RAII owners, tracked frees), catch panics,
   continue remaining cleanups in LIFO order, then resume the first panic if the
   thread is not already unwinding.
3. If a second exception is thrown from cleanup during an active unwind
   (language `throw` inside defer while already unwinding), abort with the
   established EH/SEH double-exception policy (Win64 SEH tests cover this).

## Where enforced

| Surface | Mechanism |
|---|---|
| `FileOwnerGuard` / `ProcessOwnerGuard` / `ObjectResourceOwner` / TCP owners | `catch_unwind` in `Drop` |
| `CancelTokenGuard` | `catch_unwind` in `Drop` |
| Bump / arena `run_drop_entries` | continue-after-panic, resume first |
| LIR/native defer emission | cooperative / DWARF / SEH cleanup pads; no panic across FFI |
| JIT `jit_drop_closure` | infallible capture release |

## Language defer

Defer bodies that `throw` during normal exit run as part of unwind planning.
Defer bodies that `throw` while already unwinding follow the engine EH abort
policy — they must not skip remaining RAII owners.
