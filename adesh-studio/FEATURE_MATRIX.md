# Compatibility and delivery matrix

Initial Phase 0 baseline: 2026-12-30; updated with implemented v1 status (`studio-core`,
`studio-toolchain`, `apps/desktop`). See [README.md](README.md) and
[docs/IPC_CONTRACT.md](docs/IPC_CONTRACT.md) for implemented IPC actions.
Source paths below are relative to the parent repository. Full evidence and
probe limitations: [AUDIT.md](AUDIT.md).

## Status on 2027-01-01

Seen in the desktop app itself, debug build, Linux only, with `adesh`, `als` 0.5.0 and
a local test server in place of a model provider:

| Works | Not yet |
|---|---|
| Run, check, test, engine comparison | Debugging of compiled programs and of threads other than the main one |
| Debugger on the interpreter: breakpoints, stepping, pause, errors, stack, variables, watches, hover | Standard input for a program in the debugger |
| Error and warning lines, hover, highlighting, inlay hints, rename, find references, Back | Input to a running program: runs close standard input and end after 60 s; use the terminal |
| Compiler Lab graph and stages | Problems of files that are not open |
| ADI setup, chat, stop, retry, history, delete, tools | ADI against a real provider; an untrusted folder in the app |
| Unsaved edits after a crash | Windows and macOS; release builds |

The tables below are the baseline from before this work. Rows marked there as probed on
the installed ALS 0.1.0 describe that version.

Legend: **O** observed locally; **S** implementation inspected, not run here;
**P** partial/experimental; **B** blocked/absent interface; **D** designed only.
Documentation calling something stable does not upgrade S/P to O.

## Toolchain integration

| Capability | Toolchain evidence | Studio plan / gate |
|---|---|---|
| Version and CLI help | O, v0.4.0 existing debug artifact | Capability profile must include executable identity, not only version |
| Interpreter run | S, main.rs run dispatcher | First vertical slice, saved file; real output and exit code required |
| Cranelift Native JIT | S, `--njit` / `--jit-native` | Phase 4, separate backend entry |
| Adesh Native JIT | S, `--adesh-njit` / `--adesh-jit` | Phase 4, separate backend entry |
| Native AOT | S, build.rs/native/codegen/linker | Phase 4; O0 development default, target runtime checks |
| WASM | S/P, AST WASM and standalone scalar path differ | Target/ABI/host-specific validation, no generic all-language parity claim |
| Legacy bytecode/tiered/adaptive/mixed | B, parser explicitly rejects flags | Do not offer despite TUI/help listings |
| GPU/other experimental backends | P, debug-only/partial and external tooling paths | Not in default UI; per-backend proof required |
| doctor/init/env/repair/toolchain | S; help O | Phase 4, mutating operations explicit, env JSON parsed only as data |
| fmt/check | S, formatter/safety dispatch | Phase 4, compare with original source; no blanket `--json` |
| Test execution JSON | S, testing/mod.rs report | Phase 4; version-aware shape validation; raw output fallback |
| Test discovery | S/P, text `--list`, no source positions in report | Phase 8 richer UI; never invent failed-test locations |
| Legacy `adesh pkg` | P, directory-only install/update notice and forwarding issue | Not a functioning registry manager |
| ADL ecosystem | S/P, project manifests/resolver/CLI | Reuse installed adl after integration tests; do not reparse ADL in Studio |
| REPL / TUI launch | S, existing separate processes | Phase 5 PTY/external terminal; not core editor replacement |
| JSON compiler diagnostics | P, schema 1.0.0 library only | Prefer ALS now; CLI text retained; future upstream wire-up |

## ALS protocol

| Feature | Source capability | Installed binary audit | Studio phase |
|---|---|---|---|
| Initialize/version/stdio | S | O, initialize successful, version 0.1.0 | Initial slice |
| Open + full text updates | S, FULL sync | O, versions 1/2 diagnostics received | Initial slice |
| True incremental updates | B, range edits not applied | FULL advertised | Upstream prerequisite; client negotiates future support |
| Diagnostics | S, Adesh + ADL | O, zero then one on changed sample | Initial slice plus URI/version tests |
| Hover | S | O, variable markdown returned | Initial slice / Phase 3 |
| Completion/resolve/docs | S | P, `JSON.pa` returned zero items | Source debug test must pass before claiming this example works |
| Signature help | S | Not probed | Phase 3 |
| Definition/references | S | Not probed | Phase 3 |
| Prepare rename/rename | S | Not probed | Phase 3, safe multi-file WorkspaceEdit |
| Document/workspace symbols | S | Not probed | Phase 3 |
| Formatting/code actions | S | Not probed | Phase 3, edit/command validation |
| Semantic tokens full/range | S | Advertised, not exercised | Phase 3 |
| Inlay hints/folding/links/selection | S | Advertised, not exercised | Phase 3 |
| Hierarchies/declaration/implementation | S | Newer source fields absent from installed initialize result | Phase 3, never assume |
| Server-side cancellation | P, notification ignored | Not probed | Client deadlines/stale suppression, no claim of stopping server work |
| Graceful shutdown | S, source transport-drop fix/test | Failed: response received, process exit timed out after 10 s | Source validation + client forced cleanup |
| Crash recovery | Client responsibility | Not tested | Initial lifecycle support, Phase 3 failure injection |

## Compiler Engineering workspace

| Artifact / visualization | Toolchain state | Delivery condition |
|---|---|---|
| Source | Ordinary document | Phase 2 real editor |
| AST/HIR/MIR/LIR/VIR/MLIR text | O, `adesh inspect-ir` | Done: Compiler Lab |
| CFG graph | O, `adesh inspect-ir --stage cfg --format json` | Done: Compiler Lab |
| AST tree / stage comparison | B for stable structured export | Compiler-owned versioned schema first |
| Tokens | B for verified stable external export | No IDE lexer masquerading as compiler tokens |
| Ownership MIR / borrow graph | P, MIR flag not normal dump dispatch | Upstream artifact interface; do not confuse Machine IR with MIR |
| Machine IR | Internal representation S, external interface not established | Upstream export first |
| ADOB inspect/validate | S, CLI reader/validator | Phase 7 raw text, rich structures only from existing reader/schema |
| Symbols/sections/relocations | S, ADOB CLI text tables | Phase 7 inspector, real binary fixtures |
| Assembly | S, build emit assembly path | Phase 7 verify actual output; no unsupported disassembly |
| Native executable metadata | P, inspection commands exist, not exercised | Per-format fixtures/validation; no new native linker |
| Pipeline timing | S, ARO stage events | Phase 8, missing telemetry shown unavailable |

## Product requirement coverage

All rows below are D/planned, **not implementation status**.

| Requirement group | Concrete capabilities | Target phase |
|---|---|---|
| Basic workspace | Open project, paged explorer, tabs, open/edit/save `.adesh`, binary-safe `.adob` handling | 2 (first slice starts here) |
| Editor groups | Shared documents, horizontal/vertical splits, persisted layout, breadcrumbs | 2 |
| Editing primitives | Highlighting, line numbers, folds, bracket matching/completion, auto-indent, multi-cursor | 2 |
| Navigation/search | File find/replace, global search, go to line, recent files/projects, drag/drop | 2 |
| Files/recovery | Create/delete/rename/move, watcher changes, conflict-safe save, unsaved recovery | 2 |
| Appearance/access | Fonts/sizes, wrap, dark/light themes, keyboard shortcuts, palette, settings, accessible controls | 1-2, expanded each phase |
| Symbols/intelligence | Go to symbol, outline, hover/completion/signature, definitions/references, rename/actions, error/warning markers | 3 |
| Optional minimap | Opt-in only after CodeMirror-compatible implementation/measurement | 9, not required for first launch |
| Other languages | Rust, C/C++, assembly, TOML, JSON, Markdown highlighting | 2-3 lazy highlight packages; external intelligence later |
| Native CLI actions | Run/build/check/fmt/test, profiles; health/init/env/toolchains/repair/pkg/TUI only where functional | 4, interpreter run in first slice |
| Terminal/tasks | Real PTY, multiple sessions/profiles, ANSI, resizing, input/output, cwd/env, terminate, cancellable TOML tasks | 5 |
| Git reads | Detection, branch, status/ignore, diff/history, conflict presentation | 6 |
| Git writes | Stage/unstage, commit, branch listing/switching, pull/push with review and error reporting | 6 |
| Debug | Breakpoints/conditional, stepping/continue/pause, stack/locals/watches, exception/crash reports, configurations | Interpreter: done, through `adesh debug-adapter`. Native code: 8, needs the symbols named in ARCHITECTURE.md; launch configurations: 8 |
| Testing UI | Discovery, results, failed-test navigation when location exists, output/cancellation | 4 execution, 8 richer UI |
| Observatory | CPU/memory/events/duration/stage timings, backend comparison/history, exports/profiler | 8, only actual measurements |
| Extensions | Manifest/version/permissions/settings/lifecycle, local install/enable/disable/discovery/update | 9 |
| Workspace presets | General; Compiler Engineering; Embedded only after module installed | 1, 7, 10 |
| Shipping/quality | Rust/frontend/IPC/workspace/ALS/CLI/PTY tests, CI/install tests, startup/memory/size reports | Every relevant phase; certification 11 |

## Optional Embedded Studio

| Requirement | State today | Planned adapter / acceptance |
|---|---|---|
| Native Adesh ESP32/ESP32-S3 firmware | B, no established Xtensa backend | Explicitly unsupported pending complete codegen/BSP/runtime proof |
| Native Adesh Cortex-M | P, return-only generic backend | Not usable firmware; startup/linker/interrupt/runtime work required |
| Native Adesh RV32 MCU | B, backend refuses RV32 | RV64 desktop support is not substitute |
| Board/chip/architecture selection and profiles | D | Versioned board definitions, accurate capabilities |
| Serial/USB discovery, baud, monitor/device logs | D | Optional host; explicit device permission; port ownership |
| Toolchain/SDK manager | D | On-demand reviewed install with signed metadata/integrity |
| Firmware build/flash/verify/reset/bootloader | D | esptool/appropriate external tools; real selected board and hardware tests |
| Probe discovery/hardware debug/memory/registers | D | probe-rs/OpenOCD capability-gated adapters |
| Peripheral inspection/GPIO view | D | Device-description/debug interfaces, never decorative simulated values |
| Firmware binary inspection | D | Validate chip, layout and format; no desktop executable accepted as firmware |
| Initial external C/C++/Rust projects | D | Reuse installed SDK build/debug/flash tools, separate from Adesh support claim |

None of the requested MCU families was tested on hardware in Phase 0.
