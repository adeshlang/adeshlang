import { describe, expect, it } from 'vitest';
import { initialState, reduceStudio, type StudioAction } from './reducer';
import { selectUiState } from './selectors';
import { workspaceFileUri } from './uris';
import type { DocumentSnapshot } from '../ipc/generated/DocumentSnapshot';

const workspace = { workspace_id: 'workspace', name: 'Project', root: 'C:\\Project', trusted: false, trust_decided: true };
const document: DocumentSnapshot = {
  document_id: 'doc', relative_path: 'main.adesh', version: 1, saved_version: 1,
  text: 'print(1);', newline: 'lf', has_bom: false, recovery_text: null,
};
function loaded() {
  let state = reduceStudio(initialState(), { type: 'workspaceOpened', workspace });
  return reduceStudio(state, { type: 'documentOpened', document, workspaceId: workspace.workspace_id });
}
const dispatch = (actions: StudioAction[]) => actions.reduce(reduceStudio, loaded());

describe('normalized document transitions', () => {
  it('updates renamed paths without replacing newer local typing, and clears deleted documents', () => {
    let state = dispatch([{ type: 'documentEdited', id: 'doc', text: 'typing' }]);
    state = reduceStudio(state, { type: 'entriesChanged', workspaceId: 'workspace', documents: [{ ...document, relative_path: 'source/new.rs' }], languageStopped: true });
    expect(selectUiState(state).documents[0]).toMatchObject({ relative_path: 'source/new.rs', text: 'typing', pending: true });
    state = reduceStudio(state, { type: 'entriesChanged', workspaceId: 'workspace', documents: [], languageStopped: true });
    expect(selectUiState(state).documents).toEqual([]);
    expect(state.documents.activeId).toBeNull();
  });
  it('clears workspace-scoped state when the folder closes but retains preferences', () => {
    const state = reduceStudio(loaded(), { type: 'workspaceClosed' });
    expect(state.workspace).toBeNull();
    expect(state.documents.order).toEqual([]);
    expect(state.explorer.pages).toEqual({});
    expect(state.language.phase).toBe('stopped');
  });
  it('deduplicates opens and preserves newer local edits across acknowledgements', () => {
    let state = dispatch([
      { type: 'documentOpened', document, workspaceId: workspace.workspace_id },
      { type: 'documentEdited', id: 'doc', text: 'first' },
      { type: 'documentEdited', id: 'doc', text: 'second' },
      { type: 'documentAcknowledged', document: { ...document, version: 2, text: 'first' }, revision: 1 },
    ]);
    expect(state.documents.order).toEqual(['doc']);
    expect(selectUiState(state).documents[0]).toMatchObject({ text: 'second', pending: true, version: 2 });
    state = reduceStudio(state, { type: 'documentAcknowledged', document: { ...document, version: 3, text: 'second' }, revision: 2 });
    expect(selectUiState(state).documents[0]).toMatchObject({ text: 'second', pending: false, version: 3 });
  });

  it('rejects stale acknowledgements and preserves edits made during save', () => {
    let state = dispatch([
      { type: 'documentEdited', id: 'doc', text: 'first' },
      { type: 'documentAcknowledged', document: { ...document, version: 2, text: 'first' }, revision: 1 },
      { type: 'documentEdited', id: 'doc', text: 'typing while saving' },
      { type: 'documentSaved', document: { ...document, version: 2, saved_version: 2, text: 'first' } },
    ]);
    expect(selectUiState(state).documents[0]).toMatchObject({ text: 'typing while saving', pending: true, saved_version: 2 });
    const previous = state;
    state = reduceStudio(state, { type: 'documentAcknowledged', document, revision: 0 });
    expect(state).toBe(previous);
  });

  it('clears document state on workspace switch and ignores late replies', () => {
    let state = loaded();
    state = reduceStudio(state, { type: 'workspaceOpened', workspace: { ...workspace, workspace_id: 'other' } });
    state = reduceStudio(state, { type: 'documentOpened', document, workspaceId: 'workspace' });
    expect(state.documents.order).toEqual([]);
    expect(selectUiState(state).documents).toEqual([]);
  });
});

it('keeps busy state until every overlapping operation finishes', () => {
  let state = dispatch([{ type: 'operationStarted', id: 'a' }, { type: 'operationStarted', id: 'b' }, { type: 'operationFinished', id: 'a' }]);
  expect(selectUiState(state).busy).toBe(true);
  state = reduceStudio(state, { type: 'operationFinished', id: 'b' });
  expect(selectUiState(state).busy).toBe(false);
});

it('keeps early output and exit events when a fast job finishes before its invoke reply', () => {
  const finished = { kind: 'job_finished' as const, job_id: 'job', exit_code: 0, cancelled: false, timed_out: false, wall_duration_ms: 10 };
  let state = dispatch([
    { type: 'jobRequested' },
    { type: 'jobEvent', event: { kind: 'output', job_id: 'job', stream: 'stdout', text: '42\n', truncated: false } },
    { type: 'jobEvent', event: finished },
    { type: 'jobStarted', id: 'job' },
  ]);
  expect(selectUiState(state)).toMatchObject({ running: false, jobId: 'job' });
  expect(selectUiState(state).output).toContain('42\n');
  const previous = state;
  state = reduceStudio(state, { type: 'jobEvent', event: finished });
  expect(state).toBe(previous);
});

it('accepts diagnostics only for the current session and acknowledged document version', () => {
  const info = { session_id: 'session', name: 'ALS', version: 'test', sync_kind: 1, capabilities: {} };
  const event = { kind: 'diagnostics' as const, session_id: 'session', uri: 'file:///C:/Project/main.adesh', version: 1,
    diagnostics: [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } }, severity: 1, message: 'real server diagnostic' }] };
  let state = dispatch([{ type: 'languageRequested' }]);
  state = reduceStudio(state, { type: 'languageConnected', generation: state.language.generation, info });
  state = reduceStudio(state, { type: 'diagnosticsReceived', event: { ...event, session_id: 'old' } });
  expect(selectUiState(state).diagnostics).toEqual({});
  state = reduceStudio(state, { type: 'diagnosticsReceived', event });
  expect(selectUiState(state).diagnostics.doc).toHaveLength(1);
  state = reduceStudio(state, { type: 'documentEdited', id: 'doc', text: 'newer' });
  expect(selectUiState(state).diagnostics.doc).toBeUndefined();
  state = reduceStudio(state, { type: 'diagnosticsReceived', event });
  expect(selectUiState(state).diagnostics.doc).toBeUndefined();
});

it('creates file URIs without collapsing case-sensitive paths or special characters', () => {
  expect(workspaceFileUri('/tmp/Project', '日本語 #1.adesh')).toBe('file:///tmp/Project/%E6%97%A5%E6%9C%AC%E8%AA%9E%20%231.adesh');
  expect(workspaceFileUri('\\\\?\\C:\\Project', 'main.adesh')).toBe('file:///C:/Project/main.adesh');
  expect(workspaceFileUri('\\\\server\\share', 'a b.adesh')).toBe('file://server/share/a%20b.adesh');
});

describe('terminal sessions', () => {
  it('tracks numbered sessions, exit, closing selection, and workspace reset', () => {
    let state = dispatch([
      { type: 'terminalOpened', id: 't1', shell: 'PowerShell', workspaceId: workspace.workspace_id },
      { type: 'terminalOpened', id: 't2', shell: 'PowerShell', workspaceId: workspace.workspace_id },
      { type: 'terminalOpened', id: 'stale', shell: 'PowerShell', workspaceId: 'other' },
      { type: 'terminalSelected', id: 't1' },
      { type: 'terminalExited', id: 't1' },
    ]);
    expect(selectUiState(state).terminals.map(t => [t.title, t.exited])).toEqual([['PowerShell 1', true], ['PowerShell 2', false]]);
    state = reduceStudio(state, { type: 'terminalClosed', id: 't1' });
    expect(state.terminals.activeId).toBe('t2');
    state = reduceStudio(state, { type: 'workspaceOpened', workspace: { ...workspace, workspace_id: 'next' } });
    expect(state.terminals.order).toEqual([]);
    state = reduceStudio(state, { type: 'terminalOpened', id: 't3', shell: 'PowerShell', workspaceId: 'next' });
    expect(state.terminals.byId.t3.title).toBe('PowerShell 3');
  });
});

describe('git, github, and run mode transitions', () => {
  it('tracks run mode and clears git/github/diff state on restrict or workspace close', () => {
    let state = reduceStudio(loaded(), { type: 'workspaceTrusted', workspace: { ...workspace, trusted: true } });
    state = reduceStudio(state, { type: 'runModeChanged', mode: 'native_jit' });
    state = reduceStudio(state, { type: 'gitLoaded', workspaceId: workspace.workspace_id, status: {
      available: true, is_repo: true, branch: 'main', upstream: 'origin/main', ahead: 1, behind: 0,
      detached: false, changes: [], branches: ['main'], remote_url: null, message: null,
    } });
    state = reduceStudio(state, { type: 'gitDiffOpened', workspaceId: workspace.workspace_id, diff: { path: 'main.adesh', staged: false, patch: '@@' } });
    expect(selectUiState(state).runMode).toBe('native_jit');
    expect(selectUiState(state).git?.branch).toBe('main');
    expect(selectUiState(state).gitDiff?.path).toBe('main.adesh');
    state = reduceStudio(state, { type: 'workspaceTrusted', workspace: { ...workspace, trusted: false } });
    expect(selectUiState(state).git).toBeNull();
    expect(selectUiState(state).gitDiff).toBeNull();
    expect(selectUiState(state).github).toBeNull();
  });

  it('ignores stale git replies from a previous workspace', () => {
    const state = reduceStudio(loaded(), { type: 'gitLoaded', workspaceId: 'stale', status: {
      available: true, is_repo: true, branch: 'old', upstream: null, ahead: 0, behind: 0,
      detached: false, changes: [], branches: [], remote_url: null, message: null,
    } });
    expect(selectUiState(state).git).toBeNull();
  });

  it('manages adl graph, adob inspector, and references views cleanly', () => {
    let state = reduceStudio(loaded(), { type: 'workspaceTrusted', workspace: { ...workspace, trusted: true } });
    state = reduceStudio(state, { type: 'adlGraphToggled', open: true });
    expect(selectUiState(state).adlGraphOpen).toBe(true);
    state = reduceStudio(state, { type: 'adobOpened', workspaceId: workspace.workspace_id, adob: { entryId: 'e1', path: 'out.adob', mode: 'inspect', output: 'ADOB' } });
    expect(selectUiState(state).adlGraphOpen).toBe(false);
    expect(selectUiState(state).adob?.path).toBe('out.adob');
    state = reduceStudio(state, { type: 'workspaceTrusted', workspace: { ...workspace, trusted: false } });
    expect(selectUiState(state).adob).toBeNull();
    expect(selectUiState(state).adl).toBeNull();
  });

  it('tracks build history per workspace and ignores stale replies', () => {
    const run = { id: 'r1', document_path: 'main.adesh', mode: 'interpreter', exit_code: 0, cancelled: false, timed_out: false, wall_duration_ms: 42, started_at_ms: 1000 };
    let state = reduceStudio(loaded(), { type: 'buildHistoryLoaded', workspaceId: 'stale', runs: [run] });
    expect(selectUiState(state).buildHistory).toEqual([]);
    state = reduceStudio(state, { type: 'buildHistoryLoaded', workspaceId: workspace.workspace_id, runs: [run] });
    expect(selectUiState(state).buildHistory).toEqual([run]);
    state = reduceStudio(state, { type: 'workspaceClosed' });
    expect(selectUiState(state).buildHistory).toEqual([]);
  });

  it('stores embedded board registry and parsed test reports', () => {
    const board = {
      id: 'b1', name: 'Cortex-M4F', mcu: 'M4F', arch: 'thumbv7em-none-eabihf', isa: 'Thumb-2',
      abi: 'eabihf', cpu_features: [], memory_map: [], required_toolchain: 'adesh',
      flashing_method: null, debug_probe: null, support_state: 'experimental' as const,
      verification_evidence: null, limitations: ['return-only'],
    };
    const report = {
      schema_version: null, total: 1, passed: 1, failed: 0, skipped: 0,
      tests: [{ name: 'ok_test', status: 'passed' as const, duration_ms: 1.0, message: null, stack_trace: null, file: null, line: null, backends: [] }],
    };
    let state = reduceStudio(loaded(), { type: 'boardsLoaded', boards: [board] });
    expect(selectUiState(state).boards).toEqual([board]);
    state = reduceStudio(state, { type: 'testReportLoaded', report });
    expect(selectUiState(state).testReport?.passed).toBe(1);
  });
});
