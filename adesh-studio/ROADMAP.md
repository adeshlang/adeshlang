# Implementation roadmap

Status: Phase 0 documents delivered; application phases not started.
Do not interpret a planned directory, interface or acceptance test as implemented.

## Rules for every phase

Each phase needs: debug compile, narrow Rust and frontend checks, relevant
integration/E2E tests, documentation, measured performance report with actual
values or an explicit blocked metric, and regression checks against earlier
workflows. No advancement on a broken foundation. Do not waive a blocked
requirement silently; record it and resolve the prerequisite or ask for an
explicit scope decision.

The audit's installed ALS completion/shutdown failures are open validation
blockers, not permission to fake results. Build/test current source before
deciding whether an upstream patch is needed. If compiler/runtime/linker changes
become necessary, do them as separate scoped work under the parent's native
quality SOP, not unreviewed changes inside Studio.

Local validation is debug-only. Future release packaging/optimization is a
separately requested build step. Do not change parent Cargo profiles/workspace.
Parent Git ignores Studio, so CI must be deliberately enabled in an independent
repository or explicitly included before it can verify this product.

## Phase 0: audit and architecture

Deliver repository audit, compatibility matrix, architecture, dependency/size
baseline, complete current/planned directory structures, module contracts, SQLite
schema, IPC/security design and this roadmap.

Evidence: CLI help/version probes, installed ALS initialize/diagnostics/hover,
empty completion result and shutdown timeout, source/binary drift, existing
dependency/artifact counts. SQL/document validation is recorded in the delivery
report. No app performance numbers or cross-platform execution claimed.

Gate: review architecture and concrete blockers before writing implementation.
No initial working app is claimed in this phase.

## Phase 1: native shell and contracts

- Independent Cargo/npm workspace, pinned stable Rust and lockfiles.
- Tauri 2 Rust host, Svelte 5/TypeScript/Vite, local assets, strict CSP.
- Implement minimal typed IPC, window-bound permissions, root-grant/trust model.
- Distinctive activity/sidebar/editor/bottom/status layout, light/dark variables,
  keyboard focus/palette and accessible native dialog interactions.
- Metadata storage worker/migrations and local redacted logs, initialized lazily.

Gate: app actually launches on Windows x64, native folder picker works, malformed/
unauthorized IPC denied, frontend reload/close clean. Rust unit + actual IPC
contract tests, frontend component/type checks. Show a short captured walkthrough.
Measure launch/idle/build/dependency footprint, label debug results.
Linux/macOS compile checks can begin when runners exist; launch certification
must wait for actual platform execution.

## Phase 2: workspace and editor foundation

- Open trusted/untrusted project, paged explorer, text opening, CodeMirror syntax,
  tabs, shared documents, groups and horizontal/vertical splits.
- Line numbers/folding/brackets/indent/multicursor, local find/replace/go-to-line,
  wrap/font settings, palette/shortcuts and recent items.
- File create/rename/move/trash, file drag/drop through root grants, watcher and
  external-change detection, bounded global search.
- Atomic/conflict-aware saves and acknowledged unsaved recovery.
- `.adesh` and `.adl` routes; `.adob` read-only binary detection, no text saves.
  Lazy Rust/C/C++/assembly/TOML/JSON/Markdown highlighting where packages exist.

Gate: open/edit/save/reopen exact bytes in a real project; Unicode/CRLF/BOM;
two groups editing one document; interrupted save, disk conflict, inaccessible
workspace, symlink/reparse escape, stale version, close/cancel and recovery after
forced termination. Frontend component + workspace/Rust integration tests and
actual UI interaction/capture. Measure large workspace/edit/save/recovery behavior.

## Phase 3: ALS client and language experience

- Approved ALS discovery, initialize version/capabilities and stdio framing.
- FULL synchronization for current server; client supports incremental mode only
  when negotiated/tested. Versioned diagnostics, completion/resolve/docs, hover,
  signatures, navigation/references, symbols/outline/breadcrumbs.
- Rename/actions/format through safe WorkspaceEdit previews; semantic tokens and
  optional hints/folding/links only if advertised.
- Timeouts, cancellation/stale replies, bounded backoff/restart, shutdown/kill/reap.
- Validate current-source ALS against existing stdio/protocol tests. Reproduce
  installed completion/shutdown failures and show behavior of selected executable.

Gate: test real ALS, not only fake peers; include ADL, URI spaces/drive/UNC,
surrogate pairs, multi-file edits and unrelated diagnostics. Fake peers additionally
exercise partial/malformed frames, crash, stderr flood, late/out-of-order results.
Measure first initialization, full-sync cost, query latency and restart cleanup.

**Open upstream requirement:** true incremental document sync is not implemented
in current ALS. FULL mode makes a usable compatible client, not completion of
the user's incremental-ALS requirement. Phase 3 full certification remains open
until an independently validated upstream implementation is available or the
owner explicitly narrows the requirement. Do not silently skip this gate.

## Phase 4: CLI profiles and execution

- Supervised process plans and actual interpreter Run, cancellation/output/exit.
- Separate Run and Build profiles; Cranelift and Adesh JIT identities retained;
  development AOT explicitly O0; WASM target/ABI/host gating.
- Check, formatting preview/apply, test execution JSON and text fallback.
- Health/init/env/toolchains/TUI/REPL/package actions only with verified syntax/
  behavior; installation/repair/external commands need clear consent.
- Record wall time versus compiler-reported compile/execute timings separately.
  Explain compiler source directives overriding the selected backend.
- No package fetch UI until the legacy/ADL path works and has integrity semantics.

Gate: correct program output/exit from selected installed tool, missing CLI,
broken runtime archive, unsupported target/backend, malformed diagnostics/test
JSON, cancellation, child/grandchild cleanup, stdout/stderr flood.
Keep program execution behind trust and explicit Run. Capture the working flow.
Measure process/action timings and peak memory without claiming compiler parity.

### First working desktop milestone

After the narrow working pieces from Phases 1-4 are validated, demonstrate from
a fresh process: launch -> choose project -> list/open `.adesh` -> edit -> save ->
real ALS initialize/hover/diagnostics -> explicit Run -> actual stdout/exit ->
cancel a long run -> close without orphaned processes. Also show missing ALS/CLI.

This is the requested initial app, not the finished product. If an earlier
phase's gate (including required ALS support) remains unresolved, label the
milestone blocked rather than claiming phase completion. Phase 0 alone does not
satisfy this milestone.

## Phase 5: real terminal and tasks

- portable-pty and lazy terminal renderer; multiple sessions, ANSI and resize.
- Windows PowerShell/CMD, Unix login/interactive shells as approved profiles;
  Windows/Linux/macOS-specific quoting and cwd/env tests.
- Structured TOML tasks with reviewed executable/argv and explicit shell-task
  permission. REPL/TUI in PTY or explicit system-terminal adapter.

Gate: interactive input, colors/cursor movement, resizing, exit/kill, shell-created
descendants and denied terminal access. Test every available host shell and real
PTY behavior; pipes are not a passing substitute. Capture terminal workflow and
measure multiple-session/scrollback bounds.

## Phase 6: Git

- System Git detection, branch/status/ignore, stage/unstage, commit, diffs/history,
  branches/switch, remote pull/push and conflict view.
- NUL-safe path handling, bounded jobs, explicit mutation plans/consent.
- Installed credentials stay with Git; expose no password/token command log.

Gate: temp repositories with spaces/newlines/non-ASCII/dash-leading paths,
renames/deletions/conflicts, detached HEAD/worktrees/submodules, failure/cancellation,
dirty checkout protection and hook behavior. Local test remote for pull/push,
never a real remote mutation by a test. Capture diff/commit flow; measure large repo.

## Phase 7: Compiler Explorer and ADOB Inspector

- Verify non-executing compiler-owned export before any dump integration.
- Versioned AST/IR/CFG/ownership/Machine IR export proposal upstream if no safe
  facility exists; separate compiler change with native checks.
- Actual text artifacts first, structured tree/graph only from stable compiler
  IDs/spans/edges. Snapshot/version provenance and stage comparisons.
- Existing ADOB CLI/reader validation, symbol/section/relocation tables;
  assembly/native metadata only where supported.

Gate: an inspection request cannot execute user code or modify source; invalid
source/binary input cannot crash the host; known fixtures match compiler output;
unsupported stages say unavailable. Capture actual compiler workspace, measure
artifact/module/graph footprint. No fabricated stage timings.

## Phase 8: debugging, tests and profiling

- Pluggable out-of-process DAP interface, adapter capabilities/configurations.
- Upstream native symbol/control/evaluation prerequisites proven first.
- Real breakpoints/step/continue/pause/stack/locals/watches, conditional breakpoints
  only if supported, exception/crash events and process cleanup.
- Test explorer based on real discovery/results; failed-test navigation only
  with verified source location.
- Optional ARO read-only history/metrics/stages, explicit capture, real reports
  and comparable backend runs.

Gate: debug a real Adesh program, stop on a specified source line, inspect a local,
step and resume; terminal execution is not enough. Missing adapter has no active
Debug button. Prove capture on/off and empty data treatment; actual telemetry
versus measured external resource sample. Capture flows and sampling/adapter cost.
Absent upstream interfaces block feature certification.

## Phase 9: extensions and optional modules

- Manifest/API semver, declared permissions, local discovery/install, validation,
  settings, enable/disable, lifecycle, atomic update and rollback.
- Data-only first; evaluate separately installed WASM/WASI worker for code.
- Permission broker denies native library loading/privileged webview JS and
  ungranted filesystem/process/network access. Resource quotas and kill deadline.
- Optional minimap/panels only with tested real implementations.

Gate: malicious extension manifests/archive paths, unsupported APIs, permission
denial, resource exhaustion/crashes, revoked permissions and update rollback.
Verify disabled module leaves no process and no startup cost beyond its metadata.
Measure core versus plugin sizes/memory; document signed-update trust/rotation.

## Phase 10: optional Embedded Studio and ESP32

- Independently installable module/API, not core dependencies.
- Board/chip/architecture profiles, real serial/USB/probe discovery with grants.
- Adapter evaluation for esptool, OpenOCD, probe-rs, avrdude/PlatformIO where relevant.
  SDK/tool installation is reviewed and integrity-verified.
- External C/C++/Rust ESP32/ESP32-S3 build/flash/verify/reset/monitor first.
- Hardware-debug/register/memory/peripheral/GPIO functions only when actual
  board/tool interfaces provide them. Serialize port/probe ownership.

Gate: real named device/SDK/version; compile actual firmware, validate target
layout/image, flash selected board with permission, verify, observe serial output,
cancel safely and report partial writes; recover from unplug/permission errors.
No automated hardware mutation without owner authorization. Capture the workflow.
Measure optional module/cache sizes; core install must not pull embedded tools.

Native Adesh MCU support has a separate prerequisite checklist: codegen,
bare-metal entry/startup/linker script, runtime/memory layout, register access,
peripherals/interrupts/panic policy, cross compile and real firmware format.
All must be verified before an Adesh board is labelled supported.

## Phase 11: cross-platform shipping

- Windows x64, Linux x64, macOS Intel/Apple Silicon native install/launch first.
  Windows/Linux ARM64 only after their WebView/native dependency/PTY/toolchain
  integration runs on those hosts.
- Cross-platform debug CI, signed/notarized packaging and platform update paths,
  offline/missing prerequisites, install/uninstall tests and user-data retention.
- Dependency/license/advisory/SBOM review and restricted capability verification.
- Separately requested optimized build certification, frontend production assets,
  LTO/strip evaluation and honest installer/prerequisite size reporting.

Gate: packaged app on each claimed platform passes first-working-milestone,
recovery, PTY, cancellation and extension permission tests. Publish actual startup/
memory/build/dependency/binary size reports. Unrun architectures remain pending.
