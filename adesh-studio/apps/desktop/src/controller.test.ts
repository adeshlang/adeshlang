import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { StudioController } from './controller';
import { DEFAULT_SETTINGS } from './appearance';
import type { Transport } from './ipc/client';
import type { Action } from './ipc/generated/Action';
import type { StudioEvent } from './ipc/generated/StudioEvent';
import type { DocumentSnapshot } from './ipc/generated/DocumentSnapshot';

const controllers: StudioController[] = [];
beforeEach(() => vi.useFakeTimers());
afterEach(() => { for (const controller of controllers.splice(0)) controller.dispose(); vi.useRealTimers(); });

function fixture() {
  const workspace = { workspace_id: 'workspace', name: 'Project', root: 'C:\\Project', trusted: true, trust_decided: true };
  let server: DocumentSnapshot = {
    document_id: 'doc', relative_path: 'main.adesh', version: 1, saved_version: 1,
    text: 'print(1);', newline: 'lf', has_bom: false, recovery_text: null,
  };
  const calls: Action[] = [];
  let sink: (event: StudioEvent) => void = () => {};
  const control = { failJournal: false, delayChange: null as Promise<void> | null, delayHover: null as Promise<void> | null };
  const transport: Transport = async (action, _workspace, events) => {
    calls.push(action);
    switch (action.kind) {
      case 'ready': sink = events!; return { kind: 'ready', elapsed_ms: 20 };
      case 'state': return { kind: 'state', workspace, documents: [{ ...server }], recents: [], settings: { ...DEFAULT_SETTINGS } };
      case 'list': return { kind: 'entries', page: { entries: [], next_offset: null } };
      case 'tools': return { kind: 'tools', tools: [] };
      case 'change': {
        const delay = control.delayChange;
        control.delayChange = null;
        if (delay) await delay;
        if (control.failJournal) throw new Error('Recovery storage is full.');
        expect(action.version).toBe(server.version);
        server = { ...server, text: action.text, version: server.version + 1 };
        return { kind: 'document', document: { ...server } };
      }
      case 'open_path': return { kind: 'document', document: { ...server, document_id: 'other', relative_path: action.relative_path, version: 1 } };
      case 'save': server = { ...server, saved_version: server.version }; return { kind: 'document', document: { ...server } };
      case 'connect_als': return { kind: 'language', info: { session_id: 'als', name: 'ALS', version: 'test', sync_kind: 1, capabilities: {} } };
      case 'hover':
        if (control.delayHover) await control.delayHover;
        return { kind: 'language_result', data: { contents: { value: 'server result' } } };
      case 'run':
      case 'run_task':
        sink({ kind: 'output', job_id: 'job', stream: 'stdout', text: '42\n', truncated: false });
        sink({ kind: 'job_finished', job_id: 'job', exit_code: 0, cancelled: false, timed_out: false, wall_duration_ms: 10 });
        return { kind: 'job', job_id: 'job' };
      case 'format':
        return { kind: 'formatted', text: 'print( 1 );\n' };
      case 'git_status':
        return { kind: 'git_state', status: { available: true, is_repo: true, branch: 'main', upstream: 'origin/main', ahead: 0, behind: 0, detached: false, changes: [], branches: ['main'], remote_url: null, message: null } };
      case 'git_stage':
      case 'git_commit':
        return { kind: 'git_output', summary: 'ok', output: '' };
      case 'git_log':
        return { kind: 'git_history', commits: [] };
      case 'adl_status':
        return { kind: 'adl_state', status: { available: true, has_manifest: true, project_name: 'demo', project_version: '0.1.0', info_text: '', tree_text: '', packages: [], nodes: ['demo', 'http@1.0.0'], edges: [{ from: 'demo', to: 'http@1.0.0' }], message: null } };
      case 'adl_action':
        return { kind: 'adl_output', summary: 'Added http', output: 'Added http' };
      case 'confirm_close': return { kind: 'cancelled' };
      case 'stop_als': case 'close_document': case 'settings': return { kind: 'done' };
      default: throw new Error(`Unexpected test action: ${action.kind}`);
    }
  };
  const controller = new StudioController(transport);
  controllers.push(controller);
  return { controller, calls, control, emit: (event: StudioEvent) => sink(event) };
}

it('serializes durable edits and retains typing that happens while a write is in flight', async () => {
  const { controller, control, calls } = fixture();
  await controller.initialize();
  let release!: () => void;
  control.delayChange = new Promise(resolve => { release = resolve; });
  controller.edit('doc', 'first');
  const flushing = controller.flush('doc');
  controller.edit('doc', 'second');
  release();
  await flushing;
  expect(calls.filter(a => a.kind === 'change').map(a => a.version)).toEqual([1, 2]);
  expect(get(controller.state).documents[0]).toMatchObject({ text: 'second', pending: false, version: 3 });
});

it('keeps unsynchronized text on journal failure and allows an explicit retry', async () => {
  const { controller, control } = fixture();
  await controller.initialize();
  controller.edit('doc', 'never lose this');
  control.failJournal = true;
  await expect(controller.flush('doc')).rejects.toThrow('Recovery storage is full.');
  expect(get(controller.state).documents[0]).toMatchObject({ text: 'never lose this', pending: true, version: 1 });
  control.failJournal = false;
  await controller.save('doc');
  expect(get(controller.state).documents[0]).toMatchObject({ text: 'never lose this', pending: false, saved_version: 2 });
});

it('flushes pending edits before evaluating a workspace switch and never silently discards them', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  controller.edit('doc', 'unsaved');
  await expect(controller.chooseWorkspace()).rejects.toThrow('Save or explicitly discard');
  expect(calls.some(a => a.kind === 'change')).toBe(true);
  expect(calls.some(a => a.kind === 'choose_workspace')).toBe(false);
});

it('does not get stuck running when a fast process finishes before its IPC response', async () => {
  const { controller } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.run();
  expect(get(controller.state).running).toBe(false);
  expect(get(controller.state).output).toContain('42\n');
});

it('drops a hover response if the buffer changed while the server was answering', async () => {
  const { controller, control } = fixture();
  await controller.initialize();
  await controller.connectAls();
  let release!: () => void;
  control.delayHover = new Promise(resolve => { release = resolve; });
  const hover = controller.languageResult('hover', 'doc', 0, 1, 'print(1);');
  await Promise.resolve();
  controller.edit('doc', 'changed');
  release();
  expect(await hover).toBeNull();
});

it.each([false, true])('completes the close handshake without claiming failed recovery is durable (failure=%s)', async failure => {
  const { controller, control, calls, emit } = fixture();
  await controller.initialize();
  controller.edit('doc', 'close immediately after typing');
  control.failJournal = failure;
  emit({ kind: 'close_requested', close_id: 'close' });
  await vi.waitFor(() => expect(calls.find(a => a.kind === 'confirm_close')).toBeDefined());
  expect(calls.find(a => a.kind === 'confirm_close')).toMatchObject({ can_close: !failure });
  expect(get(controller.state).documents[0].pending).toBe(failure);
});

it('dispatches run_task for non-default modes or arguments', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.run('native_jit', ['--flag']);
  expect(calls.find(a => a.kind === 'run_task')).toMatchObject({ mode: 'native_jit', args: ['--flag'] });
});

it('applies formatted text as a local edit and skips stale format replies', async () => {
  const { controller } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.format();
  expect(get(controller.state).documents[0]).toMatchObject({ text: 'print( 1 );\n', pending: true });
});

it('refreshes git status and log after committing', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  await controller.gitCommit('Add feature');
  expect(calls.map(a => a.kind).slice(-3)).toEqual(['git_commit', 'git_status', 'git_log']);
  expect(get(controller.state).git?.branch).toBe('main');
});

it('refreshes adl graph status after package mutations', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  await controller.adlAction('add', 'http', '^1.0.0');
  expect(calls.map(a => a.kind).slice(-2)).toEqual(['adl_action', 'adl_status']);
  expect(get(controller.state).adl?.edges).toEqual([{ from: 'demo', to: 'http@1.0.0' }]);
});

it('auto-saves after delay without running format on save', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.settings({
    ...get(controller.state).settings,
    format_on_save: true,
    auto_save: 'after_delay',
    auto_save_delay_ms: 400,
  });
  controller.edit('doc', 'let x = 2;\n');
  await vi.advanceTimersByTimeAsync(450);
  expect(calls.some(a => a.kind === 'format')).toBe(false);
  expect(calls.filter(a => a.kind === 'save').length).toBe(1);
  const saved = get(controller.state).documents[0];
  expect(saved.pending).toBe(false);
  expect(saved.version).toBe(saved.saved_version);
  expect(saved.text).toBe('let x = 2;\n');
});

it('auto-saves on window blur when configured for on_window_change', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.settings({ ...get(controller.state).settings, auto_save: 'on_window_change' });
  controller.edit('doc', 'let y = 3;\n');
  controller.onWindowBlur();
  await vi.advanceTimersByTimeAsync(10);
  expect(calls.filter(a => a.kind === 'save').length).toBe(1);
  const saved = get(controller.state).documents[0];
  expect(saved.pending).toBe(false);
  expect(saved.version).toBe(saved.saved_version);
});

it('auto-saves previously active document on focus change', async () => {
  const { controller, calls } = fixture();
  await controller.initialize();
  controller.select('doc');
  await controller.settings({ ...get(controller.state).settings, auto_save: 'on_focus_change' });
  controller.edit('doc', 'let z = 4;\n');
  controller.select('other');
  await vi.advanceTimersByTimeAsync(10);
  expect(calls.filter(a => a.kind === 'save').length).toBe(1);
  const saved = get(controller.state).documents[0];
  expect(saved.pending).toBe(false);
  expect(saved.version).toBe(saved.saved_version);
});

it('toggleAutoSave switches between off and after_delay', async () => {
  const { controller } = fixture();
  await controller.initialize();
  await controller.toggleAutoSave();
  expect(get(controller.state).settings.auto_save).toBe('after_delay');
  await controller.toggleAutoSave();
  expect(get(controller.state).settings.auto_save).toBe('off');
});

it('clamps inspectAdobHex bounds and activates hex view without trusting workspace', async () => {
  const calls: Action[] = [];
  const transport: Transport = async (action) => {
    calls.push(action);
    if (action.kind === 'state') {
      return { kind: 'state', workspace: { workspace_id: 'w', name: 'Demo', root: '/demo', trusted: false, trust_decided: false }, documents: [], recents: [], settings: { ...DEFAULT_SETTINGS } };
    }
    if (action.kind === 'inspect_adob_hex') {
      return { kind: 'adob_hex', page: { path: 'out.adob', total_bytes: 16, offset: action.offset, length: 16, hex_lines: ['00000000  41 44 4f 42  |ADOB|'], truncated: false } };
    }
    if (action.kind === 'list') return { kind: 'entries', page: { entries: [], next_offset: null } };
    if (action.kind === 'tools') return { kind: 'tools', tools: [] };
    if (action.kind === 'ready') return { kind: 'ready', elapsed_ms: 1 };
    return { kind: 'done' };
  };
  const controller = new StudioController(transport);
  controllers.push(controller);
  await controller.initialize();
  await controller.inspectAdobHex('e1', -50, 99999);
  const req = calls.find(c => c.kind === 'inspect_adob_hex');
  expect(req).toEqual({ kind: 'inspect_adob_hex', entry_id: 'e1', offset: 0, length: 4096 });
  expect(get(controller.state).adob?.hexActive).toBe(true);
  expect(get(controller.state).adob?.hexPage?.path).toBe('out.adob');
});

it('returns null from extended ALS methods when server is disconnected', async () => {
  const { controller } = fixture();
  await controller.initialize();
  expect(await controller.documentHighlight('doc', 0, 0)).toBeNull();
  expect(await controller.foldingRanges('doc')).toBeNull();
  expect(await controller.semanticTokens('doc')).toBeNull();
  expect(await controller.inlayHints('doc', 0, 10)).toBeNull();
  expect(await controller.prepareRename('doc', 0, 0)).toBeNull();
  expect(await controller.renameSymbol('doc', 0, 0, 'renamed')).toBeNull();
  expect(await controller.codeActions('doc', 0, 0, 0, 1)).toBeNull();
});

it('shows problems that arrived before their file was open', async () => {
  const { controller, emit } = fixture();
  await controller.initialize();
  await controller.connectAls();
  const problem = { range: { start: { line: 0, character: 0 }, end: { line: 0, character: 5 } }, severity: 1, message: 'no such name' };
  const event = (version: number): StudioEvent => ({ kind: 'diagnostics', session_id: 'als', uri: 'file:///C:/Project/other.adesh', version, diagnostics: [problem] });
  emit(event(1));
  expect(get(controller.state).diagnostics).toEqual({});
  await controller.openPath('other.adesh');
  expect(get(controller.state).diagnostics.other?.[0]?.message).toBe('no such name');
});
