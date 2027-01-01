# Adesh Studio architecture

Status: design baseline updated alongside implemented v1 desktop app (`studio-core`,
`studio-toolchain`, `apps/desktop`). See [README.md](README.md) and
[docs/IPC_CONTRACT.md](docs/IPC_CONTRACT.md) for the exact implemented surface.
Initial audit date: 2026-12-30. Toolchain source baseline:
`7c79f5b00d3fe00a38c71c0cdbbd161e68318cc3`.

Read [AUDIT.md](AUDIT.md) and [FEATURE_MATRIX.md](FEATURE_MATRIX.md) before treating
any toolchain feature as available. Those documents distinguish source inspection,
local execution and work still needed. This design does not certify the compiler.

## 1. Product and ownership boundaries

Adesh Studio is a standalone, Rust-first desktop product inside `adesh-studio/`.
The parent repository ignores that entire directory at the owner's request.
It is not a member of the parent Cargo or JavaScript workspaces. When implementation
begins, its root manifest will declare its own `[workspace]`, lockfile and target
directory. A future independent repository/export must include the ignored files;
ordinary parent commits and CI will not contain or test them.

The compiler owns parsing, types, ownership, lowering, code generation, runtime and
linking. ALS owns language intelligence. Studio owns document and workspace state,
presentation, process supervision, capability negotiation and permission checks.
Do not link `adeshlang`, Cranelift, Wasmtime, LLVM, ALS or the linker into the core
desktop executable. Use installed toolchain executables as supervised children.

Initial scope is single-root workspaces, text editing, actual ALS interaction and
interpreter execution. Multi-root workspaces and the rest of the product follow
the phase gates in [ROADMAP.md](ROADMAP.md). No non-working feature gets an active
button. A disabled capability may explain exactly why it is unavailable.

## 2. Process topology

```text
Svelte 5 + CodeMirror 6 in system WebView
  | restricted typed Tauri IPC and bounded event channels
Tauri 2 Rust host
  + workspace/document service -> granted workspace files
  + storage worker            -> user-local SQLite + recovery journal
  + configuration service     -> user TOML + untrusted project TOML
  + tool discovery            -> approved executable identities
  + language supervisor       -> installed ALS, LSP stdio
  + process supervisor        -> installed adesh/adl, argv, pipes
  + lazy terminal service     -> PTY shell (Phase 5)
  + lazy Git service          -> installed git (Phase 6)
  + optional module broker    -> separate extension hosts (Phase 9+)
                                  + optional embedded host/tools
```

No background server, network listener, collector or terminal starts merely
because a window opens. One ALS session per trusted root is the initial policy.
Shared files in two editor groups share one document and ALS version stream.
Core services remain usable when ALS, Git or the compiler is missing.

## 3. Directory structure and extraction policy

The complete **Phase 0 on-disk structure** is:

```text
adesh-studio/
  README.md
  ARCHITECTURE.md
  AUDIT.md
  TECH_STACK.md
  FEATURE_MATRIX.md
  ROADMAP.md
  CONTRIBUTING.md
  SECURITY.md
  docs/
    IPC_CONTRACT.md
    STORAGE.md
    PERFORMANCE.md
```

The following is the **planned implementation structure**, not directories or
crates created by Phase 0. Add each directory only with working content:

```text
adesh-studio/
  Cargo.toml, Cargo.lock, rust-toolchain.toml
  package.json, package-lock.json
  apps/desktop/
    package.json, vite.config.ts, svelte.config.js, tsconfig.json
    src/
      app/                 # shell, command registry, accessible panel layout
      editor/              # CodeMirror views, documents, tabs, splits
      features/            # explorer, language, run, settings; lazy later panels
      ipc/                 # typed client, generated contracts, event routing
      styles/              # theme variables, typography and density
    src-tauri/
      Cargo.toml, build.rs, tauri.conf.json
      capabilities/        # permissions for the single local app window
      permissions/         # explicit allow rules for custom commands
      src/                 # composition root, IPC handlers, native dialogs
  crates/
    studio-core/src/
      contracts/           # Tauri-independent DTOs, IDs, errors, versions
      security/            # root grants, trust, executable and operation policy
      workspace/           # enumeration, document identities, safe saves
      config/              # TOML loading, validation and precedence
      storage/             # SQLite worker, migrations, crash recovery
    studio-toolchain/src/
      discovery/           # provenance and capability profiles
      process/             # child lifetime, cancellation, bounded streams
      language/            # LSP client, pending requests, document sync
      adesh/               # verified argv builders and output adapters
  resources/
    icons/, themes/, templates/
  tests/
    contracts/, workspace/, language/, cli/, desktop/
    fixtures/              # tiny non-secret projects and fake process peers
  benchmarks/
    startup/, memory/, workspace/, dependencies/
  docs/
    decisions/             # new ADRs only when decisions need revision
  .github/workflows/       # becomes effective in an independent repository
```

Initially use two functional library crates, not a crate for every conceptual
service. `studio-core` must not depend on Tauri or toolchain binaries.
`studio-toolchain` depends on `studio-core`, never the reverse. Only the desktop
composition root depends on both and Tauri. Frontend modules depend on typed IPC,
not native paths or shell plugins.

Extract `studio-terminal`, `studio-git`, `studio-debug`, `studio-profiles`,
`studio-plugin-api` and `studio-embedded-api` only when their phases ship real
implementations. Later module packages belong under `modules/embedded/`,
`modules/systems/` and `extensions/`, each with a tested manifest and lifecycle.
No empty crates, duplicate `studio-language` wrappers or speculative daemons.

## 4. Module interfaces

These are interface specifications, not compiled Rust APIs yet. All blocking
filesystem, PTY and SQLite work runs off the UI/runtime reactor threads.

| Service | Operations and result ownership | Invariants |
|---|---|---|
| WorkspaceService | grant/open root; paged list; open/create/rename/move/trash file; close root | Opaque workspace/document IDs; validate every path at use time |
| DocumentService | snapshot; apply versioned changes; save(expected disk fingerprint); recover | One authoritative UTF-8 document per identity; ordered edits; stale writes fail |
| ConfigService | read effective config; validate; write user/project scope | Workspace config cannot grant trust, replace executables or enable execution |
| StorageService | migrate; persist layout/recovery/history; transactional reads/writes | Single owner worker, bounded queue; secret-free history |
| DiscoveryService | approved candidates; CLI probe; initialize ALS; capability report | No workspace/PATH current-directory executable auto-launch |
| ProcessSupervisor | start(typed plan); subscribe; cancel(job ID); await exit | Registered program identities; bounded output; reap process tree |
| LanguageSession | initialize; open/change/close; typed requests; shutdown/restart | Capability negotiation, URI validation, versions and stale-response suppression |
| AdeshAdapter | create plan(action, profile, document); interpret known output schema | Never generic shell strings or undocumented backend aliases |
| TerminalService, later | open(profile); write(session, bytes); resize; close | Explicit terminal grant; writes only to an owned PTY, never arbitrary shell IPC |
| GitService, later | status/diff/history; reviewed mutations | NUL-safe paths; known argv; hooks and remote changes require consent |
| ArtifactProvider, later | list actual artifacts; read bounded text/tree metadata | Provenance, compiler version, source snapshot and stage attached |
| DebugSession | capabilities; DAP lifecycle/requests/events | No debug action without a real adapter and stop/step semantics |
| EmbeddedAdapter, later | discover; plan build/flash/debug; run approved plan | External host; board-specific permissions and hardware identity |

Contract outline:

```text
ToolIdentity = {tool_id, absolute_executable, provenance, fingerprint, version?}
Capability = {name, state: available|unavailable|experimental|unknown,
              evidence, reason?, tool_id}
ProcessPlan = {approved_tool_id, action_kind, argv[], granted_cwd,
               scoped_env, output_policy, cancellation_policy}
JobResult = {job_id, exit_code?, signal?, cancelled, timed_out,
             wall_duration_ms, compiler_duration_ms?, execution_duration_ms?}
Artifact = {artifact_id, kind, schema?, tool_identity, backend, source_versions,
            created_at, truncated, size_bytes, storage_handle}
```

Raw durations measured by Studio are process wall times. Compilation and execution
times are separate only if the compiler/observatory actually reports them.

## 5. Document model and editor experience

CodeMirror owns rendering, selections, undo/redo and normal interactive editing.
Rust maintains the authoritative recovery/save snapshot through ordered,
versioned changes. The UI shows pending synchronization; close/save/run waits for
the acknowledged version. Reject gaps and resynchronize from a bounded snapshot.
Use UTF-16 offsets at the JS/IPC boundary, UTF-8 storage internally, and tested
conversions for surrogate pairs, combining characters, CRLF and non-Latin text.

Preserve original BOM/newline convention on save. Reject or open non-UTF-8 files
read-only initially; do not corrupt them by lossy decoding. `.adob` is binary,
not an editable source buffer. Offer a byte-safe read-only summary until the
real inspector ships. `.adl` uses ALS's manifest features, not a second parser.

Tabs reference documents; groups reference tab IDs and selection/scroll state.
Horizontal and vertical splits form a persisted layout tree. Close checks dirty
state and prompts save/discard/cancel. Recovery snapshots are local, durable and
versioned; they never replace externally changed files without a merge decision.
Use same-directory atomic replacement with conflict detection, preserve file
permissions, and test Windows sharing violations. Do not promise perfect
race-free portable saves before handle-based path tests pass.

Enumerate the explorer lazily with pagination. Ignore generated paths, symlink
loops and binaries in search; preserve an explicit include-ignored option.
Use cancellable bounded search workers and a maintained ignore-aware traversal
library rather than inventing `.gitignore` semantics. A workspace watcher comes
in Phase 2, is root-scoped, debounced and resynchronizes after event overflow.
No full-tree read or JSON transfer on each keystroke.

## 6. ALS client design

1. Discover explicit user-configured ALS, an approved CLI sibling, installation
   home/bin, then PATH candidates excluding workspace-writable/current-directory
   entries. Display the selected executable and provenance. Environment overrides
   are suggestions, not implicit grants.
2. Launch only after workspace trust. Use stdio `Content-Length` framing; cap
   headers, payloads, pending requests and stderr. Do not run `als --version`:
   current main has no version argument parser. Version comes from
   `initialize.result.serverInfo`; missing version means unknown.
3. Advertise only implemented client features, UTF-16 position support and a
   root URI encoded by a URI library. Send `initialized` after initialize.
4. Negotiate `textDocumentSync`: current ALS is FULL, so send complete text.
   Sending ranged changes today would replace the document with a fragment.
   Support incremental mode in the client only when a future server advertises
   and passes incremental-sync tests. True incremental ALS remains upstream work.
5. Route diagnostics by URI/version. Correlate requests by ID, document version,
   session generation and cancellation token. Timeout interactive queries; ignore
   late results. Current ALS ignores `$/cancelRequest`; local cancellation cannot
   be represented as proof that server computation stopped.
6. Route completion/resolve, hover, signature, navigation, symbols, formatting,
   rename, code actions and semantic tokens through typed allowlisted operations.
   Validate WorkspaceEdit roots/versions, preview multi-file changes and apply
   transactionally with rollback/recovery. Never execute arbitrary LSP commands.
7. State machine: stopped -> starting -> initializing -> ready -> stopping;
   failures enter failed/backoff. Initial policy: initialize 10 s, interactive
   queries 5 s, shutdown 2 s, three restarts per rolling minute with capped
   backoff. These are configurable operational defaults, not measured promises.
   Crash restarts reopen current snapshots. Generation IDs reject old events.
8. Send shutdown, then exit; close stdin; await; terminate then kill/reap the
   owned tree if needed. The installed ALS timed out in the Phase 0 audit.
   Source contains a relevant transport-drop fix, not yet validated here.

No synthetic completions, diagnostics or symbols appear as compiler intelligence.
A lexical highlighter is explicitly non-semantic. ALS optional capabilities
(hierarchies, hints, folding and links) are enabled only after negotiation.

## 7. CLI and task integration

Discovery records executable identity plus help/capability evidence, not just
`0.4.0`: installed builds with the same version can differ. `--help` is not proof
that a command works. Store tested adapter profiles and classify unknown output
as raw output, never a successful structured result.

Initial Run is `adesh run --interpreter <saved absolute file>`, with trusted root
as cwd. It requires saved, acknowledged text. Build/check/fmt/test profiles follow
in Phase 4. Do not auto-run on open/save. Source directives can override selected
backends in the current CLI; surface that limitation rather than claiming the
selected backend definitely ran. Reliable backend attestation requires compiler
output identifying the effective backend, not a second directive parser.

Show separate Interpreter, Cranelift Native JIT, Adesh Native JIT and AOT options
after verification. WASM is a capability-gated profile with explicit ABI/host.
Never reuse the TUI's eleven-backend list. Keep run and build settings separate.
Use `-O0` for development build profiles instead of the toolchain's optimized
default. No compiler safety checks are disabled.

Tasks in `.adesh-studio/tasks.toml` define executable/profile references, argv,
relative cwd and named environment settings. Config is data, never auto-executed.
Rust resolves and reviews an executable/argv plan on first use and after changes.
Scripts require an explicit shell-task grant; ordinary actions use direct spawn.
Job cancellation covers descendants (Windows Job Objects; Unix process groups),
both output pipes, terminal ownership and application exit.

## 8. Compiler Engineering workspace

Reuse real dump/inspection facilities. Current AST/HIR/LIR/CFG/VIR output is text
and some dump routes execute the source afterwards. Therefore do not invoke
`adesh run --dump-*` as a read-only inspector. Stage 7 first needs a compiler-owned
non-executing artifact-export path or a verified existing equivalent. Propose a
versioned export only upstream and under native validation rules, not as a second
compiler embedded in Studio. MIR and Machine IR are distinct; label them precisely.

Text panes can render actual output once invocation is safe. AST trees, CFG graphs,
ownership diagrams, stage comparisons and source links require structured node IDs,
edges, spans and provenance from the compiler. Do not reverse-engineer Rust Debug
strings into authoritative semantic graphs. Compare snapshots from the same
source/backend/options and label missing stages as missing.

ADOB CLI supports textual header, symbols, sections, relocations and validation.
Start with that output. For rich views, prefer a versioned upstream JSON adapter
around the existing reader. A later isolated inspector can reuse the small
`adesh-object` reader, but is not a reason to pull compiler code into the core.
Native executable metadata and assembly views use verified CLI artifacts; no
claimed disassembly where only Machine IR or assembly-emitter text is available.

Timeline bars come from actual ARO compiler/linker events. No evenly spaced
illustrative stages masquerading as measured timings.

## 9. Debugging and Observatory

`studio-toolchain/src/debug.rs` is a client of `adesh debug-adapter`, which speaks
the Debug Adapter Protocol over standard input and output and runs the program on
the interpreter. The adapter and the program are one process group, which Studio
ends together. A debugged program is a job like a run: its output and its end are
the same events, but it has no time limit, because it can wait at a breakpoint.
A terminal Run is never Debug.

Debugging of compiled code is not available. Its prerequisites: instruction/source maps in emitted binaries, usable
DWARF/CodeView variable scopes/locations, stack unwinding verified in a debugger,
breakpoint mapping, stop/continue/step control, expression evaluation safety and
crash/exception events. Native debugging can evaluate external adapters only after symbol interoperability
is proven. JIT code needs registration/lifetime support. See the roadmap gates.

ARO has real protocol types, SQLite history, named-pipe/Unix-socket transport and
JSON CLI exports. Integrate lazily, read-only by default, using version-checked CLI
JSON or an optional broker. Do not create a capture lease or collector without
the user enabling capture. Keep Studio metadata separate from ARO's database.
Absence of samples is "unavailable", not zero CPU or zero memory. Historical
comparisons require matching source, backend, target, tool version and options.

## 10. Plugins and Embedded Studio

First-party manifests and static themes/snippets can arrive before executable
extensions. Manifest fields: ID, publisher, version, Studio API semver range,
entry kind, entry digest, declared commands/settings and required capabilities.
Lifecycle: discovered -> validated -> awaiting permission -> installed ->
enabled -> starting -> running -> stopped/failed -> disabled/uninstalled.
Use staged installs and atomic activation with last-known-good rollback.

Never load third-party native libraries or evaluate extension JS in the
privileged application webview/core. Evaluate a separate WASM/WASI worker host
with fuel, memory, wall-time, filesystem and brokered network limits in Phase 9.
The host/runtime is an optional component, not a core Wasmtime dependency.
First-party status is provenance, not permission to bypass checks. Offline/local
installation comes first; signed updates and explicit user approval come later.

Embedded is an independently installable module and host process, with no core
dependency on serial/USB crates, board databases, SDKs or flashing tools.
Its versioned adapter API carries BoardDescriptor, TargetCapabilities,
ToolRequirement, FirmwareArtifact, FlashPlan, SerialSession and ProbeSession.
FirmwareArtifact must name chip, board, architecture, memory layout, image format
and verification method. FlashPlan binds a specific selected device to a reviewed
artifact and destructive-write consent. Serial and flashing cannot own a port
simultaneously; cancellation must release ownership and describe partial writes.

Evaluate esptool for ESP32/ESP32-S3, probe-rs for supported ARM/RISC-V debug probes,
OpenOCD for appropriate JTAG targets, avrdude only for AVR, and PlatformIO as an
external project adapter. None is bundled or installed by opening a workspace.
Tool downloads are explicit, version-pinned and integrity-verified. SDKs and
external Rust/C/C++ builds remain external projects, not Adesh firmware claims.
ESP32 Xtensa, RV32 and Cortex-M Adesh support is blocked/partial in the audited
code; target descriptors and desktop binaries do not establish firmware support.

## 11. UI and accessibility specification

Dark-first and light themes use CSS variables for surfaces, text, focus,
selection, diagnostics and semantic token roles. Start with system UI fonts and
user-selectable editor fonts; no font download at startup. Restrained accent,
no ornamental animation. Respect reduced motion, scale and high contrast.

Activity bar -> explorer/sidebar -> shared-document tabs/groups -> CodeMirror;
bottom panel hosts Problems, Output, later Terminal/Debug/Profiler. A status bar
shows project, file encoding/newlines, effective tool state and real task state.
Command palette and settings expose only implemented actions. Every control has
a label, visible keyboard focus and keyboard equivalent. Resizers are keyboard
operable and labelled; focus returns correctly after dialogs/palette close.
Verify editor/terminal keyboard escape routes and screen-reader announcements.

General is the default workspace. Compiler Engineering lazy-loads artifact views.
Embedded appears only when its module is installed/enabled. Persist panel size,
position, visibility and group layout; offer reset layout. No hidden services
remain active just because a panel was opened once.

## 12. Accepted decisions and deferred proof

- Tauri 2, Svelte 5 and CodeMirror 6; no Electron, Chromium bundle or second editor.
- SeaORM entities and Rust-defined SeaORM migrations, with no handwritten SQL.
  A dedicated worker owns one SQLite connection through the ORM's SQLx driver;
  SQLx is used directly only for typed connection configuration. No rusqlite or
  parallel query layer. SQLite build strategy is in TECH_STACK.md.
- Tokio subprocess/I/O; no Tower-LSP replacement for ALS. Add Tower only for a
  demonstrated middleware need.
- PTY plus a terminal renderer in Phase 5, distinct from text output.
- Installed Git CLI initially; no libgit2 bundle.
- Installed compiler/ALS; no automatic installation or repair.
- Independent optional modules, not core feature flags that still bundle SDKs.
- Debug local validation only. Release certification and optimized distribution
  measurements are pending a separately authorized build.
- All performance goals are unproven until measured on a launched application.

Detailed schemas: [IPC](docs/IPC_CONTRACT.md), [storage](docs/STORAGE.md),
[performance](docs/PERFORMANCE.md), [security](SECURITY.md).
