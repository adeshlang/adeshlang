# Phase 28 Resource Management

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Current socket ownership behavior

The interpreter's TCP and UDP values wrap OS sockets in `Arc<Mutex<Option<Socket>>>`. Methods stored on the language object capture shared references to that state. Cloning the language value therefore keeps the socket alive, and dropping the final value or retained method closure drops the Rust socket and closes its OS resource. Calling `close()` takes the socket from the option, making later operations fail as closed; repeated close is idempotent.

TCP stream lookup by numeric ID is used by TLS and stream-clone helpers. The global TCP index now stores `Weak` entries, so the index does not become an owner. Registration prunes expired entries. Lookup upgrades the weak entry, releases the registry lock, then locks the stream state. The temporary strong `Arc` protects the state during lookup, while dropping the registry lock before taking the stream mutex avoids lock inversion with close. TCP and UDP now draw IDs from one checked monotonic counter; exhaustion fails closed instead of wrapping and reviving an old ID. The legacy public `allocate_socket_id()` returns zero on exhaustion, while resource creation uses the checked internal API and returns a resource-limit error. The TLS boundary also requires the object's runtime type tag to be exactly `TcpStream`; a numeric ID alone is not accepted as proof of resource type.

TCP listener and UDP registries were removed because repository search found no lookup consumer; their values already capture the owning socket state. Those maps had been adding an extra strong owner that kept sockets open after all language values were dropped. Explicit close remains supported.

## Scope and limits

- This change covers the interpreter TCP, TCP listener and UDP wrappers, plus the TLS bridge that resolves TCP streams by ID.
- `Value::Object` and its method closures use explicit Rust `Arc` sharing internally. The last retained object or method closure owns the cleanup point. This is not language-wide automatic cycle collection.
- Native AOT/FFI file descriptors, process handles, other socket wrappers, and asynchronous tasks still require separate ownership audits.
- TCP/UDP open and close paths emit `--trace-resources` socket events when tracing is enabled. They do not yet contribute per-type counters to the memory report beyond the resource-trace ring.
- Numeric socket IDs remain runtime-local identifiers, not serialized stable handles. Socket ID allocation is fail-closed on exhaustion.

## Process-table audit findings

`crates/adesh-runtime/src/sys_io.rs` keeps the low-level `sys_spawn`/`sys_wait` ABI keyed by OS PID. High-level `processSpawn` now allocates a monotonic opaque `u64` handle and returns it separately from the `pid` field. High-level wait, timeout, kill and stream operations resolve through a dedicated table keyed by that handle, so an OS PID reused by a later process cannot revive an old high-level handle. The handle counter refuses to wrap; if exhaustion occurs after a child was spawned, registration makes a best-effort kill and wait rather than orphaning it.

`processWait` removes the high-level handle and reaps the child. If waiting returns an error, it restores the table entry so the caller can retry. `processWaitTimeout` removes it only after observing completion; a timeout leaves it available for later operations. `processKill` kills but deliberately leaves the handle available so the caller can still wait and reap. Dropping a language `ChildProcess` wrapper alone still does not release the table entry or terminate the process; explicit wait remains required. The low-level PID ABI remains subject to ordinary OS PID reuse and is documented as a syscall-style interface, not a stable language resource handle. Unit tests cover overflow retirement, stale-handle rejection after wait, and a platform-specific child spawn/wait ABI roundtrip.

High-level process creation also cleans up transactionally if the result object cannot be allocated or either required field cannot be stored: it removes the process-table entry and attempts to kill and reap the child before returning failure.

### Abandoned wrapper cleanup

`processRelease(handle)` (native ABI and interpreter builtin) removes the managed-table entry and best-effort kills/reaps a still-running child. It is idempotent for already-waited or unknown handles. Spawn also returns an opaque `__owner` token; `Process.adesh` retains it on `ProcessHandle`/`ChildProcess` so dropping the last language reference releases the table entry via `ProcessOwnerGuard`. Prefer `wait()` when the exit status is required; use `release()`/`close()` when abandoning a wrapper explicitly.

`shutdown_managed_io_resources()` reaps remaining managed processes and clears remaining FD table entries for orderly teardown/tests. It is not a substitute for language-level deterministic destruction.

Interpreter process-handle allocation now fails closed on overflow instead of wrapping. Native FD allocation (`sys_open` / `sys_socket`) likewise refuses wrap; exhaustion returns `-1`.

The file descriptor table is a global owning table keyed by monotonically allocated integers. `sys_close` / `fileRelease` remove an entry, while an in-flight read/write can retain an `Arc` lease until completion. `FileOwnerGuard` (and interpreter `fileOpen`’s `__owner` token) closes the FD when the last strong owner drops. Descriptor overflow is fail-closed; process-wide shutdown cleanup is available via `shutdown_managed_io_resources()`.

### Channels

Async MPMC/oneshot/broadcast channels emit `channel.open` / `channel.close` under `--trace-resources`. Close is traced exactly once (explicit close, last sender/receiver drop, or final shared-state drop for oneshot). Interpreter `channel` endpoints carry an `__owner` token that decrements the endpoint refcount and closes when the last sender or receiver is abandoned.

## Regression coverage

The TCP tests verify a live value can still be resolved and cloned, then becomes unavailable after the value is dropped; they also force socket-ID exhaustion and verify there is no wrap. TCP listener and UDP tests bind a local ephemeral port, drop the language value and verify the port can be rebound. TLS tests reject non-TCP objects and objects with missing type tags. These are local validation tests and do not access external networks.
