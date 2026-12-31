# Adesh Studio

Standalone desktop IDE for AdeshLang built with Tauri 2, Svelte 5, TypeScript, CodeMirror 6, and SQLite (SeaORM). Uses the installed Adesh toolchain (`adesh`, `adl`, `als`), `git`, and GitHub CLI (`gh`) rather than bundling replacements.

## Implemented Features

- Workspace & project management: open folder, recent projects, new project, close folder, inline create/rename, Recycle Bin delete, per-workspace trust prompt on first open.
- Editor: CodeMirror 6 with syntax highlighting (Adesh, JS/TS/JSX/TSX, Python, Rust, JSON, Markdown, HTML, CSS, C/C++, XML, YAML, shell, PowerShell, TOML, SQL, plain text), find/replace, undo/redo, folding, toggle line comment (`Ctrl+/`), add next occurrence (`Ctrl+D`), move/copy lines (`Alt+↑/↓`, `Shift+Alt+↓/↑`), multiple cursors (`Alt+Click`), recovery journaling, BOM/CRLF preservation, atomic saves with disk-conflict checks.
- Toolchain integration:
  - ALS (`als`) hover, completion, signature help (`Ctrl+Shift+Space`), go to definition (`F12`), find references (`Shift+F12`), document symbols, workspace symbols (`Ctrl+T` / `#`), diagnostics (full document sync).
  - Run modes via `adesh`: Interpreter (`--interpreter`), Native JIT (`--njit`), Adesh JIT (`--adesh-njit`), Build Dev (`build --fast -O0`), Check (`check` on `.adesh` and `.adl`), Test (`test`), plus program arguments after `--`.
  - Format via `adesh format --indent 4` (with optional format-on-save and configurable tab size 2–8).
  - Health check (`adesh doctor` + `adesh env --json`) in the Tools panel.
  - Read-only ADOB binary inspector (`adesh adob inspect|validate|dump-symbols|dump-sections|dump-relocations`) when opening `.adob` files.
- ADL package manager (`adl`): project info, add/remove dependencies, install/update, `why`, dependency tree, and interactive SVG Dependency Graph view rendered from `adl graph`.
- Integrated terminals (`portable-pty`, up to 4 concurrent sessions, Windows Job Object / Unix process group cleanup).
- Source Control (Git): status (`porcelain=v2`), init repository, unified diff viewer (including untracked preview), stage/unstage/stage all, restore tracked files, commit, recent commits log, branch switching/creation, pull, push.
- GitHub (`gh` CLI): auth/repo status, open pull requests, issues, Actions workflow runs, create PR (draft optional).
- Quick open (`Ctrl+P`), command palette (`Ctrl+Shift+P`), go to line (`Ctrl+G`), workspace text search (`Ctrl+Shift+F`), outline, Ember Dark / Paper Light themes.

## Documents

- [IPC contract (implemented v1)](docs/IPC_CONTRACT.md)
- [SQLite schema and recovery design](docs/STORAGE.md)
- [Architecture and module boundaries](ARCHITECTURE.md)
- [Security model](SECURITY.md)
- [Performance baselines and measurement protocol](docs/PERFORMANCE.md)
- [Repository audit](AUDIT.md)
- [Feature matrix](FEATURE_MATRIX.md)
- [Roadmap](ROADMAP.md)
- [Contributing and validation](CONTRIBUTING.md)

`adesh-studio/` uses its own Cargo and npm workspaces independent of the parent compiler workspace.

## Local Validation (Debug Builds)

```powershell
cargo run -p studio-core --example export_contracts
cargo test --workspace
npm --prefix apps/desktop run check
npm --prefix apps/desktop test
npm --prefix apps/desktop run bundle:debug
cargo build -p adesh-studio
```
