/** Adesh tests in the Testing view. */

import { execFile } from 'child_process';
import * as path from 'path';
import * as vscode from 'vscode';
import { findTests, parseTestOutput } from './testing';

const FILES = '**/*.{adesh,vy}';
const EXCLUDED = '**/{node_modules,target,.git}/**';

export function registerTestExplorer(context: vscode.ExtensionContext, compiler: () => string): void {
    const controller = vscode.tests.createTestController('adesh', 'Adesh');
    const watcher = vscode.workspace.createFileSystemWatcher(FILES);
    context.subscriptions.push(controller, watcher);

    const update = (uri: vscode.Uri, text: string) => {
        const found = findTests(text);
        if (!found.length) {
            controller.items.delete(uri.toString());
            return;
        }
        const file = controller.items.get(uri.toString())
            ?? controller.createTestItem(uri.toString(), vscode.workspace.asRelativePath(uri), uri);
        file.children.replace(found.map(test => {
            const item = controller.createTestItem(`${uri.toString()}#${test.name}`, test.name, uri);
            const end = test.character + test.name.split('::').at(-1)!.length;
            item.range = new vscode.Range(test.line, test.character, test.line, end);
            return item;
        }));
        controller.items.add(file);
    };
    const read = async (uri: vscode.Uri) => {
        try {
            update(uri, new TextDecoder().decode(await vscode.workspace.fs.readFile(uri)));
        } catch {
            controller.items.delete(uri.toString());
        }
    };
    const isOpen = (uri: vscode.Uri) => vscode.workspace.textDocuments.some(d => d.uri.toString() === uri.toString());
    const fromDocument = (document: vscode.TextDocument) => {
        if (document.languageId === 'adesh' && document.uri.scheme === 'file') {
            update(document.uri, document.getText());
        }
    };

    controller.resolveHandler = async item => {
        if (item) { return; }
        const files = await vscode.workspace.findFiles(FILES, EXCLUDED);
        await Promise.all(files.filter(uri => !isOpen(uri)).map(read));
    };
    controller.refreshHandler = () => controller.resolveHandler!(undefined);
    vscode.workspace.textDocuments.forEach(fromDocument);
    context.subscriptions.push(
        vscode.workspace.onDidOpenTextDocument(fromDocument),
        vscode.workspace.onDidChangeTextDocument(change => fromDocument(change.document)),
        watcher.onDidCreate(read),
        watcher.onDidChange(uri => { if (!isOpen(uri)) { void read(uri); } }),
        watcher.onDidDelete(uri => controller.items.delete(uri.toString())),
    );

    const run = async (request: vscode.TestRunRequest, token: vscode.CancellationToken) => {
        if (!vscode.workspace.isTrusted) {
            void vscode.window.showWarningMessage('Trust this workspace before running Adesh tests.');
            return;
        }
        const excluded = new Set(request.exclude?.map(item => item.id));
        const chosen: vscode.TestItem[] = [];
        (request.include ?? childrenOf(controller.items)).forEach(item => {
            if (excluded.has(item.id) || (item.parent && excluded.has(item.parent.id))) { return; }
            chosen.push(...(item.children.size ? childrenOf(item.children) : [item]));
        });
        const byFile = new Map<string, vscode.TestItem[]>();
        for (const item of chosen.filter(item => item.uri && !excluded.has(item.id))) {
            const file = item.uri!.fsPath;
            byFile.set(file, [...(byFile.get(file) ?? []), item]);
        }

        const session = controller.createTestRun(request);
        // The compiler runs one test or the whole file.
        const runs = [...byFile].flatMap(([file, items]) => {
            const all = controller.items.get(items[0].uri!.toString())?.children.size;
            return items.length === all ? [{ file, items, isWhole: true }]
                : items.map(item => ({ file, items: [item], isWhole: false }));
        });
        for (const { file, items, isWhole } of runs) {
            if (token.isCancellationRequested) { break; }
            const document = vscode.workspace.textDocuments.find(d => d.uri.fsPath === file);
            if (document?.isDirty) { await document.save(); }
            items.forEach(item => session.started(item));
            const args = ['test', file, '--no-color'];
            if (!isWhole) { args.push('--test-name', items[0].label, '--exact'); }
            const { output, error } = await execute(compiler(), args, path.dirname(file), token);
            session.appendOutput(output.replace(/\r?\n/g, '\r\n'));
            if (token.isCancellationRequested) {
                items.forEach(item => session.skipped(item));
                break;
            }
            const results = new Map(parseTestOutput(output).map(result => [result.name, result]));
            for (const item of items) {
                const result = results.get(item.label);
                if (!result) {
                    session.errored(item, new vscode.TestMessage(
                        error ?? (output.trim() || 'The compiler did not report a result for this test.')));
                } else if (result.status === 'passed') {
                    session.passed(item, result.milliseconds);
                } else if (result.status === 'skipped') {
                    session.skipped(item);
                } else {
                    const message = new vscode.TestMessage(result.message ?? 'Failed');
                    if (item.uri && item.range) { message.location = new vscode.Location(item.uri, item.range); }
                    session.failed(item, message, result.milliseconds);
                }
            }
        }
        session.end();
    };
    controller.createRunProfile('Run', vscode.TestRunProfileKind.Run, run, true);
}

function childrenOf(items: vscode.TestItemCollection): vscode.TestItem[] {
    const all: vscode.TestItem[] = [];
    items.forEach(item => all.push(item));
    return all;
}

/** Runs the compiler and keeps whatever it printed, also when it fails. */
export function execute(
    command: string,
    args: string[],
    cwd: string,
    token?: vscode.CancellationToken,
): Promise<{ output: string; error?: string }> {
    return new Promise(resolve => {
        const child = execFile(command, args, { cwd, maxBuffer: 64 * 1024 * 1024 }, (failure, stdout, stderr) => {
            cancel?.dispose();
            const missing = failure && typeof failure.code === 'string';
            resolve({
                output: stdout + stderr,
                error: missing ? `Could not run \`${command}\`: ${failure.message}. Set "adesh.executablePath".` : undefined,
            });
        });
        const cancel = token?.onCancellationRequested(() => child.kill());
    });
}
