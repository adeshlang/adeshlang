import { AdiChat } from './adi/chat';
import { Debugger } from './debug/debugger';
import { createStudioStore } from './state/store';
import type { Transport } from './ipc/client';
import type { Action } from './ipc/generated/Action';
import type { Value } from './ipc/generated/Value';
import type { StudioEvent } from './ipc/generated/StudioEvent';
import type { Settings } from './ipc/generated/Settings';
import type { RunMode } from './ipc/generated/RunMode';
import type { AdobMode } from './ipc/generated/AdobMode';
import type { AdlCommand } from './ipc/generated/AdlCommand';
import type { IrStage } from './ipc/generated/IrStage';
import type { LanguageClient } from './editor/languageFeatures';
import { applyTextEdits, type FileEdits } from './editor/lsp';
import { canonicalUri, workspaceFileUri } from './state/uris';
import { ENGINES, waitingResults, type EngineResult } from './engines';
export type { LocalDocument, DiffState, AdobState, DoctorState, ReferencesState } from './state/types';

function expect<K extends Value['kind']>(value: Value, kind: K): Extract<Value, { kind: K }> {
  if (value.kind !== kind) throw new Error(`Unexpected Studio response (${value.kind}).`);
  return value as Extract<Value, { kind: K }>;
}

type JobFinished = Extract<StudioEvent, { kind: 'job_finished' }>;
/** One run whose output is wanted by more than the Output panel. */
interface Capture { jobId: string | null; stdout: string; stderr: string; truncated: boolean; quiet: boolean; finish: (event: JobFinished | null) => void }

const MAX_EDIT_FILES = 100;

export class StudioController {
  private capture: Capture | null = null;
  private readonly store = createStudioStore();
  readonly state = this.store.view;
  readonly adi = new AdiChat(action => this.rpc(action));
  readonly debugger = new Debugger(action => this.rpc(action), error => this.report(error));
  private timers = new Map<string, ReturnType<typeof setTimeout>>();
  private autoSaveTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private inFlight = new Map<string, Promise<void>>();
  /** The newest problems per file. They can arrive before their file is in the store. */
  private heldDiagnostics = new Map<string, Extract<StudioEvent, { kind: 'diagnostics' }>>();
  private earlyStops = new Set<string>();
  private disposed = false;

  constructor(private transport: Transport) {
    this.state.subscribe(state => this.debugger.openWorkspace(state.workspace?.root ?? null));
  }
  private get current() { return this.store.snapshot; }
  private rpc(action: Action, workspaceId = this.current.workspace?.workspace_id ?? null) { return this.transport(action, workspaceId); }
  private report(error: unknown) {
    this.store.dispatch({ type: 'errorReported', message: error instanceof Error ? error.message : 'Studio could not complete the operation.' });
  }
  clearError() { this.store.dispatch({ type: 'errorReported', message: null }); }

  dispose() {
    this.disposed = true;
    this.capture?.finish(null);
    for (const timer of this.timers.values()) clearTimeout(timer);
    this.timers.clear();
    this.clearAutoSaveTimers();
  }

  private clearAutoSaveTimers() {
    for (const timer of this.autoSaveTimers.values()) clearTimeout(timer);
    this.autoSaveTimers.clear();
  }

  private clearAutoSaveTimer(id: string) {
    const timer = this.autoSaveTimers.get(id);
    if (timer) {
      clearTimeout(timer);
      this.autoSaveTimers.delete(id);
    }
  }

  private canAutoSave(id: string): boolean {
    if (this.disposed) return false;
    const document = this.current.documents.byId[id];
    if (!document) return false;
    if (document.server.recovery_text !== null) return false;
    return document.revision !== document.acknowledgedRevision || document.server.version !== document.server.saved_version;
  }

  private scheduleAutoSave(id: string) {
    this.clearAutoSaveTimer(id);
    if (this.current.settings.auto_save !== 'after_delay') return;
    const delay = Math.max(300, Math.min(60_000, this.current.settings.auto_save_delay_ms));
    this.autoSaveTimers.set(id, setTimeout(() => {
      this.autoSaveTimers.delete(id);
      if (this.current.settings.auto_save !== 'after_delay') return;
      void this.autoSaveDocument(id);
    }, delay));
  }

  private async autoSaveDocument(id: string) {
    if (!this.canAutoSave(id)) return;
    try {
      await this.save(id, { automatic: true });
    } catch (error) {
      this.report(error);
    }
  }

  onWindowBlur() {
    if (this.current.settings.auto_save !== 'on_window_change') return;
    for (const id of [...this.current.documents.order]) {
      if (this.canAutoSave(id)) void this.autoSaveDocument(id);
    }
  }

  async toggleAutoSave() {
    const next = this.current.settings.auto_save === 'off' ? 'after_delay' : 'off';
    await this.settings({ ...this.current.settings, auto_save: next });
  }

  async newWindow() {
    await this.rpc({ kind: 'new_window' });
  }

  async listSerialPorts() {
    return expect(await this.rpc({ kind: 'list_serial_ports' }), 'serial_ports').ports;
  }

  async listFlashers() {
    return expect(await this.rpc({ kind: 'list_flashers' }), 'flashers').flashers;
  }

  async flashFirmware(request: { tool: string; port: string | null; board_id: string; firmware_path: string; baud: number; dry_run: boolean }) {
    return expect(await this.rpc({ kind: 'flash_firmware', request }), 'flash_output').result;
  }

  /** `background` keeps the editor and the file tree usable while the work runs. */
  async perform(work: () => Promise<void>, { background = false } = {}) {
    const id = crypto.randomUUID();
    this.store.dispatch({ type: 'operationStarted', id, background });
    try { await work(); } catch (error) { this.report(error); }
    finally { this.store.dispatch({ type: 'operationFinished', id }); }
  }

  async initialize() {
    await this.perform(async () => {
      const ready = expect(await this.transport({ kind: 'ready' }, null, event => this.event(event)), 'ready');
      const state = expect(await this.rpc({ kind: 'state' }), 'state');
      this.store.dispatch({ type: 'bootstrapped', workspace: state.workspace, recents: state.recents, settings: state.settings, elapsedMs: ready.elapsed_ms });
      if (state.workspace) {
        for (const document of state.documents) this.store.dispatch({ type: 'documentOpened', document, workspaceId: state.workspace.workspace_id });
        await this.list('');
      }
      this.store.dispatch({ type: 'toolsLoaded', tools: expect(await this.rpc({ kind: 'tools' }), 'tools').tools });
    });
    this.autoStartAls();
  }

  /** Starts the language server of a trusted workspace when the setting is on and ALS is installed. */
  private autoStartAls() {
    const { workspace, settings, language, tools } = this.current;
    if (!workspace?.trusted || !(settings.auto_start_als ?? true) || language.phase !== 'stopped' || !tools.some(t => t.name === 'als')) return;
    void this.perform(() => this.connectAls(), { background: true });
  }

  async flushAll() {
    for (const id of this.current.documents.order) await this.flush(id);
  }

  private async prepareWorkspaceChange() {
    await this.flushAll();
    if (Object.values(this.current.documents.byId).some(d => d.revision !== d.acknowledgedRevision || d.server.version !== d.server.saved_version || d.server.recovery_text !== null)) {
      throw new Error('Save or explicitly discard open edits before changing workspaces.');
    }
  }

  async chooseWorkspace(recentId?: string) {
    await this.prepareWorkspaceChange();
    await this.openWorkspace(recentId ? { kind: 'open_recent', recent_id: recentId } : { kind: 'choose_workspace' });
  }

  async newWorkspace(name: string) {
    await this.prepareWorkspaceChange();
    await this.openWorkspace({ kind: 'new_workspace', name });
  }

  private async openWorkspace(action: Action) {
    const value = await this.rpc(action);
    if (value.kind === 'cancelled') return;
    this.capture?.finish(null);
    for (const timer of this.timers.values()) clearTimeout(timer);
    this.timers.clear();
    this.heldDiagnostics.clear();
    this.store.dispatch({ type: 'workspaceOpened', workspace: expect(value, 'workspace').workspace });
    await this.list('');
    this.store.dispatch({ type: 'recentsLoaded', recents: expect(await this.rpc({ kind: 'state' }), 'state').recents });
    this.autoStartAls();
  }

  async closeWorkspace() {
    await this.prepareWorkspaceChange();
    await this.rpc({ kind: 'close_workspace' });
    this.capture?.finish(null);
    this.heldDiagnostics.clear();
    this.store.dispatch({ type: 'workspaceClosed' });
  }

  async resolveAll(save: boolean) {
    for (const id of [...this.current.documents.order]) {
      const document = this.current.documents.byId[id];
      if (!document) continue;
      if (save) {
        if (document.server.recovery_text !== null) await this.recovery(id, true);
        await this.save(id);
      } else await this.close(id, true);
    }
  }

  private async mutateEntry(action: Action, languageStopped: boolean) {
    await this.flushAll();
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    const result = expect(await this.rpc(action, workspaceId), 'workspace_edit');
    this.store.dispatch({ type: 'entriesChanged', workspaceId, documents: result.documents, languageStopped });
    await this.list('');
    return result.entry;
  }

  async createEntry(directory: string, name: string, isDirectory: boolean) {
    const entry = await this.mutateEntry({ kind: 'create_entry', directory, name, is_directory: isDirectory }, false);
    if (directory) {
      let path = '';
      for (const part of directory.split('/')) {
        path = path ? `${path}/${part}` : part;
        await this.toggleDirectory(path);
      }
    }
    if (entry && !isDirectory) await this.open(entry.entry_id);
  }

  private pathOf(entryId: string) {
    for (const page of Object.values(this.current.explorer.pages)) {
      const entry = page.entries.find(entry => entry.entry_id === entryId);
      if (entry) return entry.relative_path;
    }
    return null;
  }

  async renameEntry(entryId: string, name: string) {
    const path = this.pathOf(entryId);
    const entry = await this.mutateEntry({ kind: 'rename_entry', entry_id: entryId, name }, true);
    if (path && entry) this.debugger.moved(path, entry.relative_path);
  }

  async deleteEntry(entryId: string) {
    const path = this.pathOf(entryId);
    await this.mutateEntry({ kind: 'delete_entry', entry_id: entryId }, true);
    if (path) this.debugger.moved(path, null);
  }

  async list(directory: string, offset = 0) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) return;
    const page = expect(await this.rpc({ kind: 'list', directory, offset }, workspaceId), 'entries').page;
    this.store.dispatch({ type: 'directoryLoaded', workspaceId, directory, page, offset });
  }

  async toggleDirectory(directory: string) {
    if (!this.current.explorer.expanded.includes(directory) && !this.current.explorer.pages[directory]) await this.list(directory);
    this.store.dispatch({ type: 'directoryToggled', directory });
  }

  async open(entryId: string) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) return;
    const document = expect(await this.rpc({ kind: 'open', entry_id: entryId }, workspaceId), 'document').document;
    this.store.dispatch({ type: 'documentOpened', document, workspaceId });
    this.replayDiagnostics();
    this.select(document.document_id);
  }
  select(id: string) {
    const previous = this.current.documents.activeId;
    this.store.dispatch({ type: 'documentSelected', id });
    if (previous && previous !== id && this.current.settings.auto_save === 'on_focus_change') {
      void this.autoSaveDocument(previous);
    }
  }

  edit(id: string, text: string) {
    const document = this.current.documents.byId[id];
    if (document) this.debugger.edited(document.server.relative_path, document.text, text);
    this.store.dispatch({ type: 'documentEdited', id, text });
    clearTimeout(this.timers.get(id));
    this.timers.set(id, setTimeout(() => { void this.flush(id).catch(error => this.report(error)); }, 250));
    this.scheduleAutoSave(id);
  }

  async flush(id: string): Promise<void> {
    if (this.disposed) return;
    clearTimeout(this.timers.get(id));
    this.timers.delete(id);
    const inFlight = this.inFlight.get(id);
    if (inFlight) {
      await inFlight;
      const document = this.current.documents.byId[id];
      if (document && document.revision !== document.acknowledgedRevision) return this.flush(id);
      return;
    }
    const work = this.flushLoop(id);
    this.inFlight.set(id, work);
    try { await work; } finally { this.inFlight.delete(id); }
  }

  private async flushLoop(id: string) {
    while (!this.disposed) {
      const document = this.current.documents.byId[id];
      if (!document || document.revision === document.acknowledgedRevision) return;
      const revision = document.revision;
      const snapshot = expect(await this.rpc({ kind: 'change', document_id: id, version: document.server.version, text: document.text }), 'document').document;
      this.store.dispatch({ type: 'documentAcknowledged', document: snapshot, revision });
    }
  }

  async save(id = this.current.documents.activeId, options: { automatic?: boolean } = {}) {
    if (!id) return;
    this.clearAutoSaveTimer(id);
    const pre = this.current.documents.byId[id];
    if (!options.automatic && pre && this.current.settings.format_on_save && this.current.workspace?.trusted && pre.server.relative_path.endsWith('.adesh')) {
      try { await this.format(id); } catch { /* keep save unblocked when formatter fails */ }
    }
    if (!options.automatic) {
      const current = this.current.documents.byId[id];
      if (current) {
        let next = current.text;
        if (this.current.settings.trim_trailing_whitespace_on_save) {
          next = next.replace(/[ \t]+(?=\r?\n|$)/g, '');
        }
        // Buffers hold LF only; the host restores CRLF when it writes the file.
        if (this.current.settings.insert_final_newline_on_save && next.length > 0 && !next.endsWith('\n')) next += '\n';
        if (next !== current.text) this.edit(id, next);
      }
    }
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) return;
    if (options.automatic && (document.server.recovery_text !== null || document.server.version === document.server.saved_version)) return;
    const snapshot = expect(await this.rpc({ kind: 'save', document_id: id, version: document.server.version }), 'document').document;
    this.store.dispatch({ type: 'documentSaved', document: snapshot });
  }

  async openPath(relativePath: string) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    const document = expect(await this.rpc({ kind: 'open_path', relative_path: relativePath }, workspaceId), 'document').document;
    this.store.dispatch({ type: 'documentOpened', document, workspaceId });
    this.replayDiagnostics();
    return document;
  }

  async reloadDocument(id = this.current.documents.activeId, discard = false) {
    if (!id) return;
    clearTimeout(this.timers.get(id));
    this.timers.delete(id);
    this.clearAutoSaveTimer(id);
    const document = expect(await this.rpc({ kind: 'reload_document', document_id: id, discard }), 'document').document;
    this.debugger.edited(document.relative_path, this.current.documents.byId[id]?.text ?? document.text, document.text);
    this.store.dispatch({ type: 'documentReloaded', document });
  }

  async definition(line: number, character: number) {
    const id = this.current.documents.activeId;
    if (!id) return [];
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) return [];
    const locations = expect(await this.rpc({ kind: 'definition', document_id: id, version: document.server.version, line, character }), 'locations').locations;
    if (locations.length > 1) {
      this.store.dispatch({ type: 'referencesLoaded', references: { label: `Definitions (${locations.length})`, items: locations } });
    }
    return locations;
  }

  async references(line: number, character: number) {
    const id = this.current.documents.activeId;
    if (!id) return [];
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) return [];
    const locations = expect(await this.rpc({ kind: 'references', document_id: id, version: document.server.version, line, character }), 'locations').locations;
    this.store.dispatch({ type: 'referencesLoaded', references: { label: `${document.server.relative_path}:${line + 1}:${character + 1}`, items: locations } });
    return locations;
  }

  async signatureHelp(line: number, character: number) {
    const id = this.current.documents.activeId;
    if (!id) return null;
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) return null;
    const data = expect(await this.rpc({ kind: 'signature_help', document_id: id, version: document.server.version, line, character }), 'language_result').data as {
      signatures?: Array<{ label?: string }>;
      activeSignature?: number;
    } | null;
    const idx = data?.activeSignature ?? 0;
    const sig = data?.signatures?.[idx]?.label ?? data?.signatures?.[0]?.label ?? null;
    if (sig) this.store.dispatch({ type: 'statusChanged', message: `Signature: ${sig}` });
    else this.store.dispatch({ type: 'statusChanged', message: 'No signature help at cursor' });
    return sig;
  }

  async workspaceSymbols(query: string) {
    if (!this.current.workspace?.trusted) return [];
    return expect(await this.rpc({ kind: 'workspace_symbols', query }), 'workspace_symbols').symbols;
  }

  async doctor() {
    const report = expect(await this.rpc({ kind: 'doctor' }), 'doctor_report');
    this.store.dispatch({ type: 'doctorLoaded', report: { text: report.text, envJson: report.env_json } });
    return report;
  }

  async loadBuildHistory(limit = 50) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) return [];
    const clamped = Math.min(200, Math.max(1, Math.floor(limit)));
    const runs = expect(await this.rpc({ kind: 'build_history', limit: clamped }, workspaceId), 'build_history').runs;
    this.store.dispatch({ type: 'buildHistoryLoaded', workspaceId, runs });
    return runs;
  }

  async loadBoards() {
    const boards = expect(await this.rpc({ kind: 'embedded_boards' }), 'embedded_boards').boards;
    this.store.dispatch({ type: 'boardsLoaded', boards });
    return boards;
  }

  async parseTestReport(rawJson: string) {
    const report = expect(await this.rpc({ kind: 'parse_test_report', raw_json: rawJson }), 'test_report').report;
    this.store.dispatch({ type: 'testReportLoaded', report });
    return report;
  }

  async inspectAdob(entryId: string, mode: AdobMode = 'inspect') {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before inspecting ADOB binaries.');
    const prevHex = this.current.adob?.entryId === entryId ? this.current.adob.hexPage ?? null : null;
    const report = expect(await this.rpc({ kind: 'inspect_adob', entry_id: entryId, mode }, workspaceId), 'adob_report');
    this.store.dispatch({ type: 'adobOpened', workspaceId, adob: { entryId, path: report.path, mode: report.mode, output: report.output, hexPage: prevHex, hexActive: false } });
  }

  async inspectAdobHex(entryId: string, offset = 0, length = 1024) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    const clampedOffset = Math.max(0, Math.floor(offset));
    const clampedLength = Math.min(4096, Math.max(1, Math.floor(length)));
    const page = expect(await this.rpc({ kind: 'inspect_adob_hex', entry_id: entryId, offset: clampedOffset, length: clampedLength }, workspaceId), 'adob_hex').page;
    const prev = this.current.adob?.entryId === entryId ? this.current.adob : null;
    this.store.dispatch({
      type: 'adobOpened',
      workspaceId,
      adob: { entryId, path: page.path, mode: prev?.mode ?? 'inspect', output: prev?.output ?? '', hexPage: page, hexActive: true },
    });
    return page;
  }

  async documentHighlight(id: string, line: number, character: number) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'document_highlight', document_id: id, version: doc.server.version, line, character }), 'language_result').data;
  }

  async foldingRanges(id: string) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'folding_range', document_id: id, version: doc.server.version }), 'language_result').data;
  }

  async semanticTokens(id: string) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'semantic_tokens', document_id: id, version: doc.server.version }), 'language_result').data;
  }

  async inlayHints(id: string, startLine: number, endLine: number) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'inlay_hints', document_id: id, version: doc.server.version, start_line: startLine, end_line: endLine }), 'language_result').data;
  }

  async prepareRename(id: string, line: number, character: number) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'prepare_rename', document_id: id, version: doc.server.version, line, character }), 'language_result').data;
  }

  async renameSymbol(id: string, line: number, character: number, newName: string) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    const trimmed = newName.trim();
    if (!trimmed) throw new Error('Enter a non-empty symbol name.');
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({ kind: 'rename', document_id: id, version: doc.server.version, line, character, new_name: trimmed }), 'language_result').data;
  }

  async codeActions(id: string, startLine: number, startCharacter: number, endLine: number, endCharacter: number) {
    if (this.current.language.phase !== 'connected' || !this.current.workspace?.trusted) return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc) return null;
    return expect(await this.rpc({
      kind: 'code_actions',
      document_id: id,
      version: doc.server.version,
      start_line: startLine,
      start_character: startCharacter,
      end_line: endLine,
      end_character: endCharacter,
    }), 'language_result').data;
  }

  /** What the editor asks the language server, for the connected session. */
  languageClient(): LanguageClient {
    const language = this.current.language;
    return {
      capabilities: language.phase === 'connected' ? language.info.capabilities : null,
      semanticTokens: id => this.semanticTokens(id),
      inlayHints: (id, start, end) => this.inlayHints(id, start, end),
      foldingRanges: id => this.foldingRanges(id),
      documentHighlight: (id, line, character) => this.documentHighlight(id, line, character),
      signature: async (id, line, character) => {
        await this.flush(id);
        const document = this.current.documents.byId[id];
        return document ? expect(await this.rpc({ kind: 'signature_help', document_id: id, version: document.server.version, line, character }), 'language_result').data : null;
      },
      codeActions: (id, range) => this.codeActions(id, range.start.line, range.start.character, range.end.line, range.end.character),
    };
  }

  /**
   * Applies edits across files. Every file is opened and every edit checked
   * before the first change, so a failure leaves all of them as they were.
   */
  async applyEdits(files: readonly FileEdits[]) {
    const workspace = this.current.workspace, active = this.current.documents.activeId;
    if (!workspace) throw new Error('Open a workspace folder first.');
    if (files.length > MAX_EDIT_FILES) throw new Error(`This edit changes ${files.length} files; the limit is ${MAX_EDIT_FILES}.`);
    const rootUri = workspaceFileUri(workspace.root, '');
    const depth = new URL(rootUri).pathname.split('/').length - 1;
    const planned: { id: string; revision: number; text: string }[] = [];
    try {
      for (const file of files) {
        if (!canonicalUri(file.uri)?.startsWith(canonicalUri(rootUri)!)) throw new Error('This edit changes a file outside the workspace. Nothing was changed.');
        const path = new URL(file.uri).pathname.split('/').slice(depth).map(decodeURIComponent).join('/');
        const { document_id: id } = await this.openPath(path);
        await this.flush(id);
        const document = this.current.documents.byId[id];
        if (document.server.recovery_text !== null) throw new Error(`Resolve the recovered edits in ${path} first. Nothing was changed.`);
        planned.push({ id, revision: document.revision, text: applyTextEdits(document.text, file.edits) });
      }
    } finally { if (active && this.current.documents.byId[active]) this.store.dispatch({ type: 'documentSelected', id: active }); }
    if (planned.some(p => this.current.documents.byId[p.id]?.revision !== p.revision)) throw new Error('A file changed while the edit was prepared. Nothing was changed.');
    for (const { id, text } of planned) this.edit(id, text);
    const edits = files.reduce((sum, file) => sum + file.edits.length, 0);
    this.setStatus(`Applied ${edits} edit${edits === 1 ? '' : 's'} in ${planned.length} file${planned.length === 1 ? '' : 's'}. Save all to keep them.`);
  }

  async inspectIr(id: string, stage: IrStage) {
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) throw new Error('The document is no longer open.');
    return expect(await this.rpc({ kind: 'inspect_ir', document_id: id, version: document.server.version, stage }), 'ir_artifact').artifact;
  }

  async traceCode(id: string, maxSteps = 2000, args: string[] = []) {
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) throw new Error('The document is no longer open.');
    return expect(
      await this.rpc({ kind: 'trace_code', document_id: id, version: document.server.version, max_steps: maxSteps, args }),
      'trace_report',
    ).report;
  }

  closeAdob() { this.store.dispatch({ type: 'adobClosed' }); }
  setAdlGraphOpen(open: boolean) { this.store.dispatch({ type: 'adlGraphToggled', open }); }
  closeCodeGraph() { this.store.dispatch({ type: 'codeGraphClosed' }); }
  setStatus(message: string) { this.store.dispatch({ type: 'statusChanged', message }); }

  async analyzeFolder(folder = '') {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    const report = expect(await this.rpc({ kind: 'analyze_folder', folder }, workspaceId), 'folder_analysis').report;
    this.store.dispatch({ type: 'codeGraphLoaded', workspaceId, report });
    return report;
  }

  async close(id: string, discard = false) {
    clearTimeout(this.timers.get(id));
    this.timers.delete(id);
    this.clearAutoSaveTimer(id);
    if (discard) await this.inFlight.get(id)?.catch(() => {});
    else await this.flush(id);
    await this.rpc({ kind: 'close_document', document_id: id, discard });
    this.store.dispatch({ type: 'documentClosed', id });
  }

  async recovery(id: string, restore: boolean) {
    await this.flush(id);
    const revision = this.current.documents.byId[id]?.revision;
    if (revision === undefined) return;
    const snapshot = expect(await this.rpc({ kind: 'recovery', document_id: id, restore }), 'document').document;
    this.store.dispatch({ type: 'documentRecovered', document: snapshot, revision });
  }

  async trust() {
    const value = await this.rpc({ kind: 'trust' });
    if (value.kind === 'workspace') this.store.dispatch({ type: 'workspaceTrusted', workspace: value.workspace });
    this.autoStartAls();
  }

  async restrict() {
    const value = expect(await this.rpc({ kind: 'restrict' }), 'workspace');
    this.store.dispatch({ type: 'workspaceTrusted', workspace: value.workspace });
    this.store.dispatch({ type: 'languageStopped' });
    for (const id of [...this.current.terminals.order]) this.store.dispatch({ type: 'terminalClosed', id });
  }

  /** The store ignores problems of another session, file or version. */
  private replayDiagnostics() {
    for (const event of this.heldDiagnostics.values()) this.store.dispatch({ type: 'diagnosticsReceived', event });
  }

  async connectAls() {
    if (this.current.language.phase === 'connecting') throw new Error('ALS is already connecting.');
    await this.flushAll();
    this.heldDiagnostics.clear(); this.earlyStops.clear();
    this.store.dispatch({ type: 'languageRequested' });
    const generation = this.current.language.generation;
    try {
      const info = expect(await this.rpc({ kind: 'connect_als' }), 'language').info;
      this.store.dispatch({ type: 'languageConnected', generation, info });
      this.replayDiagnostics();
      if (this.earlyStops.has(info.session_id)) this.store.dispatch({ type: 'languageExited', sessionId: info.session_id, message: 'ALS stopped while connecting. Restart it to reconnect.' });
    } catch (error) {
      this.store.dispatch({ type: 'languageFailed', generation });
      throw error;
    } finally { this.earlyStops.clear(); }
  }

  async stopAls() {
    await this.rpc({ kind: 'stop_als' });
    this.store.dispatch({ type: 'languageStopped' });
  }

  async languageResult(kind: 'hover' | 'complete', id: string, line: number, character: number, text: string) {
    const language = this.current.language;
    if (language.phase !== 'connected') return null;
    await this.flush(id);
    const doc = this.current.documents.byId[id];
    if (!doc || doc.text !== text || doc.server.text !== text) return null;
    const revision = doc.revision;
    const value = await this.rpc({ kind, document_id: id, version: doc.server.version, line, character });
    const latest = this.current.documents.byId[id], latestLanguage = this.current.language;
    if (!latest || latest.revision !== revision || latestLanguage.phase !== 'connected' || latestLanguage.info.session_id !== language.info.session_id) return null;
    return expect(value, 'language_result').data;
  }

  setRunMode(mode: RunMode) {
    this.store.dispatch({ type: 'runModeChanged', mode });
  }

  /** Runs the active file and resolves when the process ends. `quiet` keeps stdout out of the Output panel. */
  private async runToEnd(mode: RunMode, args: string[], quiet = false) {
    if (this.capture) throw new Error('Stop the current run before starting another.');
    let finish!: Capture['finish'];
    const finished = new Promise<JobFinished | null>(resolve => { finish = resolve; });
    const capture: Capture = { jobId: null, stdout: '', stderr: '', truncated: false, quiet, finish };
    this.capture = capture;
    try {
      await this.run(mode, args);
      const event = await finished;
      if (!event) throw new Error('The run ended because the workspace closed.');
      return { ...capture, event };
    } finally { this.capture = null; }
  }

  /** Runs the file on every engine, one after another, so that their times are comparable. */
  async compareEngines(args: string[] = []) {
    const document = this.current.documents.activeId ? this.current.documents.byId[this.current.documents.activeId] : undefined;
    if (!document) return;
    let results = waitingResults();
    const update = (mode: RunMode, change: Partial<EngineResult>) => {
      results = results.map(r => r.mode === mode ? { ...r, ...change } : r);
      this.store.dispatch({ type: 'enginesChanged', comparison: { path: document.server.relative_path, results } });
    };
    for (const { mode } of ENGINES) {
      update(mode, { phase: 'running' });
      let run;
      try { run = await this.runToEnd(mode, args); }
      catch (error) { this.store.dispatch({ type: 'enginesChanged', comparison: null }); throw error; }
      const { event } = run;
      update(mode, { phase: 'done', stdout: run.stdout, stderr: run.stderr, exitCode: event.exit_code, wallMs: event.wall_duration_ms,
        interrupted: event.cancelled ? 'cancelled' : event.timed_out ? 'timed out' : run.truncated ? 'output limit' : null });
      if (event.cancelled) {
        for (const rest of results.filter(r => r.phase === 'waiting')) update(rest.mode, { phase: 'done', interrupted: 'cancelled' });
        return;
      }
    }
  }

  async runTests() {
    this.store.dispatch({ type: 'testReportLoaded', report: null });
    const { stdout, stderr, event } = await this.runToEnd('test_report', [], true);
    if (event.cancelled) return;
    if (event.timed_out) throw new Error('The tests did not finish within the time limit.');
    // Output of a test can precede the report.
    const start = stdout.startsWith('{') ? 0 : stdout.indexOf('\n{') + 1;
    if (!stdout.startsWith('{', start)) throw new Error(stderr.trim().split('\n').slice(-3).join(' ') || 'The test runner returned no report. See the Output panel.');
    await this.parseTestReport(stdout.slice(start));
  }

  async run(mode: RunMode = this.current.runMode, args: string[] = []) {
    await this.launch(mode, (document_id, version) => mode === 'interpreter' && args.length === 0
      ? this.rpc({ kind: 'run', document_id, version }).then(value => expect(value, 'job').job_id)
      : this.rpc({ kind: 'run_task', document_id, version, mode, args }).then(value => expect(value, 'job').job_id));
  }

  /** Runs the open file in the debugger. */
  async debug(args: string[] = [], stopOnEntry = false) {
    await this.launch('interpreter', (id, version) => this.debugger.start(id, version, args, stopOnEntry));
    if (this.debugger.view.phase !== 'off') this.setStatus('Debugging');
  }

  /** Returns when the program is gone, so that another one can start. */
  async stopDebugging() {
    if (this.debugger.view.phase === 'off') return;
    await this.cancelRun();
    await new Promise<void>((resolve, reject) => {
      const limit = setTimeout(() => { unsubscribe(); reject(new Error('The program did not stop in time.')); }, 5000);
      const unsubscribe = this.debugger.state.subscribe(view => { if (view.phase === 'off') { clearTimeout(limit); queueMicrotask(() => unsubscribe()); resolve(); } });
    });
  }

  private async launch(mode: RunMode, start: (documentId: string, version: number) => Promise<string>) {
    const id = this.current.documents.activeId;
    if (!id) return;
    if (this.current.jobs.starting || (this.current.jobs.activeId && this.current.jobs.byId[this.current.jobs.activeId]?.phase === 'running')) {
      throw new Error('Stop the current run before starting another.');
    }
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document || document.server.version !== document.server.saved_version) throw new Error('Save the current document before running.');
    this.store.dispatch({ type: 'jobRequested' });
    try {
      this.store.dispatch({ type: 'jobStarted', id: await start(id, document.server.version), mode });
    } catch (error) { this.store.dispatch({ type: 'jobFailed' }); throw error; }
  }

  async format(id = this.current.documents.activeId) {
    if (!id) return;
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before formatting with adesh.');
    await this.flush(id);
    const document = this.current.documents.byId[id];
    if (!document) return;
    if (!document.server.relative_path.endsWith('.adesh')) throw new Error('Format is available for .adesh source files only.');
    const revision = document.revision;
    const formatted = expect(await this.rpc({ kind: 'format', document_id: id, version: document.server.version }), 'formatted').text;
    const latest = this.current.documents.byId[id];
    if (!latest || latest.revision !== revision) {
      this.store.dispatch({ type: 'statusChanged', message: 'Format skipped because the document changed.' });
      return;
    }
    if (latest.text === formatted) {
      this.store.dispatch({ type: 'statusChanged', message: 'Already formatted' });
      return;
    }
    this.edit(id, formatted);
    this.store.dispatch({ type: 'statusChanged', message: 'Formatted with adesh format' });
  }

  async gitStatus() {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId || !this.current.workspace?.trusted) return;
    const status = expect(await this.rpc({ kind: 'git_status' }, workspaceId), 'git_state').status;
    this.store.dispatch({ type: 'gitLoaded', workspaceId, status });
  }

  async gitLog(limit = 30) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId || !this.current.workspace?.trusted) return;
    const commits = expect(await this.rpc({ kind: 'git_log', limit }, workspaceId), 'git_history').commits;
    this.store.dispatch({ type: 'gitLogLoaded', workspaceId, commits });
  }

  async gitDiff(path: string, staged: boolean) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId || !this.current.workspace?.trusted) return;
    const value = expect(await this.rpc({ kind: 'git_diff', path, staged }, workspaceId), 'git_diff');
    this.store.dispatch({ type: 'gitDiffOpened', workspaceId, diff: { path: value.path, staged: value.staged, patch: value.patch } });
  }

  closeDiff() {
    this.store.dispatch({ type: 'gitDiffClosed' });
  }

  private async gitMutate(action: Action, refreshLog = false) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before running Git actions.');
    const value = expect(await this.rpc(action, workspaceId), 'git_output');
    this.store.dispatch({ type: 'statusChanged', message: value.summary });
    await this.gitStatus();
    if (refreshLog) await this.gitLog();
    return value;
  }

  async gitInit() { await this.gitMutate({ kind: 'git_init' }, true); }
  async gitStage(paths: string[]) { await this.gitMutate({ kind: 'git_stage', paths }); }
  async gitStageAll() { await this.gitMutate({ kind: 'git_stage_all' }); }
  async gitUnstage(paths: string[]) { await this.gitMutate({ kind: 'git_unstage', paths }); }
  async gitDiscard(path: string) {
    await this.gitMutate({ kind: 'git_discard', path });
    if (this.current.gitDiff?.path === path) this.store.dispatch({ type: 'gitDiffClosed' });
  }
  async gitCommit(message: string) { await this.gitMutate({ kind: 'git_commit', message }, true); }
  async gitCheckout(branch: string) {
    this.store.dispatch({ type: 'gitDiffClosed' });
    await this.gitMutate({ kind: 'git_checkout', branch }, true);
  }
  async gitCreateBranch(name: string) { await this.gitMutate({ kind: 'git_create_branch', name }, true); }
  async gitPull() { await this.gitMutate({ kind: 'git_pull' }, true); }
  async gitPush() { await this.gitMutate({ kind: 'git_push' }, true); }

  async githubInfo() {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId || !this.current.workspace?.trusted) return;
    const info = expect(await this.rpc({ kind: 'git_hub_info' }, workspaceId), 'git_hub_state').info;
    this.store.dispatch({ type: 'githubLoaded', workspaceId, info });
  }

  async githubCreatePr(title: string, body: string, base: string | null, draft: boolean) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before creating a pull request.');
    const value = expect(await this.rpc({ kind: 'git_hub_create_pr', title, body, base, draft }, workspaceId), 'git_output');
    this.store.dispatch({ type: 'statusChanged', message: value.output || value.summary });
    await this.githubInfo();
    return value.output;
  }

  async adlStatus() {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId || !this.current.workspace?.trusted) return;
    const status = expect(await this.rpc({ kind: 'adl_status' }, workspaceId), 'adl_state').status;
    this.store.dispatch({ type: 'adlLoaded', workspaceId, status });
  }

  async adlAction(command: AdlCommand, pkg: string | null = null, version: string | null = null) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before running adl commands.');
    const value = expect(await this.rpc({ kind: 'adl_action', command, package: pkg, version }, workspaceId), 'adl_output');
    this.store.dispatch({ type: 'adlOutputChanged', output: value.output || value.summary });
    this.store.dispatch({ type: 'statusChanged', message: value.summary });
    if (command !== 'why') await this.adlStatus();
    return value;
  }

  async saveAll() {
    for (const id of [...this.current.documents.order]) {
      const doc = this.current.documents.byId[id];
      if (doc && (doc.revision !== doc.acknowledgedRevision || doc.server.version !== doc.server.saved_version)) await this.save(id);
    }
  }

  async cancelRun() { await this.rpc({ kind: 'cancel_run' }); }

  async findFiles(query: string) {
    if (!this.current.workspace) return [];
    return expect(await this.rpc({ kind: 'find_files', query }), 'files').entries;
  }

  async searchText(query: string, caseSensitive: boolean) {
    if (!this.current.workspace) return { matches: [], truncated: false };
    const value = expect(await this.rpc({ kind: 'search_text', query, case_sensitive: caseSensitive }), 'search_results');
    return { matches: value.matches, truncated: value.truncated };
  }

  async openEntry(entryId: string) { await this.open(entryId); }

  async startTerminal(cols = 100, rows = 24) {
    const workspaceId = this.current.workspace?.workspace_id;
    if (!workspaceId) throw new Error('Open a workspace folder first.');
    if (!this.current.workspace?.trusted) throw new Error('Trust this workspace before opening a terminal.');
    const value = expect(await this.rpc({ kind: 'terminal_start', cols, rows }, workspaceId), 'terminal');
    this.store.dispatch({ type: 'terminalOpened', id: value.terminal_id, shell: value.shell, workspaceId });
    return value.terminal_id;
  }
  selectTerminal(id: string) { this.store.dispatch({ type: 'terminalSelected', id }); }
  async terminalWrite(id: string, data: string) { await this.rpc({ kind: 'terminal_write', terminal_id: id, data }); }
  async terminalResize(id: string, cols: number, rows: number) { await this.rpc({ kind: 'terminal_resize', terminal_id: id, cols, rows }); }
  async terminalRead(id: string) {
    const value = expect(await this.rpc({ kind: 'terminal_read', terminal_id: id }), 'terminal_output');
    if (value.exited) this.store.dispatch({ type: 'terminalExited', id });
    return value;
  }
  async closeTerminal(id: string) {
    try { await this.rpc({ kind: 'terminal_close', terminal_id: id }); }
    finally { this.store.dispatch({ type: 'terminalClosed', id }); }
  }
  clearOutput() { this.store.dispatch({ type: 'outputCleared' }); }
  async settings(settings: Settings) {
    await this.rpc({ kind: 'settings', settings });
    this.store.dispatch({ type: 'settingsSaved', settings });
    if (settings.auto_save === 'after_delay') {
      for (const id of this.current.documents.order) {
        if (this.canAutoSave(id)) this.scheduleAutoSave(id);
      }
    } else {
      this.clearAutoSaveTimers();
    }
  }

  private async prepareClose(closeId: string) {
    this.store.dispatch({ type: 'closeStarted' });
    let canClose = false;
    try { await this.flushAll(); canClose = true; }
    catch (error) { this.report(error); }
    try { await this.rpc({ kind: 'confirm_close', close_id: closeId, can_close: canClose }); }
    catch (error) { this.report(error); }
    finally { this.store.dispatch({ type: 'closeFinished' }); }
  }

  event(event: StudioEvent) {
    if (this.disposed) return;
    const capture = this.capture;
    if (capture && (event.kind === 'output' || event.kind === 'job_finished')) {
      // Output can arrive before the reply that names the job.
      capture.jobId ??= event.job_id;
      if (capture.jobId === event.job_id) {
        if (event.kind === 'output') {
          if (event.truncated) capture.truncated = true;
          else if (event.stream === 'stdout') capture.stdout += event.text;
          else capture.stderr += event.text;
          if (capture.quiet && event.stream === 'stdout') return;
        } else capture.finish(event);
      }
    }
    switch (event.kind) {
      case 'close_requested': void this.prepareClose(event.close_id); break;
      case 'adi_turn': this.adi.handle(event.turn_id, event.event); break;
      case 'output': this.store.dispatch({ type: 'jobEvent', event }); break;
      case 'job_finished':
        this.store.dispatch({ type: 'jobEvent', event });
        this.debugger.handle(event);
        void this.loadBuildHistory().catch(() => {});
        break;
      case 'debug_stopped':
      case 'debug_placed': this.debugger.handle(event); break;
      case 'language_stopped':
        if (this.current.language.phase === 'connecting' && this.earlyStops.size < 16) this.earlyStops.add(event.session_id);
        this.store.dispatch({ type: 'languageExited', sessionId: event.session_id, message: event.message });
        break;
      case 'diagnostics':
        this.heldDiagnostics.delete(event.uri);
        if (this.heldDiagnostics.size >= 256) this.heldDiagnostics.delete(this.heldDiagnostics.keys().next().value!);
        this.heldDiagnostics.set(event.uri, event);
        this.store.dispatch({ type: 'diagnosticsReceived', event });
    }
  }
}
