# Adesh for Emacs

[`adesh-mode.el`](adesh-mode.el) provides `adesh-mode` and, for package
manifests, `adl-mode`: highlighting, indentation, comments, imenu, and the
language server through Eglot or lsp-mode. Needs Emacs 27.1 or later.

## Install

`als` comes with the Adesh download. From a checkout of this repository:

```bash
cargo build -p als
```

builds `target/debug/als`. Put it in `PATH`, or use its full path below.

Then, in your init file:

```elisp
(add-to-list 'load-path "/path/to/als-emacs")
(require 'adesh-mode)
```

The mode starts Eglot or lsp-mode by itself when one of them is loaded. Eglot
is part of Emacs 29:

```elisp
(require 'eglot)
```

If `als` is not in `PATH`, set this before loading the mode:

```elisp
(setq adesh-lsp-server-command '("/path/to/als"))
```

## Debugging

With [dape](https://github.com/svaante/dape) installed, `M-x dape` offers the
configuration `adesh`, which debugs the current file. `adesh-executable` names the
compiler if it is not in `PATH`.

## Settings

`adesh-lsp-settings` holds the server settings, which the
[ALS README](../als/README.md#settings) describes.
