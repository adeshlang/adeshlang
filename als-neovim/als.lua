-- ALS (Adesh Language Server) NeoVim Configuration
-- Production-grade LSP configuration for AdeshLang with full IDE features:
-- - Type-aware auto-completion (IntelliSense)
-- - Inline diagnostics (errors, warnings, hints)
-- - Hover information, go-to-definition, find references
-- - Semantic syntax highlighting
-- - Inlay hints for types and ownership
-- - Signature help
-- - Code formatting
--
-- Installation:
-- 1. Put `als` in PATH. It comes with the Adesh download; from a checkout of
--    the repository, `cargo build -p als` builds it.
-- 2. Copy this file to your NeoVim config or require it from init.lua
-- 3. Ensure `als` binary is in PATH or set `cmd` below to the absolute path

local M = {}

-- ALS configuration
M.als_config = {
  cmd = { 'als' },
  filetypes = { 'adesh', 'adl' },
  root_markers = { 'adesh.adl', '.adesh', '.git' },
  settings = {
    adesh = {
      format = {
        indentSize = 4,
        useTabs = false,
        enable = true,
      },
      unsafe = {
        warnOnUsage = true,
      },
      inlayHints = {
        enabled = true,
        showTypes = true,
        showParameterNames = true,
        showReturnTypes = true,
        showOwnership = true,
      },
      completion = {
        enabled = true,
        includeKeywords = true,
        includeBuiltins = true,
        autoImport = true,
        postfix = true,
        snippets = true,
      },
      diagnostics = {
        enabled = true,
        refreshOnSave = true,
        unusedWarnings = true,
        unreachableWarnings = true,
        arityChecks = true,
        memberChecks = true,
      },
      -- Use native navigation; VS Code-specific lens commands are not registered here.
      codeLens = { enabled = false },
      typeAssistance = {
        showInferredTypes = true,
        strictMode = false,
      },
    },
  },
}

-- Colours for what the server knows about a variable. `default` leaves a
-- colour that your theme or config already set.
M.setup_highlights = function()
  for name, style in pairs({
    movedVariable = { fg = '#808080', strikethrough = true },
    droppedVariable = { fg = '#6A6A6A', strikethrough = true },
    unsafeFunction = { fg = '#FF6B6B' },
  }) do
    style.default = true
    vim.api.nvim_set_hl(0, '@lsp.type.' .. name .. '.adesh', style)
  end
end

-- BEGIN adesh keywords (checked against the compiler by als/tests/catalog.rs)
M.keywords = {
  'type', 'interface', 'struct', 'enum', 'let', 'const', 'fn', 'return', 'if', 'else',
  'elif', 'do', 'while', 'break', 'continue', 'jump', 'extend', 'super', 'on', 'for',
  'in', 'of', 'and', 'or', 'not', 'instanceof', 'typeof', 'class', 'new', 'this',
  'self', 'constructor', 'get', 'set', 'operator', 'import', 'as', 'export', 'from',
  'default', 'try', 'catch', 'throw', 'await', 'spawn', 'match', 'decorator', 'vec',
  'region', 'defer', 'alloc', 'free', 'compile', 'runtime', 'typecheck', 'emit',
  'require', 'proceed', 'test', 'ignore', 'expect_fail',
}
M.modifiers = {
  'abstract', 'sealed', 'static', 'readonly', 'private', 'protected', 'public', 'pub',
  'extends', 'implements', 'extern', 'async', 'raw', 'thread_local', 'atomic', 'share',
  'strong', 'weak', 'unsafe',
}
M.constants = { 'true', 'false', 'null' }
M.types = {
  'int', 'uint', 'Int', 'i8', 'i16', 'i32', 'i64', 'i128', 'u8', 'u16', 'u32', 'u64',
  'u128', 'f32', 'f64', 'float', 'number', 'bigint', 'bool', 'string', 'char',
  'complex', 'void', 'any', 'never',
}
-- END adesh keywords

-- Setup function. Options: `cmd`, `settings`, `capabilities`, `on_attach`, `compiler`.
function M.setup(opts)
  opts = opts or {}
  M.compiler = opts.compiler or M.compiler

  -- Setup highlights
  M.setup_highlights()
  M.setup_debugger()

  -- Default on attach function
  local on_attach = opts.on_attach or function(client, bufnr)
    -- Enable completion triggered by <c-x><c-o>
    vim.bo[bufnr].omnifunc = 'v:lua.vim.lsp.omnifunc'

    -- Key mappings
    local bufopts = { noremap = true, silent = true, buffer = bufnr }

    -- Standard LSP mappings
    vim.keymap.set('n', 'gD', vim.lsp.buf.declaration, bufopts)
    vim.keymap.set('n', 'gd', vim.lsp.buf.definition, bufopts)
    vim.keymap.set('n', 'gy', vim.lsp.buf.type_definition, bufopts)
    vim.keymap.set('n', 'gi', vim.lsp.buf.implementation, bufopts)
    vim.keymap.set('n', 'K', vim.lsp.buf.hover, bufopts)
    vim.keymap.set('n', '<C-k>', vim.lsp.buf.signature_help, bufopts)
    vim.keymap.set('n', '<space>wa', vim.lsp.buf.add_workspace_folder, bufopts)
    vim.keymap.set('n', '<space>wr', vim.lsp.buf.remove_workspace_folder, bufopts)
    vim.keymap.set('n', '<space>wl', function()
      print(vim.inspect(vim.lsp.buf.list_workspace_folders()))
    end, bufopts)
    vim.keymap.set('n', '<space>D', vim.lsp.buf.type_definition, bufopts)
    vim.keymap.set('n', '<space>rn', vim.lsp.buf.rename, bufopts)
    vim.keymap.set('n', '<space>ca', vim.lsp.buf.code_action, bufopts)
    vim.keymap.set('n', 'gr', vim.lsp.buf.references, bufopts)
    vim.keymap.set('n', '<space>f', function()
      vim.lsp.buf.format({ async = true })
    end, bufopts)

    vim.keymap.set('n', '<space>ci', vim.lsp.buf.incoming_calls, bufopts)
    vim.keymap.set('n', '<space>co', vim.lsp.buf.outgoing_calls, bufopts)
    vim.keymap.set('n', '<space>oi', function()
      vim.lsp.buf.code_action({ context = { only = { 'source.organizeImports' } }, apply = true })
    end, bufopts)

    -- Run, check and test this file
    vim.keymap.set('n', '<space>ar', function() M.run('run') end, bufopts)
    vim.keymap.set('n', '<space>ac', function() M.run('check') end, bufopts)
    vim.keymap.set('n', '<space>at', function() M.run('test') end, bufopts)

    -- Show diagnostics on hover
    vim.api.nvim_create_autocmd('CursorHold', {
      buffer = bufnr,
      callback = function()
        local diagnostics_opts = {
          focusable = false,
          close_events = { 'BufLeave', 'CursorMoved', 'InsertEnter', 'FocusLost' },
          border = 'rounded',
          source = 'always',
          prefix = ' ',
          scope = 'cursor',
        }
        vim.diagnostic.open_float(nil, diagnostics_opts)
      end,
    })

    -- Setup inlay hints if available (Neovim 0.10+)
    if client.server_capabilities.inlayHintProvider then
      pcall(function()
        vim.lsp.inlay_hint.enable(true, { bufnr = bufnr })
      end)
    end

    -- Enable document highlighting if supported
    if client.server_capabilities.documentHighlightProvider then
      vim.api.nvim_create_autocmd('CursorHold', {
        buffer = bufnr,
        callback = function()
          vim.lsp.buf.document_highlight()
        end,
      })
      vim.api.nvim_create_autocmd('CursorMoved', {
        buffer = bufnr,
        callback = function()
          vim.lsp.buf.clear_references()
        end,
      })
    end
  end

  -- Get capabilities (with nvim-cmp if available)
  local capabilities = vim.lsp.protocol.make_client_capabilities()
  local has_cmp, cmp_nvim_lsp = pcall(require, 'cmp_nvim_lsp')
  if has_cmp then
    capabilities = cmp_nvim_lsp.default_capabilities(capabilities)
  end

  local settings = opts.settings or M.als_config.settings
  local config = {
    name = 'als',
    cmd = opts.cmd or M.als_config.cmd,
    filetypes = M.als_config.filetypes,
    root_markers = M.als_config.root_markers,
    on_attach = on_attach,
    capabilities = vim.tbl_deep_extend('force', capabilities, opts.capabilities or {}),
    settings = settings,
    init_options = settings,
  }
  if vim.lsp.config then
    -- Neovim 0.11 and later
    vim.lsp.config('als', config)
    vim.lsp.enable('als')
  else
    vim.api.nvim_create_autocmd('FileType', {
      pattern = config.filetypes,
      group = vim.api.nvim_create_augroup('als_start', { clear = true }),
      callback = function(event)
        local file = vim.api.nvim_buf_get_name(event.buf)
        if file == '' then return end
        local marker = vim.fs.find(config.root_markers, { path = vim.fs.dirname(file), upward = true })[1]
        vim.lsp.start(vim.tbl_extend('force', config, {
          root_dir = marker and vim.fs.dirname(marker) or vim.fs.dirname(file),
        }), { bufnr = event.buf })
      end,
    })
  end
  vim.api.nvim_create_user_command('Adesh', function(command)
    M.run(command.args ~= '' and command.args or 'run')
  end, { nargs = '?', complete = function() return { 'run', 'check', 'test' } end })

  -- Setup filetype detection
  vim.filetype.add({
    extension = {
      adesh = 'adesh',
      vy = 'adesh',
      adl = 'adl',
    },
    filename = {
      ['adesh.adl'] = 'adl',
      ['adesh.lock.adl'] = 'adl',
    },
  })

  -- Setup diagnostic configuration
  vim.diagnostic.config({
    virtual_text = {
      prefix = '●',
      spacing = 4,
    },
    signs = true,
    underline = true,
    update_in_insert = true,
    severity_sort = true,
    float = {
      border = 'rounded',
      source = 'always',
      header = '',
      prefix = '',
    },
  })

  -- Setup syntax highlighting additions
  M.setup_syntax()
end

-- Runs `adesh run|check|test` on the current file in a split below.
M.compiler = 'adesh'
function M.run(action)
  if not vim.tbl_contains({ 'run', 'check', 'test' }, action) then
    vim.notify('Adesh: expected run, check or test', vim.log.levels.ERROR)
    return
  end
  local file = vim.api.nvim_buf_get_name(0)
  if file == '' then
    vim.notify('Adesh: save the file first', vim.log.levels.ERROR)
    return
  end
  vim.cmd.write()
  vim.cmd('botright 12new')
  vim.fn.termopen({ M.compiler, action, file }, { cwd = vim.fn.fnamemodify(file, ':h') })
  vim.cmd.startinsert()
end

-- Setup additional syntax patterns
-- Debugging with nvim-dap, if that is installed.
function M.setup_debugger()
  local found, dap = pcall(require, 'dap')
  if not found then return end
  dap.adapters.adesh = { type = 'executable', command = M.compiler, args = { 'debug-adapter' } }
  dap.configurations.adesh = dap.configurations.adesh or {
    { type = 'adesh', request = 'launch', name = 'Debug this file', program = '${file}', cwd = '${workspaceFolder}' },
  }
end

function M.setup_syntax()
  local group_id = vim.api.nvim_create_augroup('adesh_syntax', { clear = true })
  vim.api.nvim_create_autocmd('FileType', {
    group = group_id,
    pattern = { 'adesh', 'adl' },
    callback = function(event) vim.bo[event.buf].syntax = event.match end,
  })
  -- Neovim clears the syntax on the same event, in an order that depends on
  -- when this file was loaded, so the rules are added once it has finished.
  local function on_syntax(name, define)
    vim.api.nvim_create_autocmd('Syntax', {
      group = group_id,
      pattern = name,
      callback = function(event)
        vim.schedule(function()
          if not vim.api.nvim_buf_is_valid(event.buf) then return end
          vim.api.nvim_buf_call(event.buf, function()
            if vim.bo.syntax ~= name then return end
            vim.cmd('syn clear')
            define()
            vim.b.current_syntax = name
          end)
        end)
      end,
    })
  end

  on_syntax('adesh', function()
    local function words(group, list, link)
      vim.cmd('syn keyword ' .. group .. ' ' .. table.concat(list, ' '))
      vim.cmd('hi def link ' .. group .. ' ' .. link)
    end
    vim.opt_local.commentstring = '// %s'
    vim.cmd([[syn iskeyword @,48-57,_]])

    -- A later match wins over an earlier one at the same place.
    vim.cmd([[syn match adeshOperator /[-+*\/%=!<>|&?:^~]\+/]])
    vim.cmd([[syn match adeshTypeName /\<[A-Z]\w*\>/]])
    vim.cmd([[syn match adeshFunction /\<\h\w*\ze\s*(/]])
    vim.cmd([[syn match adeshNumber /\<\%(0[xX][0-9A-Fa-f_]\+\|0[bB][01_]\+\|0[oO][0-7_]\+\|\d[0-9_]*\%(\.\d[0-9_]*\)\?\%([eE][+-]\?[0-9_]\+\)\?\)\%([iu]\%(8\|16\|32\|64\|128\)\|f\%(32\|64\)\|n\|j\)\?\>/]])
    vim.cmd([[syn match adeshDecorator /@\h\w*/]])

    words('adeshKeyword', M.keywords, 'Keyword')
    words('adeshModifier', M.modifiers, 'StorageClass')
    words('adeshConstant', M.constants, 'Constant')
    words('adeshType', M.types, 'Type')
    -- A member may be named like a keyword: `value.type`. Keywords win over
    -- matches, so the dot is part of this one.
    vim.cmd([[syn match adeshMember /\.\@1<!?\?\.\h\w*/]])

    vim.cmd([[syn match adeshEscape /\\\%(x\x\{2}\|u{\x\+}\|u\x\{4}\|.\)/ contained]])
    vim.cmd([[syn region adeshString start=/"/ skip=/\\./ end=/"/ contains=adeshEscape]])
    vim.cmd([[syn region adeshString start=/\<[rR]\z(#*\)"/ end=/"\z1/]])
    vim.cmd([[syn match adeshString /'\%(\\[^']\+\|[^'\\]\)'/]])
    vim.cmd([[syn region adeshInterpolation matchgroup=Delimiter start=/\${/ end=/}/ contained contains=TOP]])
    vim.cmd([[syn region adeshString start=/`/ skip=/\\./ end=/`/ contains=adeshEscape,adeshInterpolation]])
    vim.cmd([[syn match adeshComment /\/\/.*$/ contains=@Spell]])
    vim.cmd([=[syn match adeshComment /#\[\@!.*$/ contains=@Spell]=])
    vim.cmd([[syn region adeshComment start=/\/\*/ end=/\*\// contains=@Spell]])

    for group, link in pairs({
      adeshOperator = 'Operator', adeshTypeName = 'Type', adeshFunction = 'Function',
      adeshNumber = 'Number', adeshDecorator = 'PreProc', adeshMember = 'Identifier',
      adeshEscape = 'SpecialChar', adeshString = 'String', adeshComment = 'Comment',
    }) do
      vim.cmd('hi def link ' .. group .. ' ' .. link)
    end
  end)

  -- ADL (Adesh Package Manifest) syntax highlighting
  on_syntax('adl', function()
    -- Comments
    vim.cmd([[syn match adlCommentLine /\/\/.*$/]])
    vim.cmd([[syn match adlCommentHash /#.*$/]])
    vim.cmd([[syn region adlCommentBlock start=/\/\*/ end=/\*\//]])
    vim.cmd([[hi def link adlCommentLine Comment]])
    vim.cmd([[hi def link adlCommentHash Comment]])
    vim.cmd([[hi def link adlCommentBlock Comment]])

    -- Section headers [section]
    vim.cmd([[syn match adlSection /^\s*\[\h\w*\(-\w*\)*\]/]])
    vim.cmd([[hi def link adlSection PreProc]])

    -- Lock block keyword
    vim.cmd([[syn keyword adlLock lock]])
    vim.cmd([[hi def link adlLock Keyword]])

    -- Confidential block keyword
    vim.cmd([[syn keyword adlConfidential confidential]])
    vim.cmd([[hi def link adlConfidential Keyword]])

    -- Import / let / const / if / else keywords
    vim.cmd([[syn keyword adlImport import]])
    vim.cmd([[syn keyword adlDecl let const]])
    vim.cmd([[syn keyword adlCond if else]])
    vim.cmd([[hi def link adlImport Include]])
    vim.cmd([[hi def link adlDecl Statement]])
    vim.cmd([[hi def link adlCond Conditional]])

    -- Typed value prefixes
    vim.cmd([[syn keyword adlTypedVal path url duration version]])
    vim.cmd([[hi def link adlTypedVal Keyword]])

    -- Booleans and null
    vim.cmd([[syn keyword adlBool true false]])
    vim.cmd([[syn keyword adlNull null]])
    vim.cmd([[hi def link adlBool Boolean]])
    vim.cmd([[hi def link adlNull Constant]])

    -- Version requirements (^1.0.0, ~1.0.0, etc.)
    vim.cmd([[syn match adlVersion /\(\^\|\~\|>=\|<=\|>\|<\|=\)\?\s*\d\+\.\d\+\.\d\+\([-.+][a-zA-Z0-9.+-]\+\)\?/]])
    vim.cmd([[hi def link adlVersion Special]])

    -- Strings
    vim.cmd([[syn region adlString start=/"/ skip=/\\"/ end=/"/]])
    vim.cmd([[hi def link adlString String]])

    -- Numbers
    vim.cmd([[syn match adlNumber /\<-\?\d\+\(\.\d\+\)\?\([eE][+-]\?\d\+\)\?\>/]])
    vim.cmd([[hi def link adlNumber Number]])

    -- Property keys (key =)
    vim.cmd([[syn match adlKey /^\s*\h\w*\(-\w*\)*\ze\s*=/]])
    vim.cmd([[hi def link adlKey Identifier]])

    -- Known section names as keywords
    vim.cmd([[syn keyword adlSectionName project compiler dependencies scripts workspace contained]])
    vim.cmd([[hi def link adlSectionName Type]])

    -- Punctuation
    vim.cmd([[syn match adlOperator /=/]])
    vim.cmd([=[syn match adlPunct /[,{}\[\]]/]=])
    vim.cmd([[hi def link adlOperator Operator]])
    vim.cmd([[hi def link adlPunct Delimiter]])
  end)
end

-- Custom diagnostic signs for borrow errors
function M.setup_diagnostic_signs()
  local signs = {
    { name = 'DiagnosticSignError', text = '✗' },
    { name = 'DiagnosticSignWarn', text = '⚠' },
    { name = 'DiagnosticSignHint', text = '➤' },
    { name = 'DiagnosticSignInfo', text = 'ℹ' },
  }

  for _, sign in ipairs(signs) do
    vim.fn.sign_define(sign.name, { text = sign.text, texthl = sign.name })
  end
end

return M
