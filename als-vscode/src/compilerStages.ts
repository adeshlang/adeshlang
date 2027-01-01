/** Shows what the compiler makes of a file, without running it. */

import * as path from 'path';
import * as vscode from 'vscode';
import { execute } from './testExplorer';

const SCHEME = 'adesh-stage';
const STAGES: (vscode.QuickPickItem & { stage: string })[] = [
    { stage: 'ast', label: 'AST', description: 'Syntax tree' },
    { stage: 'hir', label: 'HIR', description: 'High-level IR shared by the compiled engines' },
    { stage: 'cfg', label: 'CFG', description: 'Control-flow graph of each function' },
    { stage: 'mir', label: 'MIR', description: 'Ownership IR' },
    { stage: 'vir', label: 'VIR', description: 'SSA value IR' },
    { stage: 'lir', label: 'LIR', description: 'Low-level SSA IR' },
    { stage: 'mlir', label: 'MLIR', description: 'Multi-level IR' },
];

export function registerCompilerStages(context: vscode.ExtensionContext, compiler: () => string): void {
    const changed = new vscode.EventEmitter<vscode.Uri>();
    context.subscriptions.push(
        changed,
        vscode.workspace.registerTextDocumentContentProvider(SCHEME, {
            onDidChange: changed.event,
            async provideTextDocumentContent(uri, token) {
                const { stage, file } = JSON.parse(uri.query) as { stage: string; file: string };
                const args = ['inspect-ir', '--stage', stage, '--format', 'text', file];
                const { output, error } = await execute(compiler(), args, path.dirname(file), token);
                return error ?? output;
            },
        }),
        vscode.workspace.onDidSaveTextDocument(saved => {
            for (const { uri } of vscode.workspace.textDocuments) {
                if (uri.scheme === SCHEME && JSON.parse(uri.query).file === saved.uri.fsPath) { changed.fire(uri); }
            }
        }),
        vscode.commands.registerCommand('adesh.showCompilerStage', async () => {
            const document = vscode.window.activeTextEditor?.document;
            if (document?.languageId !== 'adesh' || document.uri.scheme !== 'file') {
                void vscode.window.showWarningMessage('Open an Adesh file first.');
                return;
            }
            if (!vscode.workspace.isTrusted) {
                void vscode.window.showWarningMessage('Trust this workspace before running the Adesh compiler.');
                return;
            }
            const choice = await vscode.window.showQuickPick(STAGES, {
                title: `Compiler stages of ${path.basename(document.uri.fsPath)}`,
            });
            if (!choice || !(await document.save())) { return; }
            const uri = vscode.Uri.from({
                scheme: SCHEME,
                path: `${document.uri.path}.${choice.stage}`,
                query: JSON.stringify({ stage: choice.stage, file: document.uri.fsPath }),
            });
            changed.fire(uri);
            const shown = await vscode.workspace.openTextDocument(uri);
            await vscode.window.showTextDocument(shown, { viewColumn: vscode.ViewColumn.Beside, preserveFocus: true });
        }),
    );
}
