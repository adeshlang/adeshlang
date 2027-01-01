# Adesh for Helix

Language server support for [Helix](https://helix-editor.com/): diagnostics,
completion, hover, go to definition, references, rename, symbols, code actions,
formatting and inlay hints.

Helix colours code with tree-sitter, and there is no tree-sitter grammar for
Adesh yet, so files are not syntax highlighted.

## Install

`als` comes with the Adesh download. From a checkout of this repository:

```bash
cargo build -p als
```

builds `target/debug/als`. Put it in `PATH`, or use its full path below.

Merge [`languages.toml`](languages.toml) into `~/.config/helix/languages.toml`,
then check the setup:

```bash
hx --health adesh
```

Every server setting in that file is described in the
[ALS README](../als/README.md#settings).

## Debugging

The file also sets up Helix's debugger, which Helix calls experimental: `<space>gb`
sets a breakpoint and `<space>gl` starts. It asks for the file to run. `adesh` has
to be in `PATH`.

If nothing happens when you open a file, read `~/.cache/helix/helix.log`.
