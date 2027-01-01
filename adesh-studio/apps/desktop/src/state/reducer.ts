import type { StudioState, DocumentState, JobState, DiffState, AdobState, DoctorState, ReferencesState } from './types';
import type { DocumentSnapshot } from '../ipc/generated/DocumentSnapshot';
import type { WorkspaceInfo } from '../ipc/generated/WorkspaceInfo';
import type { Settings } from '../ipc/generated/Settings';
import { DEFAULT_SETTINGS } from '../appearance';
import type { EntryPage } from '../ipc/generated/EntryPage';
import type { RecentWorkspace } from '../ipc/generated/RecentWorkspace';
import type { ToolInfo } from '../ipc/generated/ToolInfo';
import type { LanguageInfo } from '../ipc/generated/LanguageInfo';
import type { StudioEvent } from '../ipc/generated/StudioEvent';
import type { RunMode } from '../ipc/generated/RunMode';
import type { GitStatus } from '../ipc/generated/GitStatus';
import type { GitCommit } from '../ipc/generated/GitCommit';
import type { GitHubInfo } from '../ipc/generated/GitHubInfo';
import type { AdlStatus } from '../ipc/generated/AdlStatus';
import type { BuildRunRecord } from '../ipc/generated/BuildRunRecord';
import type { BoardProfile } from '../ipc/generated/BoardProfile';
import type { TestRunReport } from '../ipc/generated/TestRunReport';
import type { EngineComparison } from '../engines';
import { canonicalUri, workspaceFileUri } from './uris';

export type StudioAction =
  | { type: 'bootstrapped'; workspace: WorkspaceInfo | null; settings: Settings; recents: RecentWorkspace[]; elapsedMs: number }
  | { type: 'workspaceOpened' | 'workspaceTrusted'; workspace: WorkspaceInfo }
  | { type: 'workspaceClosed' }
  | { type: 'entriesChanged'; workspaceId: string; documents: DocumentSnapshot[]; languageStopped: boolean }
  | { type: 'recentsLoaded'; recents: RecentWorkspace[] }
  | { type: 'toolsLoaded'; tools: ToolInfo[] }
  | { type: 'doctorLoaded'; report: DoctorState }
  | { type: 'buildHistoryLoaded'; workspaceId: string; runs: BuildRunRecord[] }
  | { type: 'boardsLoaded'; boards: BoardProfile[] }
  | { type: 'testReportLoaded'; report: TestRunReport | null }
  | { type: 'enginesChanged'; comparison: EngineComparison | null }
  | { type: 'settingsSaved'; settings: Settings }
  | { type: 'directoryLoaded'; directory: string; workspaceId: string; page: EntryPage; offset: number }
  | { type: 'directoryToggled'; directory: string }
  | { type: 'documentOpened'; document: DocumentSnapshot; workspaceId: string }
  | { type: 'documentEdited'; id: string; text: string }
  | { type: 'documentAcknowledged'; document: DocumentSnapshot; revision: number }
  | { type: 'documentSaved'; document: DocumentSnapshot }
  | { type: 'documentReloaded'; document: DocumentSnapshot }
  | { type: 'documentRecovered'; document: DocumentSnapshot; revision: number }
  | { type: 'documentSelected' | 'documentClosed'; id: string }
  | { type: 'operationStarted'; id: string; background?: boolean }
  | { type: 'operationFinished'; id: string }
  | { type: 'errorReported'; message: string | null }
  | { type: 'statusChanged'; message: string }
  | { type: 'languageRequested' | 'languageStopped' }
  | { type: 'languageConnected'; generation: number; info: LanguageInfo }
  | { type: 'languageFailed'; generation: number }
  | { type: 'languageExited'; sessionId: string; message: string }
  | { type: 'diagnosticsReceived'; event: Extract<StudioEvent, { kind: 'diagnostics' }> }
  | { type: 'referencesLoaded'; references: ReferencesState | null }
  | { type: 'jobRequested' | 'jobFailed' | 'outputCleared' }
  | { type: 'jobStarted'; id: string; mode?: RunMode }
  | { type: 'runModeChanged'; mode: RunMode }
  | { type: 'gitLoaded'; workspaceId: string; status: GitStatus }
  | { type: 'gitLogLoaded'; workspaceId: string; commits: GitCommit[] }
  | { type: 'gitDiffOpened'; workspaceId: string; diff: DiffState }
  | { type: 'gitDiffClosed' }
  | { type: 'githubLoaded'; workspaceId: string; info: GitHubInfo }
  | { type: 'adlLoaded'; workspaceId: string; status: AdlStatus }
  | { type: 'adlOutputChanged'; output: string }
  | { type: 'adlGraphToggled'; open: boolean }
  | { type: 'codeGraphLoaded'; workspaceId: string; report: import('../ipc/generated/FolderAnalysis').FolderAnalysis }
  | { type: 'codeGraphClosed' }
  | { type: 'adobOpened'; workspaceId: string; adob: AdobState }
  | { type: 'adobClosed' }
  | { type: 'closeStarted' | 'closeFinished' }
  | { type: 'terminalOpened'; id: string; shell: string; workspaceId: string }
  | { type: 'terminalExited' | 'terminalClosed' | 'terminalSelected'; id: string }
  | { type: 'jobEvent'; event: Extract<StudioEvent, { kind: 'output' | 'job_finished' }> };

const modeLabels: Record<RunMode, string> = {
  interpreter: '--interpreter',
  native_jit: '--njit',
  adesh_jit: '--adesh-njit',
  build_dev: 'build -O0',
  check: 'check',
  test: 'test',
  test_report: 'test',
};

export function initialState(): StudioState {
  return {
    workspace: null, documents: { byId: {}, order: [], activeId: null }, explorer: { pages: {}, expanded: [] },
    language: { phase: 'stopped', generation: 0 }, diagnostics: {}, references: null,
    jobs: { byId: {}, activeId: null, starting: false },
    runMode: 'interpreter', buildHistory: [], boards: [], testReport: null, engines: null, git: null, gitLog: [], gitDiff: null, github: null,
    adl: null, adlOutput: '', adlGraphOpen: false, codeGraph: null, adob: null, doctor: null,
    recents: [], tools: [], settings: { ...DEFAULT_SETTINGS },
    operations: {}, error: null, status: 'Ready', readyMs: null, closing: false,
    terminals: { byId: {}, order: [], activeId: null, created: 0 },
  };
}

function setDocument(state: StudioState, id: string, document: DocumentState): StudioState {
  return { ...state, documents: { ...state.documents, byId: { ...state.documents.byId, [id]: document } } };
}

export function reduceStudio(state: StudioState, action: StudioAction): StudioState {
  switch (action.type) {
    case 'closeStarted': return { ...state, closing: true };
    case 'closeFinished': return { ...state, closing: false };
    case 'runModeChanged': return { ...state, runMode: action.mode };
    case 'doctorLoaded': return { ...state, doctor: action.report };
    case 'buildHistoryLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, buildHistory: action.runs } : state;
    case 'boardsLoaded': return { ...state, boards: action.boards };
    case 'testReportLoaded': return { ...state, testReport: action.report };
    case 'enginesChanged': return { ...state, engines: action.comparison };
    case 'referencesLoaded': return { ...state, references: action.references };
    case 'gitLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, git: action.status } : state;
    case 'gitLogLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, gitLog: action.commits } : state;
    case 'gitDiffOpened': return state.workspace?.workspace_id === action.workspaceId ? { ...state, gitDiff: action.diff, adob: null, adlGraphOpen: false } : state;
    case 'gitDiffClosed': return { ...state, gitDiff: null };
    case 'githubLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, github: action.info } : state;
    case 'adlLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, adl: action.status } : state;
    case 'adlOutputChanged': return { ...state, adlOutput: action.output };
    case 'adlGraphToggled': return { ...state, adlGraphOpen: action.open, ...(action.open ? { gitDiff: null, adob: null, codeGraph: null } : {}) };
    case 'codeGraphLoaded': return state.workspace?.workspace_id === action.workspaceId ? { ...state, codeGraph: action.report, gitDiff: null, adob: null, adlGraphOpen: false } : state;
    case 'codeGraphClosed': return { ...state, codeGraph: null };
    case 'adobOpened': return state.workspace?.workspace_id === action.workspaceId ? { ...state, adob: action.adob, gitDiff: null, adlGraphOpen: false, codeGraph: null } : state;
    case 'adobClosed': return { ...state, adob: null };
    case 'terminalOpened': {
      if (state.workspace?.workspace_id !== action.workspaceId || state.terminals.byId[action.id]) return state;
      const created = state.terminals.created + 1;
      const session = { id: action.id, shell: action.shell, title: `${action.shell} ${created}`, exited: false };
      return { ...state, terminals: { byId: { ...state.terminals.byId, [action.id]: session }, order: [...state.terminals.order, action.id], activeId: action.id, created } };
    }
    case 'terminalExited': {
      const session = state.terminals.byId[action.id];
      return session && !session.exited ? { ...state, terminals: { ...state.terminals, byId: { ...state.terminals.byId, [action.id]: { ...session, exited: true } } } } : state;
    }
    case 'terminalSelected': return state.terminals.byId[action.id] ? { ...state, terminals: { ...state.terminals, activeId: action.id } } : state;
    case 'terminalClosed': {
      if (!state.terminals.byId[action.id]) return state;
      const byId = { ...state.terminals.byId }; delete byId[action.id];
      const index = state.terminals.order.indexOf(action.id);
      const order = state.terminals.order.filter(id => id !== action.id);
      const activeId = state.terminals.activeId === action.id ? order[Math.min(index, order.length - 1)] ?? null : state.terminals.activeId;
      return { ...state, terminals: { ...state.terminals, byId, order, activeId } };
    }
    case 'bootstrapped': return { ...state, workspace: action.workspace, settings: action.settings, recents: action.recents, readyMs: action.elapsedMs };
    case 'workspaceOpened': {
      const clean = initialState();
      return { ...state, workspace: action.workspace, documents: clean.documents, explorer: clean.explorer,
        diagnostics: {}, references: null, jobs: clean.jobs, git: null, gitLog: [], gitDiff: null, github: null,
        adl: null, adlOutput: '', adlGraphOpen: false, adob: null, codeGraph: null, testReport: null, engines: null,
        terminals: { ...clean.terminals, created: state.terminals.created }, language: { phase: 'stopped', generation: state.language.generation + 1 },
        status: action.workspace.trusted ? 'Trusted workspace opened' : 'Workspace opened in restricted mode' };
    }
    case 'workspaceClosed': {
      const clean = initialState();
      return { ...state, workspace: null, documents: clean.documents, explorer: clean.explorer, diagnostics: {}, references: null, jobs: clean.jobs,
        buildHistory: [], git: null, gitLog: [], gitDiff: null, github: null, adl: null, adlOutput: '', adlGraphOpen: false, adob: null, codeGraph: null, testReport: null, engines: null,
        terminals: clean.terminals, language: { phase: 'stopped', generation: state.language.generation + 1 }, status: 'Folder closed' };
    }
    case 'entriesChanged': {
      if (state.workspace?.workspace_id !== action.workspaceId) return state;
      const snapshots = new Map(action.documents.map(d => [d.document_id, d]));
      const order = state.documents.order.filter(id => snapshots.has(id));
      const byId = Object.fromEntries(order.map(id => [id, { ...state.documents.byId[id], server: snapshots.get(id)! }]));
      return { ...state, explorer: { pages: {}, expanded: [] }, documents: { byId, order,
        activeId: state.documents.activeId && byId[state.documents.activeId] ? state.documents.activeId : order.at(-1) ?? null },
        ...(action.languageStopped ? { language: { phase: 'stopped' as const, generation: state.language.generation + 1 }, diagnostics: {}, references: null } : {}),
        status: action.languageStopped ? 'Files updated. Restart ALS when needed.' : 'Entry created' };
    }
    case 'workspaceTrusted': return state.workspace?.workspace_id === action.workspace.workspace_id
      ? { ...state, workspace: action.workspace,
          ...(action.workspace.trusted ? {} : { git: null, gitLog: [], gitDiff: null, github: null, adl: null, adlOutput: '', adlGraphOpen: false, adob: null, references: null }),
          status: action.workspace.trusted ? 'Trust choice remembered' : 'Restricted mode enabled' } : state;
    case 'recentsLoaded': return { ...state, recents: action.recents };
    case 'toolsLoaded': return { ...state, tools: action.tools };
    case 'settingsSaved': return { ...state, settings: action.settings };
    case 'directoryLoaded': {
      if (state.workspace?.workspace_id !== action.workspaceId) return state;
      const previous = action.offset ? state.explorer.pages[action.directory]?.entries ?? [] : [];
      const page = { ...action.page, entries: [...previous, ...action.page.entries] };
      return { ...state, explorer: { ...state.explorer, pages: { ...state.explorer.pages, [action.directory]: page } } };
    }
    case 'directoryToggled': return { ...state, explorer: { ...state.explorer, expanded: state.explorer.expanded.includes(action.directory)
      ? state.explorer.expanded.filter(p => p !== action.directory) : [...state.explorer.expanded, action.directory] } };
    case 'documentOpened': {
      const id = action.document.document_id;
      if (state.workspace?.workspace_id !== action.workspaceId) return state;
      if (state.documents.byId[id]) {
        return { ...state, gitDiff: null, adob: null, adlGraphOpen: false, documents: { ...state.documents, activeId: id } };
      }
      const next = setDocument(state, id, { server: action.document, text: action.document.text, revision: 0, acknowledgedRevision: 0 });
      return { ...next, gitDiff: null, adob: null, adlGraphOpen: false, documents: { ...next.documents, order: [...next.documents.order, id], activeId: id } };
    }
    case 'documentEdited': {
      const document = state.documents.byId[action.id];
      if (!document || document.text === action.text) return state;
      const diagnostics = { ...state.diagnostics };
      delete diagnostics[action.id];
      return { ...setDocument(state, action.id, { ...document, text: action.text, revision: document.revision + 1 }),
        diagnostics, status: 'Recovery pending' };
    }
    case 'documentAcknowledged': {
      const document = state.documents.byId[action.document.document_id];
      if (!document || action.document.version < document.server.version ||
        action.revision < document.acknowledgedRevision || action.revision > document.revision) return state;
      const next = setDocument(state, action.document.document_id, { ...document, server: action.document, acknowledgedRevision: action.revision });
      const pending = Object.values(next.documents.byId).some(d => d.revision !== d.acknowledgedRevision);
      return { ...next, status: pending ? 'Recovery pending' : 'Edits protected in recovery' };
    }
    case 'documentSaved': {
      const document = state.documents.byId[action.document.document_id];
      if (!document || action.document.version < document.server.version) return state;
      return { ...setDocument(state, action.document.document_id, { ...document, server: action.document }), status: 'Saved to disk' };
    }
    case 'documentReloaded': {
      const document = state.documents.byId[action.document.document_id];
      if (!document) return state;
      const diagnostics = { ...state.diagnostics };
      delete diagnostics[action.document.document_id];
      return {
        ...setDocument(state, action.document.document_id, {
          server: action.document,
          text: action.document.text,
          revision: document.revision + 1,
          acknowledgedRevision: document.revision + 1,
        }),
        diagnostics,
        status: 'Reloaded from disk',
      };
    }
    case 'documentRecovered': {
      const document = state.documents.byId[action.document.document_id];
      if (!document || action.document.version < document.server.version || action.revision > document.revision || action.revision < document.acknowledgedRevision) return state;
      return setDocument(state, action.document.document_id, { ...document, server: action.document,
        text: document.revision === action.revision ? action.document.text : document.text,
        acknowledgedRevision: action.revision });
    }
    case 'documentSelected': return state.documents.byId[action.id] ? { ...state, gitDiff: null, adob: null, adlGraphOpen: false, documents: { ...state.documents, activeId: action.id } } : state;
    case 'documentClosed': {
      const byId = { ...state.documents.byId }, diagnostics = { ...state.diagnostics };
      delete byId[action.id]; delete diagnostics[action.id];
      const order = state.documents.order.filter(id => id !== action.id);
      return { ...state, diagnostics, documents: { byId, order, activeId: state.documents.activeId === action.id ? order.at(-1) ?? null : state.documents.activeId } };
    }
    case 'operationStarted': return { ...state, operations: { ...state.operations, [action.id]: action.background ?? false }, error: null };
    case 'operationFinished': {
      const operations = { ...state.operations }; delete operations[action.id];
      return { ...state, operations };
    }
    case 'errorReported': return { ...state, error: action.message };
    case 'statusChanged': return { ...state, status: action.message };
    case 'languageRequested': return { ...state, language: { phase: 'connecting', generation: state.language.generation + 1 }, diagnostics: {} };
    case 'languageConnected': return state.language.phase === 'connecting' && state.language.generation === action.generation
      ? { ...state, language: { phase: 'connected', generation: action.generation, info: action.info }, status: `${action.info.name} connected, full document sync` } : state;
    case 'languageFailed': return state.language.generation === action.generation ? { ...state, language: { phase: 'stopped', generation: action.generation }, diagnostics: {} } : state;
    case 'languageStopped': return { ...state, language: { phase: 'stopped', generation: state.language.generation + 1 }, diagnostics: {}, references: null };
    case 'languageExited': return state.language.phase === 'connected' && state.language.info.session_id === action.sessionId
      ? { ...state, language: { phase: 'stopped', generation: state.language.generation }, diagnostics: {}, references: null, status: action.message } : state;
    case 'diagnosticsReceived': {
      if (state.language.phase !== 'connected' || state.language.info.session_id !== action.event.session_id || !state.workspace) return state;
      const uri = canonicalUri(action.event.uri);
      if (!uri) return state;
      const id = state.documents.order.find(id => canonicalUri(workspaceFileUri(state.workspace!.root, state.documents.byId[id].server.relative_path)) === uri);
      const doc = id ? state.documents.byId[id] : undefined;
      if (!id || !doc || doc.revision !== doc.acknowledgedRevision || action.event.version !== doc.server.version) return state;
      return { ...state, diagnostics: { ...state.diagnostics, [id]: { version: doc.server.version, items: action.event.diagnostics } } };
    }
    case 'jobRequested': return { ...state, jobs: { byId: {}, activeId: null, starting: true }, status: 'Starting run' };
    case 'jobFailed': return { ...state, jobs: { ...state.jobs, starting: false }, status: 'Not started' };
    case 'jobStarted': {
      const job = state.jobs.byId[action.id] ?? { phase: 'running', output: '', result: null };
      const label = modeLabels[action.mode ?? state.runMode];
      return { ...state, jobs: { activeId: action.id, byId: { [action.id]: job }, starting: false },
        status: job.result ?? `Running (${label})` };
    }
    case 'outputCleared': {
      const id = state.jobs.activeId;
      const job = id ? state.jobs.byId[id] : undefined;
      return id && job?.phase === 'finished' ? { ...state, jobs: { ...state.jobs, byId: { [id]: { ...job, output: '' } } } } : state;
    }
    case 'jobEvent': {
      const event = action.event, id = event.job_id;
      if ((!state.jobs.starting && state.jobs.activeId !== id) || (!state.jobs.byId[id] && Object.keys(state.jobs.byId).length >= 8)) return state;
      const previous: JobState = state.jobs.byId[id] ?? { phase: 'running', output: '', result: null };
      if (previous.phase === 'finished') return state;
      let job: JobState;
      if (event.kind === 'output') job = { ...previous, output: (previous.output + event.text).slice(-2 * 1024 * 1024 - 512) };
      else {
        const result = event.cancelled ? 'Stopped' : event.timed_out ? 'Timed out' : `Exited ${event.exit_code ?? 'unknown'}`;
        job = { phase: 'finished', result: `${result} · ${Math.round(event.wall_duration_ms)} ms`,
          output: `${previous.output}\n[${result}, ${Math.round(event.wall_duration_ms)} ms wall time]\n` };
      }
      return { ...state, jobs: { ...state.jobs, byId: { ...state.jobs.byId, [id]: job } },
        status: state.jobs.activeId === id && job.result ? job.result : state.status };
    }
  }
}
