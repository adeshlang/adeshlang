# Contributing to Adesh Studio

Phase 0 is documentation only. There are no Studio build/test/package commands
yet, and no placeholder manifest is presented as buildable.

## Start here

Read ARCHITECTURE.md, AUDIT.md, FEATURE_MATRIX.md, SECURITY.md and ROADMAP.md.
Distinguish source evidence, observed local behavior, historical reports and
planned work. Never upgrade a feature's status because a button or help entry
exists. Existing compiler/ALS diagnostics decide language behavior.

The parent repo ignores `/adesh-studio/`. Preserve that choice. Ordinary parent
commits/CI exclude Studio. Before collaborative implementation, the owner must
choose an explicit export/separate repository or change tracking deliberately.
Do not initialize repositories, force-add ignored files, publish or push without
the corresponding authorization.

## Development setup, when Phase 1 creates manifests

- Rust stable, initially pin 1.100.1 consistently with CI; rustfmt/Clippy.
- Node active supported LTS compatible with selected Vite/Svelte; npm lockfile.
- Tauri 2 native build prerequisites for the actual platform and system WebView.
  Registry detection alone does not establish a working WebView.
- Optional installed Adesh CLI/ALS. Missing tools must not prevent the core app
  from launching or editing files; show an actionable missing-tool message.
- Git optional until its module is used; embedded SDKs never core prerequisites.

No automatic dependency/toolchain download script is part of Phase 0.
No Electron, Chromium bundle, compiler fork, replacement language server,
duplicate formatter/parser/type/borrow checker or native linker.

## Change procedure

1. Check parent/local worktree state and preserve user work. Inspect actual
   interfaces before adding integration. Current CLI and ALS versions can hide
   build differences; include executable provenance in a bug report.
2. Select one phase and a bounded vertical slice. Write tests from externally
   specified behavior before fixes. Missing capabilities should produce honest
   unavailable states, not fabricated data or inert finished-looking controls.
3. Keep Rust services Tauri-independent where possible; use reviewed typed IPC
   and root grants. No frontend raw shell or arbitrary-path APIs.
4. Add only dependencies with a real consumer, features/license/advisory review
   and measured cost. Use one editor, database layer and process supervisor.
5. Run narrow debug checks, actual application paths, failure cases and relevant
   prior scenarios. Fix failures before proceeding; document blocked checks.
6. Update feature status, architecture decisions, performance evidence and
   migration/compatibility notes in the same change.
7. For visible UI/interactive changes, test through the real desktop flow and
   provide a short walkthrough capture. Type checking alone is not UI validation.

## Validation policy

All local/cloud development builds and tests use debug profiles. Do not run
release builds, release tests, optimized certification, `cargo bench`, change
parent profiles or clean parent build caches as routine validation.
Distribution optimization is a separately authorized release-engineering step.

Once manifests exist, each phase must define exact runnable commands in its
documentation: scoped Rust unit/integration tests; rustfmt check; Clippy with
warnings denied; frontend type/component tests; real IPC and desktop E2E tests;
and performance harness commands. Do not paste hypothetical commands here as if
they have already passed.

Existing parent audit commands whose definitions/help were checked:

```powershell
& 'D:\Projects\AdeshLang\target\debug\adesh.exe' --help
& 'D:\Projects\AdeshLang\target\debug\adesh.exe' help run
& 'D:\Projects\AdeshLang\target\debug\adesh.exe' toolchain --help
```

Paths are examples from the audited machine, not portable installation defaults.
These only exercise help, not compiler correctness. Source ALS tests exist at
`als/tests/stdio.rs` and `als/tests/protocol.rs`; they were inspected, not run.

For any future **compiler/runtime/linker** edit, follow parent AGENTS.md and Part 2
of `docs/NATIVE_QUALITY_GUIDE.md`: runtime build before compiler/program execution,
narrow regressions, affected engine/target checks, numeric gates and reporting.
Keep those changes separate. Documents-only work needs no compiler suite; verify
links, schema, examples and mentioned command syntax.

## Test expectations

Use temporary test workspaces, synthetic non-secret projects and local Git remotes.
Never mutate a user's project/history, installation, credentials, actual hardware
or remote service from tests. Fake process/LSP peers complement, not replace,
real CLI/ALS/PTY integration. Missing installed tools are explicit skips and block
claims about their behavior.

Required failures include missing tools, malformed projects/JSON/frames, ALS crash/
hang, inaccessible and symlinked paths, external edits, cancelled descendant
processes, slow consumers/full disks, plugin denial and unplugged embedded devices.
Report counts/commands/platforms/timings and unresolved failures; no "all platforms
pass" from cross-compilation alone.

## Licensing and provenance

Do not assume the toolchain's root license equals every crate/extension license.
Check actual files before reusing grammar/snippet/theme/icon assets and retain
required notices. Keep a dependency and asset license inventory when implementation
adds them. No copied VS Code/JetBrains product assets or source without permission.

## Reporting issues

Include Studio/tool identities, OS/WebView, minimal synthetic reproduction,
expected/actual behavior, relevant redacted logs and whether run in debug or a
certified distribution. Do not include source snapshots, tokens, private paths or
environment dumps without deliberate review. Security reports follow SECURITY.md.
