# Technology and size decisions

Status: initial implementation in progress; debug validation and lockfiles are
being established. Phase 0 size/performance goals are not measured guarantees.

## Selected stack

| Layer | Selection | Rationale / feature discipline |
|---|---|---|
| Host | Tauri 2, Rust stable (initial pin 1.100.1) | System WebView, small Rust composition root; match existing compiler development pin without compiler linkage |
| Async/processes | Tokio | Enable only runtime, macros, sync, process, time, io-util needed by implementation; no `full` |
| Protocol/config | Serde, serde_json, toml | Versioned DTOs and human-edited settings; reject unknown privileged fields |
| Logging | tracing + minimal subscriber | Local redacted diagnostics; no remote telemetry exporter |
| Persistence | SeaORM + SeaORM Migration | Typed entities and Rust-defined migrations; SQLite; dedicated worker and one-connection pool |
| Frontend | Svelte 5, TypeScript, Vite | Small component/runtime surface; no React compatibility layer |
| Editor | CodeMirror 6 | One editor engine; individually selected state/view/language/commands/search/autocomplete/lint modules |
| Accessibility | Native HTML first, small Svelte primitives when required | Validate Svelte 5 compatibility, keyboard and screen-reader behavior; no large component suite |
| Native dialogs | Tauri dialog integration, Rust-managed grants | Picker paths become explicit grants, not frontend-controlled global filesystem access |
| Paths/URIs | Maintained URI + file-URI/path libraries | Windows drives/UNC, escaping and UTF-16/UTF-8 tests |
| Files/search | std filesystem + ignore-aware traversal, root-scoped watcher | Add ignore/notify only when Phase 2 implements and measures them |
| ALS | Installed ALS, lsp-types 0.97 initially | Studio is a client; no Tower-LSP server and no compiler dependency |
| Terminal, Phase 5 | portable-pty + lazy `@xterm/xterm` and fit addon | PTY is transport, xterm is terminal rendering; neither replaces CodeMirror |
| Git, Phase 6 | System Git CLI | No bundled libgit2, preserve installed auth tooling with explicit operation consent |
| Binary inspector, Phase 7 | Existing CLI; optional isolated adesh-object consumer | Object crate currently has no dependencies; do not import the compiler |
| Extensions, Phase 9 | Manifest/data extensions, optional sandbox worker | WASM/WASI engine chosen after a separate footprint/security evaluation |
| Embedded, Phase 10 | Separate module host and installed external tools | No serial/USB/SDK/flashing code in the core dependency closure |

Tower is not required for initial local IPC/LSP framing. Introduce middleware only
for a concrete measured/maintainability need, not because it appears in a stack
list. SeaORM is the only database query layer. Its SQLx SQLite driver supplies
connection configuration, not a second application query API. Do not add
rusqlite, raw SQL statements, or handwritten SQL migration files.

## SQLite distribution trade-off

SeaORM uses the SQLx SQLite backend, with its bundled SQLite build, for
reproducible behavior. It compiles SQLite, not a database daemon. Record its
actual incremental size once built. Use one bundled SQLite version in the
process; do not pull in ARO's database engine in parallel.

Evaluate system SQLite as a later platform packaging option only if its version,
ABI, security-update policy and performance are proven by CI. Do not drop WAL,
transactions or durable recovery merely to save bytes. OS-provided WebView/runtime
libraries and SQLite are separate decisions.

## Existing repository evidence

Measured root Cargo.lock: 671 package entries / 169,220 bytes. Root manifest has
92 distinct direct dependency names (normal plus target sections); ALS has 10,
TUI 11 and adesh-object zero. These are source graph counts, not a bloat report.
The existing debug CLI is 78.11 MiB, adl 66.99 MiB and installed ALS 4.64 MiB.
Profiles and source provenance differ; no valid size delta can be computed
between them.

The compiler brings Cranelift, Wasmtime, cryptography, compression, networking,
optional monitoring and AI code. Keep it external rather than enabling a subset
of an enormous inherited workspace and hoping the linker removes everything.
ARO already demonstrates an independent Tauri 2 application, but its React/
Recharts/shell-plugin stack is not the proposed Studio frontend.

Initial Studio dependency resolution has started. Cargo.lock and package-lock.json
record actual versions. Transitive counts, native link size, JS compressed size,
advisory review and license report remain pending. Never invent measurements.

## Packaging cost model

| Component | Core policy | Cost attribution |
|---|---|---|
| Rust host and embedded frontend assets | Included | Measure native executable and uncompressed/frontend gzip bytes separately |
| WebView2 on Windows | Shared system Evergreen runtime | Report prerequisite download separately; cannot guarantee a 20-40 MB first install |
| WebKitGTK on Linux | Platform packages | Document distro/version and first-install dependencies |
| WKWebView on macOS | System framework | Report app bundle and signed/notarized installer sizes separately |
| adesh / ALS / runtime archives | User-installed toolchain | Excluded from core size claim; disclose complete usable-install footprint |
| PTY renderer | Lazy frontend chunk, native PTY added at Phase 5 | No shell spawned at startup; report size delta |
| Debug adapters / sandbox runtime | Optional downloads | Separate component sizes, permissions and lifecycle |
| ESP-IDF/Rust SDK/OpenOCD/etc. | On demand, never core | Often much larger than IDE; report per-target installed/cache bytes |

Targets are Windows x64, Linux x64 and both macOS architectures first.
Windows ARM64/Linux ARM64 require native dependency/WebView/PTY verification;
cross-compiling a binary is not installation or execution certification.

## Engineering goals, not published guarantees

Core installer 20-40 MB where packaging allows; idle memory below 150 MB;
startup below two seconds on representative modern hardware. MB uses decimal
bytes; artifact inventories above use MiB explicitly. State whether ALS/compiler/
WebView helper processes are included in every memory report.

Do not use debug binary size as a release prediction. Local builds/tests remain
debug-only. Future release work may evaluate frontend production bundling, LTO,
symbol stripping and dependency feature reductions after explicit authorization.
No release build, Cargo profile change or optimized certification is part of
Phase 0. Measurement procedure: [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

## Dependency acceptance checklist

Before adding a dependency: concrete consumer and tests; exact feature list;
MSRV and all-platform compatibility; upstream license/provenance; lockfile and
advisory review; baseline versus after size/startup/memory; removal alternative;
no hidden services/network/privilege escalation. Do not vendor fonts, language
servers or toolchains merely to make first launch look complete.
