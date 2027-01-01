# Adesh for Sublime Text

Highlighting for `.adesh` and `.adl` files, and the language server through the
[LSP](https://packagecontrol.io/packages/LSP) package. Needs Sublime Text 4.

## Install

`als` comes with the Adesh download. From a checkout of this repository:

```bash
cargo build -p als
```

builds `target/debug/als`. Put it in `PATH`, or use its full path below.

1. Copy `Adesh.tmLanguage` and `Adl.tmLanguage` to an `Adesh` folder inside the
   one that Preferences > Browse Packages opens.
2. Install the LSP package with Package Control.
3. Merge [`LSP.sublime-settings`](LSP.sublime-settings) into Preferences >
   Package Settings > LSP > Settings. The [ALS README](../als/README.md#settings)
   describes each server setting.

`Adesh.tmLanguage` is written from the VS Code grammar. After changing that one:

```bash
python3 als-sublime/build_syntax.py
```
