# Changelog

All notable changes to the **Adesh Language Support** extension will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.0] - Unreleased

Needs VS Code 1.91 or later.

### Added
- Debugging: breakpoints with conditions, hit counts and log messages, stepping,
  call stack, variables that can be changed, watch, hover, and stops at errors. F5
  works without a `launch.json`.
- Adesh tests in the Testing view.
- `Adesh: Check File`, and `Adesh: Show Compiler Stage` for the AST, HIR, CFG, MIR,
  VIR, LIR and MLIR of a file.
- Tasks of type `adesh`, and the problem matcher `$adesh`.
- Run, check and test buttons in the editor title.
- Snippets for classes, structs, enums, `match`, loops, decorators, `extend` and more.
- The server is found next to the compiler set in `adesh.executablePath`.

### Changed
- The grammar follows the compiler: `#` comments, documentation comments, raw
  strings, `${}` only in backquoted strings, character literals, number suffixes, and
  every keyword. Words that are not keywords, such as `mut`, `yield`, `owned` and
  `panic`, are no longer coloured.
- Typing `<` or `|` no longer inserts a second one.
- `Adesh: Add Dependency` inserts one line instead of replacing the whole manifest.

### Removed
- `Show Ownership Graph`, `Show Borrow Information`, `Run Borrow Checker` and
  `Validate ADL Manifest`, which did nothing beyond what happens on save or hover, and
  `Create Lockfile Template`, which wrote a lockfile with made-up contents.
- Settings that had no effect: `borrowChecker.*`, `adl.*`, `inlayHints.showBorrowState`
  and `typeAssistance.enabled`.

### Fixed
- The extension compiles again with the client library and TypeScript it depends on.

## [0.3.0] - 2026-09-14

### Added
- **Official Metadata & Deployment Preparation**:
  - Configured official website URL: [adeshlang.org](https://adeshlang.org)
  - Added author metadata (`Ajay Tainwala`) and publisher (`AdeshLang`)
  - Added marketplace categories, gallery banners, badges, and workspace trust capabilities
  - Added `.vscodeignore` optimization for lightweight marketplace distribution
  - Added full `LICENSE` (MIT) and documentation suite
- **ADL (Adesh Dependency Language) Tools**:
  - Interactive commands: `Adesh: Add Dependency`, `Adesh: Create Lockfile Template`, `Adesh: Validate ADL Manifest`
  - Manifest schema validation against `schemas/adl-schema.json`
  - Dedicated syntax highlighting and bracket matching for `.adl` files
- **CFG Borrow Checker Diagnostics**:
  - Semantic token classification for borrowed, owned, moved, and dropped variables
  - Inlay hints for borrow states (`Unborrowed`, `Shared`, `Exclusive`)
  - Automatic diagnostics refresh on save
- **IntelliSense Enhancements**:
  - Enhanced type inference inlay hints
  - Standard library namespace completions (`Crypto`, `TLS`, `HTTP`, `WebSocket`, `IO`, `Math`, `Random`, `Time`, `System`)
  - Toggle commands for completions and diagnostics

## [0.2.0] - 2026-06-15

### Added
- Language Server Protocol (LSP) client over stdio
- Automatic discovery of local and workspace `als` binaries
- Real-time diagnostics for syntax and type errors
- Hover tooltips and Go to Definition support
- Document formatting provider

## [0.1.0] - 2026-01-20

### Added
- Initial release of Adesh Language Support for VS Code
- TextMate grammar syntax highlighting for `.adesh` and `.vy` files
- Language configuration: comments, bracket pairs, and auto-closing quotes
- Basic code snippets for language constructs
