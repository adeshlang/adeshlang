-- Run from the repository root:
-- nvim --headless -u NONE -l als/tests/nvim_smoke.lua
local root = vim.fn.getcwd()
local module = dofile(root .. '/als-neovim/als.lua')
module.setup_highlights()
module.setup_syntax()
vim.bo.filetype = 'adl'
assert(vim.v.errmsg == '', vim.v.errmsg)
assert(module.als_config.settings.adesh.completion.autoImport)
assert(module.als_config.settings.adesh.inlayHints.showParameterNames)
-- Every group the syntax uses, at a place where it must apply.
vim.cmd.enew()
vim.api.nvim_buf_set_lines(0, 0, -1, false, {
  'class User { name: string; }',
  'let x = a.type + 0xFFu8; # note',
  'let t = `a ${f(1)} b`; // note',
  "let c = 'x'; let r = r\"\\d\"; let n = true;",
})
vim.cmd('syntax on')
vim.bo.filetype = 'adesh'
vim.wait(200, function() return vim.b.current_syntax == 'adesh' end)
local function group(line, text)
  local at = vim.api.nvim_buf_get_lines(0, line - 1, line, true)[1]:find(text, 1, true)
  return vim.fn.synIDattr(vim.fn.synID(line, at, 1), 'name')
end
for _, case in ipairs({
  { 1, 'class', 'adeshKeyword' }, { 1, 'User', 'adeshTypeName' }, { 1, 'string', 'adeshType' },
  { 2, 'type', 'adeshMember' }, { 2, '0xFF', 'adeshNumber' }, { 2, '# note', 'adeshComment' },
  { 3, 'a $', 'adeshString' }, { 3, 'f(1)', 'adeshFunction' }, { 3, ' b`', 'adeshString' },
  { 3, '// note', 'adeshComment' }, { 4, "'x'", 'adeshString' }, { 4, 'r"', 'adeshString' },
  { 4, 'true', 'adeshConstant' },
}) do
  local found = group(case[1], case[2])
  assert(found == case[3], case[2] .. ' is ' .. found .. ', not ' .. case[3])
end
vim.bo.modified = false
local filename = vim.fn.tempname() .. '.adesh'
vim.fn.writefile({ 'class User {', '    name: string;', '}', 'let u: User = User();', 'u.na' }, filename)
vim.cmd.edit(vim.fn.fnameescape(filename))
vim.bo.filetype = 'adesh'
assert(vim.v.errmsg == '', vim.v.errmsg)
local bufnr = vim.api.nvim_get_current_buf()
local binary = root .. '/target/debug/als' .. (vim.fn.has('win32') == 1 and '.exe' or '')
local id = vim.lsp.start({
  name = 'als-smoke',
  cmd = { binary },
  root_dir = vim.fn.fnamemodify(filename, ':h'),
  init_options = { diagnostics = { enabled = false }, codeLens = { enabled = false } },
})
local function run()
  assert(id, 'LSP client started')
  local client = vim.lsp.get_client_by_id(id)
  assert(vim.wait(15000, function() return client.initialized end, 20), 'initialize completed')
  assert(client.server_capabilities.typeDefinitionProvider)
  local function request(method, params)
    local result, err = client:request_sync(method, params, 10000, bufnr)
    assert(result and not result.err, vim.inspect(err or result))
    return result.result
  end
  local uri = vim.uri_from_bufnr(bufnr)
  local items = request('textDocument/completion', {
    textDocument = { uri = uri }, position = { line = 4, character = 4 },
  })
  assert(vim.iter(items):any(function(item) return item.label == 'name' end), vim.inspect(items))
  local hover = request('textDocument/hover', {
    textDocument = { uri = uri }, position = { line = 3, character = 4 },
  })
  assert(hover.contents.value:find('User', 1, true), vim.inspect(hover))
  local ty = request('textDocument/typeDefinition', {
    textDocument = { uri = uri }, position = { line = 3, character = 4 },
  })
  assert(ty.uri == uri and ty.range.start.line == 0, vim.inspect(ty))
  print('PASS: Neovim initialize, completion, hover, type definition')
end
local ok, err = pcall(run)
if id then vim.lsp.stop_client(id, true) end
vim.fn.delete(filename)
if not ok then error(err) end
vim.cmd.quitall({ bang = true })
