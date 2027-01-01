# Phase 0 repository audit

Date: 2026-12-30. Parent branch: main. Source baseline:
`7c79f5b00d3fe00a38c71c0cdbbd161e68318cc3`.
Initial `git status --short`: clean.

## Evidence rules and scope

- **Observed** means a local command/protocol exchange ran in this audit.
- **Source-backed** means implementation/dispatch and relevant tests were read,
  not that those tests passed here.
- **Reported** means existing project documents claim historical validation.
- **Blocked/planned** means not usable or not established by this audit.

This is a repository-wide inventory and integration-interface audit, not a
line-by-line correctness/security proof of every file. `git ls-files` enumerated
3,725 entries. Major trees include `src` (730), `crates` (352), `linker` (195),
`als` (27), `editor` (21), `tests` (319), `examples` (1,347), `mobile` (191),
`ARO` (91), `.agents` (54), `installer` (45), `als-vscode` (24) and documentation.
Counts exclude ignored/generated content and contents of separately stored
submodules. The Git-quoted documentation filename in the inventory was counted
as an inventory entry, not treated as an additional top-level source tree.

Read project instructions, `prompt.md`, native quality guide, current-state
header, root manifests, CLI parser/help/dispatch, actual implementation paths
below, and tests relevant to the advertised interfaces. Inspected roots and
manifest/entry-point inventories for mobile, other editor adapters, installers,
examples, tests, docs, AI and Observatory. Those ancillary products were not
built or certified. No secret files or generated models were needed.

`docs-website` and `mcp` are declared submodules. Local contents exist, but
`git submodule status` returned leading `-` for both recorded commits. They
were not initialized, fetched, updated or certified. The public CLI and TUI
documentation pages were fetched successfully instead.

## 1. Compiler, runtime and build architecture

| Area | Inspected implementation | Integration conclusion |
|---|---|---|
| CLI | `src/main.rs`, `src/toolchain/cli/args.rs`, `help.rs`, `src/cli/mod.rs` | Custom argument parser, not clap; generic and build-specific parsers differ |
| Parsing | `src/parsing/mod.rs`, lexer/parser/HIR entry points | Compiler remains sole parser; no Studio parser/type checker |
| Safety/type analysis | `src/main.rs` run/check dispatch; `src/parsing/` safety/ownership/CFG modules | Mandatory gates precede execution; check performs semantic, type and safety validation |
| IR | `src/ir/mod.rs`, `src/cli/ir_utils.rs`, native lowering entry | AST/HIR, ownership MIR, value VIR, common LIR and codegen Machine IR are distinct; not one universally linear pipeline |
| Interpreter | `src/execution/mod.rs`, `runtime_core/` | Runtime alias points at runtime_core; use CLI process rather than Rust embedding |
| Cranelift NJIT | parser NativeJit selection; `src/backends/jit/native/` | `--njit` / `--jit-native`; separate from Adesh JIT |
| Adesh NJIT | parser AdeshNativeJit selection; `src/backends/native/`, `jit/` | `--adesh-njit` / `--adesh-jit`; do not merge identities |
| Native AOT | `src/cli/build.rs:905` onward | Validated/transformed HIR -> native lowering -> Machine IR -> codegen -> ADOB -> native linker |
| Alternative AOT | `src/cli/build.rs:1080-1180` | Cranelift is optional; external LLVM linking requires explicit compatible flags |
| Runtime ABI | root/runtime manifests and AOT paths; native quality guide | Runtime archive/toolchain belong to installed compiler, not Studio installer |
| Objects | `crates/adesh-object/Cargo.toml`, `src/cli/adob_cli.rs` | Existing reader/validator; crate has zero direct dependencies |
| Native linker | `linker/src/lib.rs`, target/format/debug interfaces | PE/ELF/Mach-O/WASM paths already exist; do not duplicate them |
| WASM | `src/backends/wasm/mod.rs`, `src/cli/build.rs`, `wasm_cmd.rs` | AST-based WASM and opt-in scalar `wasm-standalone` HIR path differ; ABI/host/target constraints matter |
| Package ecosystem | `src/ecosystem/{cli,project,manifest,resolver}.rs`, CLI pkg wrapper | ADL projects/resolution are richer than legacy `adesh pkg`; do not conflate them |

`CURRENT_STATE.md` and `docs/NATIVE_QUALITY_GUIDE.md` report known engine
differences, leaks through reference cycles, incomplete target parity and pending
Windows/macOS release validation. This audit did not rerun their historical
suites. Older rows in `docs/TOOLCHAIN_CAPABILITIES.md` contradict newer current
state entries for some targets. Studio must not translate a table heading such
as "Tier 1" into a blanket correctness/firmware guarantee.

Important backend behavior: `src/main.rs` allows `@compile` directives to select
a backend after CLI parsing. A UI selection alone cannot attest the engine that
actually ran. Removed legacy `--jit`, `--mixed`, `--adaptive`, `--tiered`,
`--bytecode` and `--vm` flags are explicitly rejected in current args.rs.

## 2. CLI definitions versus help versus execution

Locally probed **existing** `target/debug/adesh.exe`, not a freshly built compiler.
It reports v0.3.0 and has modification time 2026-12-23 17:27:48 UTC, older than
the current source baseline. Same version is not proof of identical interfaces.

Observed exit 0 for:

```text
adesh --version
adesh --help
adesh help run
adesh help build
adesh help check
adesh help fmt
adesh help test
adesh help pkg
adesh help adob
adesh help env
adesh help repair
adesh help doctor
adesh help editor
adesh help init
adesh help repl
adesh toolchain --help
```

`adesh help toolchain` printed its help but hit the audit's 20 s process timeout
in the initial concurrent help batch. Inspection shows early help returns before
normal toolchain/Observatory dispatch. An isolated alternative invocation,
`adesh toolchain --help`, returned exit 0 with a 40 s timeout. The original
timeout's root cause remains undetermined; it is not evidence that toolchain
installation ran or that all help invocations are reliable.

| Action | Verified syntax from parser/dispatch/help | Output and caveats |
|---|---|---|
| Health | `adesh doctor` | Human text, issue counting and subprocess discovery; some availability lines are hardcoded, not codegen execution proof; not executed here |
| Init | `adesh init <dir>` | ADL scaffold via ProjectLayout; writes files and copies knowledge notes; not executed |
| Run | `adesh run --interpreter <file> -- <args>` | Source-backed; stdout/stderr and exit status; program execution not performed in Phase 0 |
| Build | `adesh build <file> -O0 -o <output>` | Separate build parser; default is optimized, so IDE development must explicitly choose O0 |
| Check | `adesh check <file>` | Human diagnostics; `.adl` routes manifest/lock validator; no generic JSON serialization in dispatch |
| Format | `adesh fmt <file>` or `--write`/`--check` | Default prints formatted source; write is a file mutation, not automatic |
| Test | `adesh test <file> --format json`; `--list` | JSON execution report exists; discovery list is text; no schema version/source locations guaranteed in that report |
| REPL | `adesh repl` | Interactive process requiring a terminal; not a debugger |
| Packages | `adesh pkg <subcommand>` | Legacy implementation incomplete; see below |
| Toolchains | `adesh toolchain ...` | Native status and external registration paths differ; installation/PATH exposure are explicit mutations |
| ADOB | `adesh adob inspect|validate|dump-symbols|dump-sections|dump-relocations <file>` | Text tables, not structured JSON |
| Environment | `adesh env --json` | Source-backed JSON object; do not execute `env --shell` output |
| Repair | `adesh repair` | Creates directories/manifests and can alter exposure; never run automatically |
| TUI | `adesh editor [file|dir]` | Finds/spawns `adesh-editor`; not an in-process editor library |

All action rows above have source/help evidence, **not an execution pass**, except
the listed help/version probes. Help contains obsolete backend examples and
unmeasured speed claims; the public docs' "100% coverage" is not accepted as proof.
No install, repair, package mutation, Git mutation or network download ran.

### Package-manager limits

`src/toolchain/cli/pkg.rs` creates a directory for `install`, prints up-to-date for
`update`, and writes legacy `adesh.toml` for `init`; it does not fetch package
contents. In `src/main.rs`, pkg forwards `parsed.program_args` while generic
positionals put the first subcommand in `input_file`. That forwarding mismatch
also needs an integration test before offering a native package UI.

`adl` has actual ADL manifests, workspace/member discovery, dependency graph,
lockfile and local registry/path/git resolution code. Registry directory scanning
is not proof of a functioning remote registry. Resolver metadata uses
`synthetic_checksum` in some paths, so those fields cannot be accepted as
download-integrity evidence. Use the actual ecosystem executable once validated,
not a Studio replacement resolver. Remote publication/authentication paths were
not certified.

### Machine-readable interfaces

- Diagnostics `DiagnosticJsonReport` schema `1.0.0` exists in
  `src/diagnostics/json.rs`. It includes severity/phase/code/message, spans,
  labels, notes, helps and suggestions. It is not wired to `check --json`.
- CLI diagnostic spans are 1-based with optional byte offsets. LSP ranges are
  0-based UTF-16. Conversion must not assume equivalent column units.
- `--json` currently sets `env_json` in generic parsing, not universal JSON output.
- Test report has summary/tests/matrix JSON, per-backend status/duration/message/
  stack trace, but the inspected report has no schema version. `--list` is text.
- ARO protocol `0.1.0` and monitor list/show/trace/stats/export JSON exist.
- AST/HIR/LIR/CFG dumps include Rust Debug/text formatting; VIR has a text printer.
  ADOB and WASM inspection are text. No stable general compiler artifact graph
  export was found in the inspected dispatch.

## 3. ALS

Source files: `als/src/main.rs`, `server.rs`, `document.rs`, request providers,
`tests/{protocol,stdio}.rs`.

ALS uses `lsp-server` 0.7 and `lsp-types` 0.97 with compiler semantic APIs.
It is **not** Tower-LSP. Transport is stdio JSON-RPC with Content-Length framing.
`initialize.serverInfo` supplies version 0.1.0; main does not parse `--version`.

Source advertises and dispatches completion/resolve, signature help, hover,
definition/declaration/type definition/implementation, references, rename/prepare,
document/workspace symbols, formatting, code actions, semantic tokens full/range,
inlay hints, links, highlights, folding, selection, code lenses and hierarchies.
ADL has dedicated completion, diagnostics, hover, symbols and formatting/token
paths. Source tests are evidence of intent, not local passes.

**Synchronization is FULL.** `handle_did_change` takes the last change text as
the complete document. Ranged incremental changes are not implemented. Cancellation
notifications are accepted but ignored. Synchronous request handling means a
client timeout does not interrupt work already running.

### Local installed-server probe

`target/debug/als.exe` is absent, but
`C:\Program Files\AdeshLang\bin\als.exe` is installed (4,863,488 bytes).
An isolated Python stdio client sent real LSP messages without creating a source
file. Results:

| Probe | Observed result |
|---|---|
| initialize | Server Adesh Language Server 0.1.0, sync kind 1/FULL |
| didOpen `let value = 42;` / `print(value);` | Diagnostics version 1, zero diagnostics |
| hover on value | Markdown variable information returned |
| FULL didChange to `JSON.pa` | Diagnostics version 2, one diagnostic |
| completion at line 0, UTF-16 column 7 | Zero items, no `parse` completion |
| shutdown | JSON-RPC response `result: null` received |
| exit, stdin close, wait | Process did not exit within 10 s; killed and reaped by audit client |

The probe command exited **1** because graceful process exit timed out. The
completion and shutdown requirements did not pass. Installed capabilities also
lack newer hierarchy/declaration fields visible in current source; do not assert
the binary is current from its version number.

Current source explicitly drops the Connection before joining I/O threads, with
a comment about shutdown deadlock. Its stdio test expects a `parse` completion
after `JSON.pa` and successful exit. This suggests upstream source already
addresses these cases; only a fresh debug build and the actual tests can confirm
that. No installed/toolchain sources were patched during Phase 0.

## 4. Reuse assessment

| Existing tool | Reuse | Do not transplant blindly |
|---|---|---|
| TUI discovery/config | Candidate paths, environment names, themes, keybindings as design references | Validate trust and platform paths; no auto-running workspace binaries |
| TUI LSP | Workflow coverage and request examples | Blocking reader in async task, unbounded allocations, uncorrelated result shapes, Unix-style URI construction; not a production Studio transport |
| TUI runner | Direct argv and concurrent stdout/stderr pattern | Obsolete backend list, direct-child kill, unbounded line storage and total-time-only display |
| TUI terminal | Familiar shell workflow | Executes shell `-Command`/`-c` with pipes, not PTY; no terminal resize semantics |
| TUI buffers/splits/search | UX behavior and test cases | Replace rendering/edit model with CodeMirror; no second buffer engine |
| TUI Git | Installed Git commands, status/history workflows | Line-based porcelain parsing mishandles unusual paths; need `-z` parsing and bounded workers |
| VS Code extension | ALS settings, language config, grammar/snippet assets and feature mappings | VS Code APIs and LanguageClient cannot run in Studio; no copying ownership visuals as compiler facts |
| `adesh-format` | Existing formatter semantics via ALS/CLI | Do not create a second formatter |
| `adesh-object` | Existing reader and validator for a future isolated inspector | No handwritten ADOB decoder; audit malformed-input behavior before loading binaries |
| ARO desktop | Tauri setup and existing real data DTOs | React/Recharts UI is not Svelte; shell plugin/wildcard window policy is not the Studio permission model |
| CLI/toolchain resolver | Installed discovery/status workflow | Do not bundle LLVM based on old toolchain diagnostics |
| Other editor adapters | Config/documentation patterns | No requirement to ship Emacs/Helix/Neovim code in Studio |
| MCP/AI/mobile/web editors | Separate clients and optional ecosystem products | Not core IDE dependencies, not alternative compiler implementations |

TUI relevant files: `editor/src/{app,buffer,config,discovery,explorer,git,highlighter,
input,lsp,palette,runner,search,split,workspace}.rs`. Workspace detection checks
capitalized `Adesh.adl`/`Adesh.toml`, whereas ecosystem ProjectLayout uses lowercase
`adesh.adl`. This is a portability trap on case-sensitive filesystems.

## 5. Compiler Explorer and debugger gaps

- `run --dump-*` calls dump_ir and continues through run/safety/backend dispatch.
  It is not a non-executing compiler inspection API.
- AST/HIR/LIR/CFG/VIR paths exist; dumps are not guaranteed to be the exact
  optimized representation used later by the selected backend.
- `--dump-mir` is parsed, but it is excluded from main's normal dump dispatch.
  The located MIR dump code is in the GPU backend and prints function counts,
  not an ownership graph. Do not mark general MIR inspection available.
- No general token JSON export, stable ownership event/graph export or native
  Machine IR export was established.
- Assembly emission exists in build.rs, but was not run here.
- `crates/adesh-codegen/src/debug.rs` provides mapping/variable descriptor helpers.
  No DAP or runtime stop/step protocol was found in inspected compiler/runtime,
  ALS or editor Rust interfaces.
- Linker DWARF/CodeView generators were found; call-site search found only
  definitions/helper calls/tests, not production pipeline wiring. Debug helper
  existence and `-g` do not prove source-level debugging interoperability.

Required upstream work is described in ARCHITECTURE.md and ROADMAP.md, not silently
implemented in Studio. No fake AST parser, CFG reconstruction or debugger.
Since this audit, `adesh debug-adapter` provides debugging on the interpreter.

## 6. Observatory and embedded

ARO has process metrics (CPU, RSS/peak, memory categories, I/O, threads), session
history, compiler/linker stage events, local IPC and export support.
`crates/adesh-monitor-core/src/ipc.rs` gates producers through a live capture
lease. Existing desktop creates that lease. Studio must not enable collection
by linking/importing a desktop wrapper. No collector/history was read or started
for this audit, and no new profiling measurements were produced.

Embedded source boundaries:

- `crates/adesh-codegen/src/targets/mod.rs` explicitly refuses RV32.
- Generic embedded backend emits only Nop/Return as Thumb `bx lr`; other body
  instructions fail. Its fixed sample memory regions are not a board support
  package.
- No Xtensa ESP32/ESP32-S3 backend was established in target selection.
- Cortex-M descriptors and generic RV32 memory descriptors do not establish
  startup code, interrupts, panic handling or executable firmware.
- AVR and DSP have separate implemented subsets/historical emulator reports,
  not evidence for the requested initial ESP32/ARM/RISC-V board families.

Adesh native firmware support for the requested initial boards is therefore
blocked/partial, not complete. An optional extension can integrate real external
C/C++ or Rust embedded projects first. No serial ports, USB devices or probes
were accessed and no firmware was flashed.

## 7. Dependency and environment findings

Root lock: 671 package records, 169,220 bytes. Root manifest: 92 distinct direct
normal/target dependency names; ALS: 10; TUI: 11; adesh-object: 0. Counts exclude
dev/build sections and are **not linked-code size**.
Root lock contains neither `tauri` nor `portable-pty`; ARO's app has an independent
Tauri manifest/lock. Linking the root compiler to Studio would inherit broad
runtime/crypto/network/Cranelift/Wasmtime/AI/monitor dependencies.

Existing artifacts measured:

| Artifact | Bytes | MiB | Provenance |
|---|---:|---:|---|
| target/debug/adesh.exe | 81,902,080 | 78.11 | Existing stale debug artifact, not rebuilt |
| target/debug/adl.exe | 70,241,280 | 66.99 | Existing debug artifact |
| Installed als.exe | 4,863,488 | 4.64 | Installed profile/commit not established |

These are not Studio size results and cannot predict compressed installer size.
Detailed planned measurements are in docs/PERFORMANCE.md.

Windows host reports 12 CPUs and 16 GB RAM. `rustc --version` returned
`1.100.1 (20ddd0171 2026-11-25)`, matching the repository stable pin.
Node, Cargo, Python launcher and installed adesh/adl/als resolve on PATH.
pnpm is absent; choose npm with a checked-in lockfile for Studio.
A WebView2 runtime registry entry exists; actual Tauri launch prerequisites and
runtime usability remain untested. No Linux/macOS execution happened.

## 8. Validation and checkpoint

Completed: repository inventory, interface/source audit, public CLI/TUI doc fetch,
CLI help/version probes, installed ALS protocol probe, existing artifact/dependency
inventory and Rust availability check.

Failed: installed ALS graceful shutdown; requested completion example returned
no items. Initial help-toolchain probe timed out; alternative invocation succeeded.

Not run: compiler/runtime builds, native correctness suites, ALS source tests, TUI
interaction, program execution, GUI launch, packaging, cross-platform tests,
dependency vulnerability scan, memory/startup/installation benchmarks. There are
no implementation changes to justify broad compiler builds. Native guide §2.3
requires no compiler tests for documents-only work, but mentioned command syntax
was checked as described above.

Documentation validation passed: 11 Markdown documents, 19 local links, 10 balanced
fenced blocks and three parsed JSON examples. The proposed SQL executed in an
in-memory SQLite database: seven tables, six invalid inserts rejected, Unicode
content roundtrip, transactional rollback, foreign-key cascade and integrity
check `ok`. This validates schema syntax/basic constraints, not application
recovery or filesystem race behavior.

An initial combined Git verification command exceeded its 20 s timeout without
output. A standalone diff whitespace check with external diff/filesystem monitor
disabled passed. No cause for the original timeout was established.

Phase 0 output is design plus evidence, not the initial working desktop milestone.
Do not proceed by claiming these pending application checks passed.

## External references consulted

- [Official repository](https://github.com/adeshlang/adeshlang)
- [CLI reference](https://www.adeshlang.org/docs/tools/cli), fetched HTTP 200
- [TUI reference](https://www.adeshlang.org/docs/tools/tui-editor), fetched HTTP 200
- [Documentation](https://www.adeshlang.org/docs)

Source paths in this audit are relative to the parent AdeshLang repository.
