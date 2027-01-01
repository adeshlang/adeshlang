import type { StudioState, UiState } from './types';

export function selectUiState(state: StudioState): UiState {
  const job = state.jobs.activeId ? state.jobs.byId[state.jobs.activeId] : undefined;
  const documents = state.documents.order.map(id => {
    const document = state.documents.byId[id];
    return { ...document.server, text: document.text, pending: document.revision !== document.acknowledgedRevision };
  });
  const diagnostics = Object.fromEntries(Object.entries(state.diagnostics).filter(([id, entry]) => {
    const doc = state.documents.byId[id];
    return doc && doc.revision === doc.acknowledgedRevision && doc.server.version === entry.version;
  }).map(([id, entry]) => [id, entry.items]));
  return {
    workspace: state.workspace, documents, activeId: state.documents.activeId,
    recents: state.recents, settings: state.settings, entries: state.explorer.pages, expanded: state.explorer.expanded,
    tools: state.tools, language: state.language.phase === 'connected' ? state.language.info : null,
    diagnostics, references: state.references,
    output: job?.output ?? '', running: state.jobs.starting || job?.phase === 'running',
    jobId: state.jobs.activeId, runMode: state.runMode,
    buildHistory: state.buildHistory,
    boards: state.boards,
    testReport: state.testReport,
    engines: state.engines,
    git: state.git, gitLog: state.gitLog, gitDiff: state.gitDiff, github: state.github,
    adl: state.adl, adlOutput: state.adlOutput, adlGraphOpen: state.adlGraphOpen,
    codeGraph: state.codeGraph,
    adob: state.adob, doctor: state.doctor,
    busy: Object.values(state.operations).includes(false),
    toolBusy: Object.keys(state.operations).length > 0,
    error: state.error, status: state.status, readyMs: state.readyMs, closing: state.closing,
    terminals: state.terminals.order.map(id => state.terminals.byId[id]), activeTerminalId: state.terminals.activeId,
  };
}
