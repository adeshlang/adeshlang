const assert = require('node:assert/strict');
const Module = require('node:module');
const path = require('node:path');
const { test } = require('node:test');

/** Enough of the VS Code API for the test explorer to run against. */
function fakeEditor(document) {
    class Collection {
        constructor() { this.map = new Map(); }
        get size() { return this.map.size; }
        get(id) { return this.map.get(id); }
        add(item) { this.map.set(item.id, item); }
        delete(id) { this.map.delete(id); }
        replace(items) { this.map = new Map(items.map(item => [item.id, item])); }
        forEach(visit) { this.map.forEach(visit); }
    }
    const disposable = { dispose() {} };
    const log = [];
    const controller = {
        items: new Collection(),
        createTestItem: (id, label, uri) => ({ id, label, uri, children: new Collection() }),
        createRunProfile(_name, _kind, run) { this.run = run; },
        createTestRun: () => ({
            started() {}, appendOutput() {}, end() { log.push(['end']); },
            passed: item => log.push(['passed', item.label]),
            skipped: item => log.push(['skipped', item.label]),
            failed: (item, message) => log.push(['failed', item.label, message.message]),
            errored: (item, message) => log.push(['errored', item.label, message.message]),
        }),
        ...disposable,
    };
    const vscode = {
        tests: { createTestController: () => controller },
        workspace: {
            isTrusted: true, textDocuments: [document],
            asRelativePath: uri => path.basename(uri.fsPath),
            createFileSystemWatcher: () => ({ onDidCreate() {}, onDidChange() {}, onDidDelete() {}, ...disposable }),
            onDidOpenTextDocument: () => disposable, onDidChangeTextDocument: () => disposable,
        },
        window: { showWarningMessage() {} },
        TestRunProfileKind: { Run: 1 },
        Range: class {}, Location: class {},
        TestMessage: class { constructor(message) { this.message = message; } },
    };
    return { vscode, controller, log };
}

test('tests in the open file are listed, and each gets its own result', async () => {
    const uri = { scheme: 'file', fsPath: __filename, toString: () => 'file:///t.adesh' };
    const source = 'test fn good() { }\ntest fn bad() { }\ntest fn gone() { }';
    const { vscode, controller, log } = fakeEditor({ languageId: 'adesh', uri, getText: () => source });
    const load = Module._load;
    const calls = [];
    Module._load = function (name, ...rest) {
        if (name === 'vscode') { return vscode; }
        if (name === 'child_process') {
            return {
                execFile(command, args, _options, done) {
                    calls.push([command, ...args]);
                    setImmediate(done, { code: 1 }, 'PASS good ... ok (1.00ms)\nFAIL bad ... (1.00ms) - no\n', '');
                    return { kill() {} };
                },
            };
        }
        return load.call(this, name, ...rest);
    };
    try {
        const { registerTestExplorer } = require('../out/testExplorer.js');
        registerTestExplorer({ subscriptions: [] }, () => 'adesh');
    } finally {
        Module._load = load;
    }
    const token = { isCancellationRequested: false, onCancellationRequested: () => ({ dispose() {} }) };
    const file = controller.items.get('file:///t.adesh');
    assert.deepEqual([...file.children.map.values()].map(item => item.label), ['good', 'bad', 'gone']);

    await controller.run({}, token);
    assert.deepEqual(calls, [['adesh', 'test', __filename, '--no-color']]);
    assert.deepEqual(log[0], ['passed', 'good']);
    assert.deepEqual(log[1], ['failed', 'bad', 'no']);
    assert.equal(log[2][0], 'errored', 'a test without a result is not reported as passed');
    assert.deepEqual(log[3], ['end']);

    await controller.run({ include: [file.children.get('file:///t.adesh#good')] }, token);
    assert.deepEqual(calls[1].slice(-3), ['--test-name', 'good', '--exact']);

    const named = id => file.children.get(`file:///t.adesh#${id}`);
    await controller.run({ include: [named('good'), named('bad')] }, token);
    assert.deepEqual(calls.slice(2).map(call => call.at(-2)), ['good', 'bad'], 'only the chosen tests run');
    await controller.run({ exclude: [file] }, token);
    await controller.run({ exclude: [named('good'), named('bad'), named('gone')] }, token);
    assert.equal(calls.length, 4, 'nothing of an excluded file runs');
});
