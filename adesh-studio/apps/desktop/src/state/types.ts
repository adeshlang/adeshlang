import type { DocumentSnapshot } from '../ipc/generated/DocumentSnapshot';
import type { WorkspaceInfo } from '../ipc/generated/WorkspaceInfo';
import type { Settings } from '../ipc/generated/Settings';
import type { EntryPage } from '../ipc/generated/EntryPage';
import type { RecentWorkspace } from '../ipc/generated/RecentWorkspace';
import type { ToolInfo } from '../ipc/generated/ToolInfo';
import type { LanguageInfo } from '../ipc/generated/LanguageInfo';
import type { Diagnostic } from '../ipc/generated/Diagnostic';
import type { RunMode } from '../ipc/generated/RunMode';
import type { GitStatus } from '../ipc/generated/GitStatus';
import type { GitCommit } from '../ipc/generated/GitCommit';
import type { GitHubInfo } from '../ipc/generated/GitHubInfo';
import type { AdlStatus } from '../ipc/generated/AdlStatus';
import type { AdobMode } from '../ipc/generated/AdobMode';
import type { AdobHexPage } from '../ipc/generated/AdobHexPage';
import type { SymbolLocation } from '../ipc/generated/SymbolLocation';
import type { FolderAnalysis } from '../ipc/generated/FolderAnalysis';
import type { BuildRunRecord } from '../ipc/generated/BuildRunRecord';
import type { BoardProfile } from '../ipc/generated/BoardProfile';
import type { TestRunReport } from '../ipc/generated/TestRunReport';
import type { EngineComparison } from '../engines';

export interface DiffState {
  readonly path: string;
  readonly staged: boolean;
  readonly patch: string;
}

export interface AdobState {
  readonly entryId: string;
  readonly path: string;
  readonly mode: AdobMode;
  readonly output: string;
  readonly hexPage?: AdobHexPage | null;
  readonly hexActive?: boolean;
}

export interface DoctorState {
  readonly text: string;
  readonly envJson: string;
}

export interface ReferencesState {
  readonly label: string;
  readonly items: SymbolLocation[];
}

export interface DocumentState {
  readonly server: Readonly<DocumentSnapshot>;
  readonly text: string;
  readonly revision: number;
  readonly acknowledgedRevision: number;
}
export type LanguageState =
  | { readonly phase: 'stopped' | 'connecting'; readonly generation: number }
  | { readonly phase: 'connected'; readonly generation: number; readonly info: LanguageInfo };
export interface JobState {
  readonly phase: 'running' | 'finished';
  readonly output: string;
  readonly result: string | null;
}
export interface StudioState {
  readonly workspace: WorkspaceInfo | null;
  readonly documents: {
    readonly byId: Readonly<Record<string, DocumentState>>;
    readonly order: readonly string[];
    readonly activeId: string | null;
  };
  readonly explorer: { readonly pages: Readonly<Record<string, EntryPage>>; readonly expanded: readonly string[] };
  readonly language: LanguageState;
  readonly diagnostics: Readonly<Record<string, { readonly version: number; readonly items: Diagnostic[] }>>;
  readonly references: ReferencesState | null;
  readonly jobs: { readonly byId: Readonly<Record<string, JobState>>; readonly activeId: string | null; readonly starting: boolean };
  readonly runMode: RunMode;
  readonly buildHistory: BuildRunRecord[];
  readonly boards: BoardProfile[];
  readonly testReport: TestRunReport | null;
  readonly engines: EngineComparison | null;
  readonly git: GitStatus | null;
  readonly gitLog: GitCommit[];
  readonly gitDiff: DiffState | null;
  readonly github: GitHubInfo | null;
  readonly adl: AdlStatus | null;
  readonly adlOutput: string;
  readonly adlGraphOpen: boolean;
  readonly codeGraph: FolderAnalysis | null;
  readonly adob: AdobState | null;
  readonly doctor: DoctorState | null;
  readonly recents: RecentWorkspace[];
  readonly tools: ToolInfo[];
  readonly settings: Settings;
  /** True for a command that leaves the editor usable, such as a push. */
  readonly operations: Readonly<Record<string, boolean>>;
  readonly error: string | null;
  readonly status: string;
  readonly readyMs: number | null;
  readonly closing: boolean;
  readonly terminals: TerminalsState;
}

export interface TerminalSession { readonly id: string; readonly shell: string; readonly title: string; readonly exited: boolean }
export interface TerminalsState { readonly byId: Readonly<Record<string, TerminalSession>>; readonly order: readonly string[]; readonly activeId: string | null; readonly created: number }

export type LocalDocument = DocumentSnapshot & { pending: boolean };
export interface UiState {
  workspace: WorkspaceInfo | null;
  documents: LocalDocument[];
  activeId: string | null;
  recents: RecentWorkspace[];
  settings: Settings;
  entries: Readonly<Record<string, EntryPage>>;
  expanded: readonly string[];
  tools: ToolInfo[];
  language: LanguageInfo | null;
  diagnostics: Record<string, Diagnostic[]>;
  references: ReferencesState | null;
  output: string;
  running: boolean;
  jobId: string | null;
  runMode: RunMode;
  buildHistory: BuildRunRecord[];
  boards: BoardProfile[];
  testReport: TestRunReport | null;
  engines: EngineComparison | null;
  git: GitStatus | null;
  gitLog: GitCommit[];
  gitDiff: DiffState | null;
  github: GitHubInfo | null;
  adl: AdlStatus | null;
  adlOutput: string;
  adlGraphOpen: boolean;
  codeGraph: FolderAnalysis | null;
  adob: AdobState | null;
  doctor: DoctorState | null;
  busy: boolean;
  /** A background command is running; `busy` may be false. */
  toolBusy: boolean;
  error: string | null;
  status: string;
  readyMs: number | null;
  closing: boolean;
  terminals: TerminalSession[];
  activeTerminalId: string | null;
}
