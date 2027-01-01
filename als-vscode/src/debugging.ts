/** Debugging with `adesh debug-adapter`, which speaks the Debug Adapter Protocol. */

import * as path from 'path';
import * as vscode from 'vscode';

const TYPE = 'adesh';

function activeFile(): vscode.Uri | undefined {
    const document = vscode.window.activeTextEditor?.document;
    return document?.languageId === 'adesh' ? document.uri : undefined;
}

function configurationFor(file: string): vscode.DebugConfiguration {
    return { type: TYPE, request: 'launch', name: `Debug ${path.basename(file)}`, program: file };
}

class Configurations implements vscode.DebugConfigurationProvider {
    /** F5 without a launch.json debugs the open file. */
    resolveDebugConfiguration(
        _folder: vscode.WorkspaceFolder | undefined,
        config: vscode.DebugConfiguration,
    ): vscode.DebugConfiguration | undefined {
        if (!config.type && !config.request) {
            const file = activeFile();
            return file ? configurationFor(file.fsPath) : undefined;
        }
        return config;
    }

    /** After VS Code has replaced `${file}` and the like. */
    resolveDebugConfigurationWithSubstitutedVariables(
        folder: vscode.WorkspaceFolder | undefined,
        config: vscode.DebugConfiguration,
    ): vscode.DebugConfiguration | undefined {
        const program = config.program || activeFile()?.fsPath;
        if (!program) {
            void vscode.window.showErrorMessage('Open an Adesh file, or set `program` in launch.json.');
            return undefined;
        }
        const root = folder?.uri.fsPath;
        const file = path.isAbsolute(program) || !root ? program : path.join(root, program);
        return { ...config, program: file, cwd: config.cwd || root || path.dirname(file) };
    }
}

export function registerDebugger(context: vscode.ExtensionContext, compilerPath: () => string): void {
    context.subscriptions.push(
        vscode.debug.registerDebugConfigurationProvider(TYPE, new Configurations()),
        vscode.debug.registerDebugAdapterDescriptorFactory(TYPE, {
            createDebugAdapterDescriptor: () => new vscode.DebugAdapterExecutable(compilerPath(), ['debug-adapter']),
        }),
        vscode.commands.registerCommand('adesh.debugFile', async (uri?: string | vscode.Uri) => {
            const file = typeof uri === 'string' ? vscode.Uri.parse(uri) : uri ?? activeFile();
            if (!file || !vscode.workspace.isTrusted) {
                void vscode.window.showWarningMessage(file
                    ? 'Trust this workspace to debug programs in it.'
                    : 'Open an Adesh file to debug it.');
                return;
            }
            const document = await vscode.workspace.openTextDocument(file);
            if (document.isDirty) { await document.save(); }
            await vscode.debug.startDebugging(vscode.workspace.getWorkspaceFolder(file), configurationFor(file.fsPath));
        }),
    );
}
