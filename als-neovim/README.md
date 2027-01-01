# Adesh for Neovim

[`als.lua`](als.lua) sets up highlighting for `.adesh` and `.adl` files and the
language server. It needs Neovim 0.9 or later and no other plugin; with
`nvim-cmp` installed, completion uses it.

## Install

`als` comes with the Adesh download. From a checkout of this repository:

```bash
cargo build -p als
```

builds `target/debug/als`. Put it in `PATH`, or use its full path below.

Copy `als.lua` to `~/.config/nvim/lua/als.lua` and add to `init.lua`:

```lua
require('als').setup()
```

Options, all of them optional:

```lua
require('als').setup({
  cmd = { '/path/to/als' },      -- default: `als` from PATH
  compiler = '/path/to/adesh',   -- default: `adesh` from PATH
  settings = { inlayHints = { enabled = false } },
  on_attach = function(client, bufnr) end, -- replaces the mappings below
})
```

`settings` replaces the defaults in `als.lua`; the
[ALS README](../als/README.md#settings) describes each one.

## Commands and mappings

`:Adesh run`, `:Adesh check` and `:Adesh test` run the compiler on the current
file in a split.

| Mapping | Action |
| --- | --- |
| `<space>ar` / `<space>ac` / `<space>at` | Run, check, test this file |
| `gd` / `gD` / `gi` / `gy` | Definition, declaration, implementation, type |
| `gr` | References |
| `K` / `<C-k>` | Hover, signature |
| `<space>rn` | Rename |
| `<space>ca` / `<space>oi` | Code action, organize imports |
| `<space>f` | Format |
| `<space>ci` / `<space>co` | Incoming, outgoing calls |

## Debugging

With [nvim-dap](https://github.com/mfussenegger/nvim-dap) installed, `setup()`
adds a configuration for `.adesh` files: set a breakpoint with
`:DapToggleBreakpoint` and start with `:DapContinue`.

## Colours

Moved, dropped and unsafe names get their own look. To change one:

```lua
vim.api.nvim_set_hl(0, '@lsp.type.movedVariable.adesh', { fg = '#888888' })
```

## Test

From the repository root, with Neovim 0.11:

```bash
nvim --headless -u NONE -l als/tests/nvim_smoke.lua
```
