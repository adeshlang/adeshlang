# Persistence and recovery

Status: implemented via **SeaORM entities and Rust-defined migrations**.
There is no application SQL file, raw SQL query path, or rusqlite dependency.

## Ownership and locations

User-local app data contains `studio.sqlite3` and WAL/SHM sidecars under the
platform application-data directory. Configuration is `settings.toml` in the
user configuration directory. Portable mode is deferred.

`studio-core/src/storage.rs` exposes a bounded synchronous service backed by one
dedicated worker thread. That worker owns a Tokio runtime and a one-connection
SeaORM SQLite pool. Desktop callers must dispatch this synchronous service from
a blocking task, not the WebView thread or async reactor.

SeaORM is the only query layer. Its underlying SQLx driver is referenced only
for typed connection settings: foreign keys enabled, WAL, synchronous FULL, and
a three-second busy timeout. SQL statement logging is disabled, including bound
values. No source text, private paths, or database errors are sent to telemetry.
Database errors returned to the frontend are sanitized.

All records are inserted, queried, updated and deleted using entities and typed
filters. Schema changes use SeaORM Migration's Rust schema builder. Migration
installation, the supported-version gate, and schema updates run in a single
SQLite transaction. An unknown applied migration is refused, not reset.
Downgrades are explicitly refused because they could destroy recovery data.

## Current entities

| Entity | Key and contents |
|---|---|
| `workspaces` | Opaque ID; unique canonical root; display name; last-opened time; nullable `trust_decision` |
| `documents` | Opaque ID; workspace/path unique key; UTF-8 encoding/newlines; saved version/fingerprint |
| `recovery_snapshots` | Document/version composite key; saved-base fingerprint; UTF-8 bytes and length; timestamp |
| `build_runs` | Opaque ID; workspace FK; document path; run mode; exit code/cancelled/timed_out; wall duration; timestamp (retained up to 200 rows per workspace) |
| `seaql_migrations` | Framework-managed applied migration names and timestamps |

Entity definitions are in `crates/studio-core/src/entities.rs`. Migrations are in
`crates/studio-core/src/migration.rs` (`m20260801_000001_initial`,
`m20261231_000002_workspace_trust`, `m20261231_000003_build_runs`). They include cascading foreign keys and
encoding, newline, nonnegative version/size constraints.
Source buffers are bounded to 2 MiB and checked before ORM insertion. Text IDs
are host-generated. Path strings are data, never filesystem authority.

Workspace trust is persisted per workspace via `trust_decision` in `workspaces`
(added by migration `m20261231_000002_workspace_trust`), never read from project
TOML files or untrusted workspace metadata.

Future consumers will add layout, recent-file and run-history entities through
new Rust migrations. Those tables are not created speculatively. Layout restore,
run-history retention, migration backup/export, and multi-window ownership are
not implemented yet. Do not equate this slice with the complete persistence
roadmap.

## Save and crash-recovery protocol

1. Rust serializes changes for each document. The buffer version is monotonic.
   Commit the bounded recovery snapshot before acknowledging synchronization.
   Frontend batching must display pending recovery until acknowledged; not every
   keystroke is immediately durable.
2. Keep the latest two acknowledged dirty versions and their saved-base
   fingerprints. Pruning and insertion share a transaction. The 64 MiB global
   recovery quota counts **both** retained versions of the edited document.
   A rejected write leaves the previous snapshots intact.
3. Save checks the current on-disk fingerprint through the granted workspace.
   An external change is a conflict, not permission to overwrite it.
4. Write a new sibling temporary file, preserve permissions, flush it and replace
   the original. The actual platform replacement behavior requires tests; do not
   claim cross-platform atomicity from a successful Rust type check.
5. After replacement succeeds, transactionally update saved version/fingerprint
   and remove snapshots only through that version. Later snapshots survive.
   If metadata fails after disk save, recovery must remain available.
6. Opening a document offers recovered text separately; it never automatically
   overwrites the on-disk file. The user chooses restore or discard.
7. Workspace removal must be denied while unresolved recovery exists unless
   explicitly discarded. Cascading foreign keys are not a close-workspace UI.

External rename/delete, case-only rename, Windows sharing failures and races
between a final fingerprint check and replacement need platform coverage. Do not
present the initial save path as a collaborative filesystem transaction.

## Privacy and configuration

Recovery source and recent paths are private user data. Database files inherit
per-user directory permissions. SQLite is not encrypted; OS account/full-disk
protection is the boundary. Do not promise secure erasure on SSD/WAL.
No durable terminal history or source-content analytics.

Project configuration, when implemented, is declarative TOML. It must not grant
trust, choose arbitrary executables, or approve network access. OS credential
storage holds secrets; configuration stores references only.

## Validation

Core tests exercise fresh and repeated migrations, refusal of unknown migrations
without deleting recovery, Unicode round trips, stable workspace IDs, typed
query parameters, foreign keys, quota rollback, two-snapshot pruning, partial
save retention, and reopening through the workspace service.

Tests for interrupted OS writes, full/read-only disk, database contention,
multiple app windows, forced app termination and actual desktop recovery remain
required before those behaviors can be certified. Test execution results are
reported separately; this list is not itself evidence that a check passed.
