# Adesh Language Server (ALS)

The [Language Server Protocol](https://microsoft.github.io/language-server-protocol/)
server for Adesh source files (`.adesh`, `.vy`) and package manifests (`.adl`).
Adesh Studio and the editor integrations below use it. It is part of the Adesh
download.

It runs the compiler's own lexer, parser, type checker and semantic index, and
takes the names of keywords, decorators, built-in functions, modules and methods
from the compiler and runtime, so an editor offers what the language has.

## What it provides

- **Diagnostics**: syntax and type errors, undefined names, members that do not
  exist, wrong argument counts, unresolved imports, modules that cannot be
  imported by name, missing interface methods, assignment to constants, unused
  variables and imports, unreachable code, `unsafe` blocks.
- **Completion**: members by type, names in scope, keywords, built-ins, standard
  modules with their import, names from other files with their import,
  decorators after `@`, types where a type goes, postfix templates
  (`items.for`), and snippets.
- **Hover** with signatures, types and examples; **signature help**.
- **Navigation**: definition, type definition, implementation, references,
  document and workspace symbols, call and type hierarchy, highlights, links.
- **Changes**: rename, which follows imports and types and refuses when a use is
  unclear or the new name is taken, linked editing, formatting, organize
  imports, and quick fixes such as adding an import or the suggested name.
- **Semantic tokens**, **inlay hints**, **code lenses**, folding and selection
  ranges.

## Build

```bash
cargo build -p als
```

writes `target/debug/als`. The server talks over stdin and stdout and has no
command line of its own; an editor starts it.

## Editors

| Editor | Setup |
| --- | --- |
| Adesh Studio | Built in |
| VS Code | [`als-vscode`](../als-vscode/README.md) |
| Neovim | [`als-neovim`](../als-neovim/README.md) |
| Emacs | [`als-emacs`](../als-emacs/README.md) |
| Helix | [`als-helix`](../als-helix/README.md) |
| Sublime Text | [`als-sublime`](../als-sublime/README.md) |

Any other client: start `als`, and send the settings as `initializationOptions`
or with `workspace/didChangeConfiguration`, with or without an outer `adesh` key.

## Settings

| Setting | Default | Effect |
| --- | --- | --- |
| `format.enable` | `true` | Formatting |
| `format.indentSize` | `4` | Spaces for one level |
| `format.useTabs` | `false` | Indent with tabs |
| `completion.enabled` | `true` | Completion |
| `completion.includeKeywords` | `true` | Keywords |
| `completion.includeBuiltins` | `true` | Built-in functions and standard modules |
| `completion.autoImport` | `true` | Names from other files, adding the import |
| `completion.postfix` | `true` | Templates after a value |
| `completion.snippets` | `true` | Whole constructs such as `class` and `try` |
| `diagnostics.enabled` | `true` | All diagnostics |
| `diagnostics.refreshOnSave` | `true` | Check again on save |
| `diagnostics.unusedWarnings` | `true` | Unused variables and imports |
| `diagnostics.unreachableWarnings` | `true` | Code that cannot run |
| `diagnostics.arityChecks` | `true` | Wrong number of arguments |
| `diagnostics.memberChecks` | `true` | Members that do not exist |
| `unsafe.warnOnUsage` | `true` | Mark `unsafe` blocks |
| `inlayHints.enabled` | `true` | Inlay hints |
| `inlayHints.showTypes` | `true` | Inferred types |
| `inlayHints.showParameterNames` | `true` | Parameter names at calls |
| `inlayHints.showReturnTypes` | `true` | Inferred return types |
| `inlayHints.showOwnership` | `true` | `share`, `strong` and `weak` |
| `inlayHints.maxLength` | `32` | Longest hint, in characters |
| `typeAssistance.showInferredTypes` | `true` | Types of unannotated variables |
| `typeAssistance.strictMode` | `false` | Report missing annotations |
| `codeLens.enabled` | `true` | Code lenses |
| `codeLens.references` | `true` | How often a declaration is used |
| `codeLens.implementations` | `true` | How many classes implement an interface |
| `codeLens.runTests` | `true` | Run above tests and `main` |

The run lenses call commands of the VS Code extension and of Studio. Turn
`codeLens.enabled` off in a client that does not define them.

## Keeping the names current

After changing keywords, built-ins or modules:

```bash
cargo run -p als --example language_catalog
```

`tests/catalog.rs` fails while `data/language_catalog.json` is out of date, when a
keyword has no description in `src/reference.rs`, when an example or snippet does
not parse, and when the keyword list of an editor differs from the compiler's.
`data/snippets.json` is the source of `als-vscode/snippets/adesh.json`.

## Test

```bash
cargo test -p als
```

To rename every name of some programs and see that none of them changes meaning:

```bash
cargo run -p als --example rename_check -- examples/hello.adesh
```
