/**
 * Adesh Language Support — VS Code Extension
 *
 * Production-grade language client that connects to the Adesh Language Server (ALS).
 * Features:
 * - Automatic server discovery (config path → workspace build → PATH)
 * - Status bar indicator showing server state
 * - Inline diagnostics (errors, warnings, hints) like TypeScript/JavaScript
 * - Type-aware auto-completion (IntelliSense) with recommendations on every keystroke
 * - Hover info, go-to-definition, find references, rename, formatting
 * - Semantic syntax highlighting, inlay hints, signature help
 */

import * as path from 'path';
import * as fs from 'fs';
import * as vscode from 'vscode';
import {
    LanguageClient,
    LanguageClientOptions,
    ServerOptions,
    TransportKind,
    State,
} from 'vscode-languageclient/node';
import { registerCompilerStages } from './compilerStages';
import { registerDebugger } from './debugging';
import { registerTestExplorer } from './testExplorer';

let client: LanguageClient | undefined;
let serverStarting = false;
let statusBarItem: vscode.StatusBarItem | undefined;
let outputChannel: vscode.LogOutputChannel | undefined;

/**
 * Create or update the status bar item.
 */
function createStatusBar(): vscode.StatusBarItem {
    if (!statusBarItem) {
        statusBarItem = vscode.window.createStatusBarItem(
            vscode.StatusBarAlignment.Right,
            50
        );
        statusBarItem.command = 'adesh.showOutput';
        statusBarItem.show();
    }
    return statusBarItem;
}

/**
 * Update the status bar to reflect the current server state.
 */
function updateStatusBar(state: 'starting' | 'running' | 'stopped' | 'error', detail?: string) {
    const bar = createStatusBar();
    switch (state) {
        case 'starting':
            bar.text = '$(loading~spin) Adesh: Starting...';
            bar.tooltip = 'Adesh Language Server is starting';
            bar.backgroundColor = undefined;
            break;
        case 'running':
            bar.text = '$(check) Adesh';
            bar.tooltip = `Adesh Language Server ${detail ?? ''} is running`.replace('  ', ' ');
            bar.backgroundColor = undefined;
            break;
        case 'stopped':
            bar.text = '$(circle-outline) Adesh';
            bar.tooltip = 'Adesh Language Server is stopped';
            bar.backgroundColor = undefined;
            break;
        case 'error':
            bar.text = '$(error) Adesh';
            bar.tooltip = detail || 'Adesh Language Server error';
            bar.backgroundColor = new vscode.ThemeColor('statusBarItem.errorBackground');
            break;
    }
}

/**
 * Search for the ALS binary in common locations.
 * Order of preference:
 * 1. User-configured `adesh.serverPath`
 * 2. Next to a configured `adesh.executablePath`, where the download puts it
 * 3. A build of the compiler repository in the workspace
 * 4. `als` in PATH (system PATH lookup)
 */
function findServerExecutable(): { command: string; args?: string[] } | undefined {
    const config = vscode.workspace.getConfiguration('adesh');
    const configuredPath = config.get<string>('serverPath', '');

    // 1. User-configured path
    if (configuredPath && configuredPath.trim().length > 0) {
        if (fs.existsSync(configuredPath)) {
            return { command: configuredPath };
        }
        // Even if the file doesn't exist yet, respect the user's setting
        // (they might be running on a different platform or have it in a non-standard location)
        return { command: configuredPath };
    }

    const name = process.platform === 'win32' ? 'als.exe' : 'als';
    const beside = path.join(path.dirname(compilerPath()), name);
    if (path.isAbsolute(beside) && fs.existsSync(beside)) { return { command: beside }; }

    // 3. Look in workspace folders
    const workspaceFolders = vscode.workspace.workspaceFolders;
    if (workspaceFolders) {
        for (const folder of workspaceFolders) {
            const folderPath = folder.uri.fsPath;
            for (const profile of ['release', 'debug']) {
                const binary = path.join(folderPath, 'target', profile, process.platform === 'win32' ? 'als.exe' : 'als');
                if (fs.existsSync(binary)) { return { command: binary }; }
            }
            const releasePath = path.join(folderPath, 'als', 'target', 'release', 'als');
            const debugPath = path.join(folderPath, 'als', 'target', 'debug', 'als');

            // On Windows, check for .exe extension
            const releaseExe = process.platform === 'win32' ? releasePath + '.exe' : releasePath;
            const debugExe = process.platform === 'win32' ? debugPath + '.exe' : debugPath;

            if (fs.existsSync(releaseExe)) {
                return { command: releaseExe };
            }
            if (fs.existsSync(releasePath)) {
                return { command: releasePath };
            }
            if (fs.existsSync(debugExe)) {
                return { command: debugExe };
            }
            if (fs.existsSync(debugPath)) {
                return { command: debugPath };
            }
        }
    }

    // Also check if the extension is installed alongside the repo (common dev setup)
    // Walk up from the extension directory to find als/target
    const extensionDir = path.join(__dirname, '..', '..');
    for (const profile of ['release', 'debug']) {
        const binary = path.join(extensionDir, 'target', profile, process.platform === 'win32' ? 'als.exe' : 'als');
        if (fs.existsSync(binary)) { return { command: binary }; }
    }
    const extReleasePath = path.join(extensionDir, 'als', 'target', 'release', 'als');
    const extDebugPath = path.join(extensionDir, 'als', 'target', 'debug', 'als');
    const extReleaseExe = process.platform === 'win32' ? extReleasePath + '.exe' : extReleasePath;
    const extDebugExe = process.platform === 'win32' ? extDebugPath + '.exe' : extDebugPath;

    if (fs.existsSync(extReleaseExe)) {
        return { command: extReleaseExe };
    }
    if (fs.existsSync(extReleasePath)) {
        return { command: extReleasePath };
    }
    if (fs.existsSync(extDebugExe)) {
        return { command: extDebugExe };
    }
    if (fs.existsSync(extDebugPath)) {
        return { command: extDebugPath };
    }

    // 4. Fall back to PATH lookup
    return { command: 'als' };
}

function serverSettings(): Record<string, unknown> {
    const config = vscode.workspace.getConfiguration('adesh');
    const settings: Record<string, unknown> = {};
    for (const group of ['format', 'unsafe', 'inlayHints', 'completion', 'diagnostics', 'typeAssistance', 'codeLens']) {
        settings[group] = config.get(group, {});
    }
    // The extension contributes the same snippets itself.
    settings.completion = { ...(settings.completion as object), snippets: false };
    return settings;
}

function compilerPath(): string {
    return vscode.workspace.getConfiguration('adesh').get<string>('executablePath', '').trim() || 'adesh';
}

type Action = 'run' | 'test' | 'check';

function adeshTask(action: Action, file: string, scope: vscode.WorkspaceFolder | vscode.TaskScope, testName?: string): vscode.Task {
    const args: string[] = [action, file];
    if (testName) { args.push('--test-name', testName, '--exact'); }
    const task = new vscode.Task(
        { type: 'adesh', action, file, ...(testName ? { testName } : {}) },
        scope, testName ? `${action} ${testName}` : `${action} ${path.basename(file)}`, 'Adesh',
        new vscode.ProcessExecution(compilerPath(), args, { cwd: path.dirname(file) }),
        '$adesh',
    );
    if (action === 'check') { task.group = vscode.TaskGroup.Build; }
    if (action === 'test') { task.group = vscode.TaskGroup.Test; }
    return task;
}

async function runAdesh(uri: string | vscode.Uri | undefined, action: Action, name?: string): Promise<void> {
    if (!vscode.workspace.isTrusted) {
        vscode.window.showWarningMessage('Trust this workspace before running Adesh code.');
        return;
    }
    const target = typeof uri === 'string' ? vscode.Uri.parse(uri) : uri ?? vscode.window.activeTextEditor?.document.uri;
    if (!target || target.scheme !== 'file' || !/\.(adesh|vy)$/i.test(target.fsPath)) {
        vscode.window.showWarningMessage('Open an Adesh file first.');
        return;
    }
    const document = await vscode.workspace.openTextDocument(target);
    if (!(await document.save())) { return; }
    const scope = vscode.workspace.getWorkspaceFolder(target) || vscode.TaskScope.Workspace;
    await vscode.tasks.executeTask(adeshTask(action, target.fsPath, scope, name));
}

/** Offers the actions for the open file, and fills in those from tasks.json. */
const taskProvider: vscode.TaskProvider = {
    provideTasks() {
        const document = vscode.window.activeTextEditor?.document;
        if (document?.languageId !== 'adesh' || document.uri.scheme !== 'file') { return []; }
        const scope = vscode.workspace.getWorkspaceFolder(document.uri) || vscode.TaskScope.Workspace;
        return (['run', 'check', 'test'] as const).map(action => adeshTask(action, document.uri.fsPath, scope));
    },
    resolveTask(task) {
        const { action, file, testName } = task.definition as { action?: Action; file?: string; testName?: string } & vscode.TaskDefinition;
        if (!file || !action || !['run', 'check', 'test'].includes(action)) { return undefined; }
        const folder = typeof task.scope === 'object' ? task.scope.uri.fsPath : vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
        const resolved = path.resolve(folder ?? '.', file.replace('${workspaceFolder}', folder ?? '.'));
        const filled = adeshTask(action, resolved, task.scope as vscode.WorkspaceFolder ?? vscode.TaskScope.Workspace, testName);
        // VS Code matches the result by the definition it asked about.
        filled.definition = task.definition;
        return filled;
    },
};

export function activate(context: vscode.ExtensionContext) {
    outputChannel = vscode.window.createOutputChannel('Adesh Language Server', { log: true });
    context.subscriptions.push(outputChannel);

    outputChannel.appendLine('[Adesh] Extension activating...');

    // Create status bar
    context.subscriptions.push(createStatusBar());
    updateStatusBar('stopped');

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.runFile', (uri?: string | vscode.Uri) => runAdesh(uri, 'run')),
        vscode.commands.registerCommand('adesh.checkFile', (uri?: string | vscode.Uri) => runAdesh(uri, 'check')),
        vscode.tasks.registerTaskProvider('adesh', taskProvider),
        vscode.commands.registerCommand('adesh.runTest', (uri?: string | vscode.Uri, name?: string) => runAdesh(uri, 'test', name)),
        vscode.commands.registerCommand('adesh.toggleInlayHints', async () => {
            const config = vscode.workspace.getConfiguration('adesh');
            await config.update('inlayHints.enabled', !config.get<boolean>('inlayHints.enabled', true), vscode.ConfigurationTarget.Global);
        }),
        vscode.commands.registerCommand('adesh.organizeImports', async () => {
            await vscode.commands.executeCommand('editor.action.organizeImports');
        }),
        vscode.commands.registerCommand('adesh.showReferences', async (uri: string, position: {line: number; character: number}) => {
            const target = vscode.Uri.parse(uri);
            const pos = new vscode.Position(position.line, position.character);
            const locations = await vscode.commands.executeCommand<vscode.Location[]>('vscode.executeReferenceProvider', target, pos);
            await vscode.commands.executeCommand('editor.action.showReferences', target, pos, locations || []);
        }),
        vscode.commands.registerCommand('adesh.showImplementations', async (uri: string, position: {line: number; character: number}) => {
            const target = vscode.Uri.parse(uri);
            const pos = new vscode.Position(position.line, position.character);
            const results = await vscode.commands.executeCommand<(vscode.Location | vscode.LocationLink)[]>('vscode.executeImplementationProvider', target, pos);
            const locations = (results || []).map(item => 'targetUri' in item ? new vscode.Location(item.targetUri, item.targetSelectionRange || item.targetRange) : item);
            await vscode.commands.executeCommand('editor.action.showReferences', target, pos, locations);
        })
    );
    registerTestExplorer(context, compilerPath);
    registerDebugger(context, compilerPath);
    registerCompilerStages(context, compilerPath);

    // Register commands
    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.restartServer', async () => {
            await stopServer();
            await startServer(context);
        })
    );

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.stopServer', async () => {
            await stopServer();
            vscode.window.showInformationMessage('Adesh Language Server stopped');
        })
    );

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.formatDocument', async () => {
            const editor = vscode.window.activeTextEditor;
            if (editor && (editor.document.languageId === 'adesh' || editor.document.languageId === 'adl')) {
                await vscode.commands.executeCommand('editor.action.formatDocument');
            }
        })
    );

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.showOutput', () => {
            outputChannel?.show();
        })
    );

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.toggleCompletion', () => {
            const config = vscode.workspace.getConfiguration('adesh');
            const current = config.get<boolean>('completion.enabled', true);
            config.update('completion.enabled', !current, vscode.ConfigurationTarget.Global);
            vscode.window.showInformationMessage(
                `Adesh auto-completion ${!current ? 'enabled' : 'disabled'}`
            );
        })
    );

    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.toggleDiagnostics', () => {
            const config = vscode.workspace.getConfiguration('adesh');
            const current = config.get<boolean>('diagnostics.enabled', true);
            config.update('diagnostics.enabled', !current, vscode.ConfigurationTarget.Global);
            vscode.window.showInformationMessage(
                `Adesh diagnostics ${!current ? 'enabled' : 'disabled'}`
            );
        })
    );

    // ADL: Add dependency command
    context.subscriptions.push(
        vscode.commands.registerCommand('adesh.addDependency', async () => {
            const editor = vscode.window.activeTextEditor;
            if (!editor || editor.document.languageId !== 'adl') {
                vscode.window.showWarningMessage('Open an adesh.adl file first.');
                return;
            }
            const packageName = await vscode.window.showInputBox({
                prompt: 'Package name',
                placeHolder: 'e.g. HTTP',
            });
            if (!packageName) return;
            const version = await vscode.window.showInputBox({
                prompt: 'Version requirement',
                placeHolder: 'e.g. ^1.0.0',
                value: '^1.0.0',
            });
            if (!version) return;
            const document = editor.document;
            const lines = document.getText().split(/\r?\n/);
            const isSection = (line: string) => line.trim().startsWith('[');
            const section = lines.findIndex(line => line.trim() === '[dependencies]');
            const entry = `${packageName} = "${version}"`;
            let at = lines.length;
            if (section !== -1) {
                const next = lines.findIndex((line, i) => i > section && isSection(line));
                if (next !== -1) { at = next; }
                while (at > section + 1 && !lines[at - 1].trim()) { at -= 1; }
            }
            const newText = section === -1 ? `\n\n[dependencies]\n${entry}\n` : `\n${entry}`;
            const position = document.lineAt(Math.min(at, document.lineCount) - 1).range.end;
            await editor.edit(edit => edit.insert(position, newText));
            vscode.window.showInformationMessage(`Added dependency: ${packageName} = "${version}"`);
        })
    );

    // Start server if enabled
    context.subscriptions.push(vscode.workspace.onDidGrantWorkspaceTrust(() => {
        if (vscode.workspace.getConfiguration('adesh').get<boolean>('server.enabled', true)) {
            void startServer(context);
        }
    }));
    const config = vscode.workspace.getConfiguration('adesh');
    const serverEnabled = config.get<boolean>('server.enabled', true);

    if (serverEnabled) {
        startServer(context);
    } else {
        outputChannel.appendLine('[Adesh] Language Server is disabled in settings');
        updateStatusBar('stopped', 'Server disabled in settings');
    }

    // Watch for configuration changes that affect the server
    context.subscriptions.push(
        vscode.workspace.onDidChangeConfiguration(async e => {
            if (e.affectsConfiguration('adesh') && client?.isRunning()) {
                await client.sendNotification('workspace/didChangeConfiguration', { settings: { adesh: serverSettings() } });
            }
            if (e.affectsConfiguration('adesh.serverPath') || e.affectsConfiguration('adesh.server.enabled')) {
                const newConfig = vscode.workspace.getConfiguration('adesh');
                const newEnabled = newConfig.get<boolean>('server.enabled', true);
                if (newEnabled && client && e.affectsConfiguration('adesh.serverPath')) {
                    await stopServer();
                    await startServer(context);
                } else if (newEnabled && !client) {
                    startServer(context);
                } else if (!newEnabled && client) {
                    stopServer();
                }
            }
        })
    );
}

async function startServer(context: vscode.ExtensionContext): Promise<void> {
    if (!vscode.workspace.isTrusted || serverStarting || client) {
        return;
    }

    serverStarting = true;
    updateStatusBar('starting');

    try {
        const config = vscode.workspace.getConfiguration('adesh');
        const timeout = config.get<number>('server.timeout', 30000);
        const traceLevel = config.get<string>('trace.server', 'off');

        const serverInfo = findServerExecutable();
        if (!serverInfo) {
            throw new Error('Could not find ALS executable. Set "adesh.serverPath" to the binary path.');
        }

        outputChannel?.appendLine(`[Adesh] Starting language server: ${serverInfo.command}`);

        // Server options - run the ALS executable over stdio
        const serverOptions: ServerOptions = {
            run: {
                command: serverInfo.command,
                transport: TransportKind.stdio,
            },
            debug: {
                command: serverInfo.command,
                transport: TransportKind.stdio,
                options: {
                    env: { ...process.env, RUST_LOG: 'debug' },
                },
            },
        };

        // Client options
        const clientOptions: LanguageClientOptions = {
            initializationOptions: { adesh: serverSettings() },
            documentSelector: [
                { scheme: 'file', language: 'adesh' },
                { scheme: 'file', language: 'adl' },
            ],
            synchronize: {
                fileEvents: [
                    vscode.workspace.createFileSystemWatcher('**/*.adesh'),
                    vscode.workspace.createFileSystemWatcher('**/*.vy'),
                    vscode.workspace.createFileSystemWatcher('**/*.adl'),
                ],
            },
            outputChannel: outputChannel!,
            traceOutputChannel: outputChannel!,
            initializationFailedHandler: (error) => {
                outputChannel!.appendLine(`[Adesh] Server initialization failed: ${error}`);
                updateStatusBar('error', 'Initialization failed');
                vscode.window.showErrorMessage(
                    'Adesh Language Server failed to initialize. ' +
                    'Check the output channel for details. ' +
                    'Set "adesh.serverPath" to the ALS binary.'
                );
                return false;
            },
            middleware: {
                // Ensure diagnostics are properly handled
                handleDiagnostics: (uri, diagnostics, next) => {
                    const diagConfig = vscode.workspace.getConfiguration('adesh');
                    if (!diagConfig.get<boolean>('diagnostics.enabled', true)) {
                        next(uri, []);
                        return;
                    }
                    next(uri, diagnostics);
                },
            },
        };

        // Create the language client
        client = new LanguageClient(
            'adesh',
            'Adesh Language Server',
            serverOptions,
            clientOptions
        );

        // Track state changes
        context.subscriptions.push(
            client.onDidChangeState(e => {
                if (e.newState === State.Running) {
                    updateStatusBar('running');
                    outputChannel!.appendLine('[Adesh] Server is running');
                } else if (e.newState === State.Starting) {
                    updateStatusBar('starting');
                } else if (e.newState === State.Stopped) {
                    updateStatusBar('stopped');
                    outputChannel!.appendLine('[Adesh] Server stopped');
                }
            })
        );

        // Start with timeout
        const startPromise = client.start();
        let timeoutId: NodeJS.Timeout | undefined;
        const timeoutPromise = new Promise<void>((_, reject) => {
            timeoutId = setTimeout(
                () => reject(new Error('Server startup timeout')),
                timeout
            );
        });

        try {
            await Promise.race([startPromise, timeoutPromise]);
            updateStatusBar('running', client.initializeResult?.serverInfo?.version);
            outputChannel?.appendLine('[Adesh] Language Server started successfully');
            context.subscriptions.push(client);
        } finally {
            if (timeoutId) {
                clearTimeout(timeoutId);
            }
        }
    } catch (error: any) {
        const message = error?.message || String(error);
        outputChannel?.appendLine(`[Adesh] Failed to start language server: ${message}`);
        updateStatusBar('error', message);

        // Only the compiler repository can build the server.
        const source = vscode.workspace.workspaceFolders?.find(f => fs.existsSync(path.join(f.uri.fsPath, 'als', 'Cargo.toml')));
        const action = await vscode.window.showWarningMessage(
            `Adesh Language Server unavailable: ${message}`,
            ...(source ? ['Build Server'] : []),
            'Set Server Path',
            'Disable Server'
        );

        if (action === 'Build Server' && source) {
            const terminal = vscode.window.createTerminal({ name: 'Build ALS', cwd: source.uri });
            terminal.show();
            terminal.sendText('cargo build -p als');
            vscode.window.showInformationMessage(
                'After the build completes, run "Adesh: Restart Language Server".'
            );
        } else if (action === 'Set Server Path') {
            await vscode.commands.executeCommand('workbench.action.openSettings', 'adesh.serverPath');
        } else if (action === 'Disable Server') {
            const config = vscode.workspace.getConfiguration('adesh');
            await config.update('server.enabled', false, vscode.ConfigurationTarget.Global);
        }

        // Clean up client on failure
        if (client) {
            try {
                await client.stop();
            } catch {
                // Ignore errors when stopping failed client
            }
        }
        client = undefined;
    } finally {
        serverStarting = false;
    }
}

async function stopServer(): Promise<void> {
    if (client) {
        try {
            await client.stop();
            outputChannel?.appendLine('[Adesh] Language Server stopped');
        } catch (error) {
            outputChannel?.appendLine(`[Adesh] Error stopping server: ${error}`);
        }
        client = undefined;
    }
    updateStatusBar('stopped');
}

export function deactivate(): Thenable<void> | undefined {
    if (!client) {
        return undefined;
    }
    return client.stop();
}
