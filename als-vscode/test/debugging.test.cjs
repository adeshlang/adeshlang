const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');

function load() {
    const found = { commands: new Map(), started: [], saved: 0, warnings: [] };
    const uri = { fsPath: path.resolve('work', 'src', 'main.adesh') };
    const folder = { uri: { fsPath: path.resolve('work') } };
    const vscode = {
        window: {
            activeTextEditor: { document: { languageId: 'adesh', uri } },
            showErrorMessage(text) { found.warnings.push(text); },
            showWarningMessage(text) { found.warnings.push(text); },
        },
        workspace: {
            isTrusted: true,
            getWorkspaceFolder: () => folder,
            async openTextDocument() { return { isDirty: true, async save() { found.saved++; } }; },
        },
        commands: { registerCommand(name, run) { found.commands.set(name, run); } },
        debug: {
            registerDebugConfigurationProvider(type, provider) { found.provider = provider; },
            registerDebugAdapterDescriptorFactory(type, factory) { found.factory = factory; },
            async startDebugging(_folder, config) { found.started.push(config); },
        },
        DebugAdapterExecutable: class { constructor(command, args) { Object.assign(this, { command, args }); } },
        Uri: { parse: () => uri },
    };
    const exports = {};
    vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../out/debugging.js'), 'utf8'), {
        exports, require: name => name === 'vscode' ? vscode : require(name),
    });
    exports.registerDebugger({ subscriptions: [] }, () => '/opt/adesh');
    return { ...found, found, vscode, uri, folder };
}

test('the adapter is the configured compiler', () => {
    const { factory } = load();
    const adapter = factory.createDebugAdapterDescriptor();
    assert.equal(adapter.command, '/opt/adesh');
    assert.deepEqual(Array.from(adapter.args), ['debug-adapter']);
});

test('F5 without launch.json debugs the open file', () => {
    const { provider, uri, folder, vscode } = load();
    const config = provider.resolveDebugConfiguration(folder, {});
    assert.equal(config.program, uri.fsPath);
    assert.equal(config.type, 'adesh');
    assert.equal(config.request, 'launch');
    vscode.window.activeTextEditor = undefined;
    assert.equal(provider.resolveDebugConfiguration(folder, {}), undefined);
});

test('a relative program and the folder are completed', () => {
    const { provider, folder } = load();
    const given = { type: 'adesh', request: 'launch', program: 'a.adesh', args: ['x'] };
    const config = provider.resolveDebugConfigurationWithSubstitutedVariables(folder, given);
    assert.equal(config.program, path.join(folder.uri.fsPath, 'a.adesh'));
    assert.equal(config.cwd, folder.uri.fsPath);
    assert.deepEqual(Array.from(config.args), ['x']);
});

test('the command saves the file, and needs trust', async () => {
    const { found, vscode, uri } = load();
    await found.commands.get('adesh.debugFile')(uri);
    assert.equal(found.saved, 1);
    assert.equal(found.started[0].program, uri.fsPath);
    vscode.workspace.isTrusted = false;
    await found.commands.get('adesh.debugFile')(uri);
    assert.equal(found.started.length, 1);
    assert.match(found.warnings[0], /Trust/);
});

test('the manifest offers what the adapter takes', () => {
    const { contributes } = require('../package.json');
    assert.deepEqual(contributes.breakpoints, [{ language: 'adesh' }]);
    const [debuggers] = contributes.debuggers;
    assert.deepEqual(Object.keys(debuggers.configurationAttributes.launch.properties),
        ['program', 'args', 'cwd', 'env', 'stopOnEntry']);
});
