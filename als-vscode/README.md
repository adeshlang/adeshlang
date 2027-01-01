# Adesh for Visual Studio Code

Language support for [Adesh](https://adeshlang.org) source files (`.adesh`,
`.vy`) and package manifests (`.adl`), using the Adesh Language Server (ALS).

## Features

- **Problems as you type**: syntax and type errors, undefined names, members
  that do not exist, wrong argument counts, unresolved imports, unused code.
- **Completion** of members by type, built-ins, standard modules and names from
  other files, with the import added for you. Typing `items.for` turns into a
  loop, and there are snippets for the common constructs.
- **Navigation**: definition, type definition, implementations, references,
  symbols, call and type hierarchy.
- **Refactoring**: rename across files, quick fixes, organize imports,
  formatting.
- **Debugger**: breakpoints with conditions, hit counts and log messages,
  stepping, call stack, variables you can change, watch, and stops at errors.
- **Tests** in the Testing view, with the failure message on the test that
  failed, and a Run action above each test.
- **Run, check and test** from the editor title, or as tasks whose errors go to
  the Problems panel.
- **Compiler stages**: see the AST, HIR, CFG, MIR, VIR, LIR or MLIR of the file
  beside it. The view follows the file when you save.
- **Inlay hints**, **semantic colours** and **hover** with examples.
- **Manifests**: completion, checks and formatting for `adesh.adl`, and a command
  that adds a dependency.

## Getting started

Install [Adesh](https://adeshlang.org), which includes the compiler `adesh` and
the server `als`. If they are in `PATH`, open an `.adesh` file and the status bar
shows **Adesh** once the server runs. Otherwise set `adesh.executablePath` to the
compiler; the server is found next to it.

The language server, debugger, tests, tasks and compiler stages run programs, so they need a
trusted workspace. Highlighting and snippets always work.

## Commands

| Command | What it does |
| --- | --- |
| Adesh: Run File | Runs the file |
| Adesh: Debug File | Runs it in the debugger |
| Adesh: Check File | Type-checks it without running |
| Adesh: Run Tests in File | Runs its tests |
| Adesh: Show Compiler Stage | Shows a stage of the compiler beside the file |
| Adesh: Organize Imports | Sorts imports and removes unused ones |
| Adesh: Format Document | Formats the file |
| Adesh: Add Dependency | Adds an entry to `[dependencies]` in a manifest |
| Adesh: Toggle Inlay Hints, Auto-Completion, Diagnostics | Turns each on or off |
| Adesh: Restart, Stop Language Server, Show Server Output | Server control |

## Debugging

Click beside a line number to set a breakpoint and press F5. This needs no
`launch.json`; add one for arguments or a fixed file:

```json
{
  "version": "0.2.0",
  "configurations": [
    {
      "type": "adesh",
      "request": "launch",
      "name": "Debug main",
      "program": "${workspaceFolder}/src/main.adesh",
      "args": ["--verbose"]
    }
  ]
}
```

`cwd`, `env` and `stopOnEntry` work as well. The debugger runs the program with
the interpreter, whichever engine you use otherwise. It stops only in code of the
main thread, and the program gets no input from a terminal.

## Tasks

```json
{
  "version": "2.0.0",
  "tasks": [
    {
      "type": "adesh",
      "action": "check",
      "file": "src/main.adesh",
      "group": { "kind": "build", "isDefault": true }
    }
  ]
}
```

`action` is `run`, `check` or `test`. A `shell` task that calls `adesh` can use the
problem matcher `$adesh`.

## Settings

All settings start with `adesh.`; the Settings editor lists and describes them.
These are the ones most often needed:

| Setting | Default | |
| --- | --- | --- |
| `executablePath` | `adesh` | The compiler |
| `serverPath` | empty | The server, if it is not next to the compiler or in `PATH` |
| `inlayHints.enabled` | `true` | Types and parameter names inside the code |
| `completion.autoImport` | `true` | Offer names that need an import |
| `typeAssistance.strictMode` | `false` | Report missing type annotations |
| `codeLens.enabled` | `true` | Run actions and counts above declarations |
| `trace.server` | `off` | Log the messages to and from the server |

## Development

```bash
npm ci
npm test
npx vsce package
```

`snippets/adesh.json` is a copy of `als/data/snippets.json`, and the keywords in the
grammar are checked against the compiler, so change those together.

## Links

[Website](https://adeshlang.org) ·
[Source and issues](https://github.com/adeshlang/adeshlang) ·
[Changelog](CHANGELOG.md) · [MIT License](LICENSE)
