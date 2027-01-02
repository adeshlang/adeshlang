<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import logo from '../../../assets/logo/Logo.svg?url';
  import Editor, { type EditorCommandName } from './editor/Editor.svelte';
  import PreviewPane, { type PreviewMode } from './editor/PreviewPane.svelte';
  import DiffView from './editor/DiffView.svelte';
  import DepGraphView from './editor/DepGraphView.svelte';
  import CodeGraphView from './editor/CodeGraphView.svelte';
  import AdobView from './editor/AdobView.svelte';
  import GitPanel from './panels/GitPanel.svelte';
  import GitHubPanel from './panels/GitHubPanel.svelte';
  import AdlPanel from './panels/AdlPanel.svelte';
  import BuildHistoryPanel from './panels/BuildHistoryPanel.svelte';
  import BoardsPanel from './panels/BoardsPanel.svelte';
  import TestExplorerPanel from './panels/TestExplorerPanel.svelte';
  import RenamePreviewPanel from './panels/RenamePreviewPanel.svelte';
  import EmbeddedWorkbench from './panels/EmbeddedWorkbench.svelte';
  import AdiPanel from './adi/AdiPanel.svelte';
  import AdiReview from './adi/AdiReview.svelte';
  import AdiSetup from './adi/AdiSetup.svelte';
  import DebugPanel from './panels/DebugPanel.svelte';
  import EnginesPanel from './panels/EnginesPanel.svelte';
  import CompilerLab from './lab/CompilerLab.svelte';
  import CodeTraceView from './trace/CodeTraceView.svelte';
  import MemoryIntelView from './trace/MemoryIntelView.svelte';
  import { workspaceEdits, range, type CodeAction, type FileEdits } from './editor/lsp';
  import { NavigationHistory, type Place } from './navigation';
  import { loadSession, saveSession } from './session';
  import TerminalView from './terminal/TerminalView.svelte';
  import AnsiOutput from './terminal/AnsiOutput.svelte';
  import { StudioController, type LocalDocument } from './controller';
  import { desktopAvailable, nativeTransport } from './ipc/client';
  import { hasLanguageServer, languageLabel } from './editor/languages';
  import { displayPath, fileBadge, outline, parseProgramArgs } from './workbench';
  import { DEFAULT_SETTINGS, THEMES, FONTS, fontStack, nextTheme, themeLabel } from './appearance';
  import type { Entry } from './ipc/generated/Entry';
  import type { Settings } from './ipc/generated/Settings';
  import type { SearchMatch } from './ipc/generated/SearchMatch';
  import type { EditorDebugging } from './editor/debugging';
  import type { DebugCommand } from './ipc/generated/DebugCommand';
  import type { RunMode } from './ipc/generated/RunMode';
  import type { WorkspaceSymbolItem } from './ipc/generated/WorkspaceSymbolItem';
  import type { SymbolLocation } from './ipc/generated/SymbolLocation';

  type EditorCommand = EditorCommandName;
  type View = 'files' | 'search' | 'git' | 'github' | 'packages' | 'outline' | 'tools';
  type PanelTab = 'terminal' | 'output' | 'problems' | 'references' | 'history' | 'tests' | 'engines' | 'boards' | 'debug';
  interface Command { id: string; label: string; group: string; key?: string; enabled?: boolean; run: () => void }

  const controller = new StudioController(nativeTransport);
  const model = controller.state;
  const adi = controller.adi.state;
  const debug = controller.debugger.state;

  let view = $state<View>('files');
  let renameDialog = $state<HTMLDialogElement>(null!);
  let renameInput = $state<HTMLInputElement>(null!);
  let rename = $state<{ documentId: string; line: number; character: number; from: string; to: string } | null>(null);
  let renameError = $state<string | null>(null);
  let renamePreview = $state.raw<{ name: string; files: FileEdits[] } | null>(null);
  let gitStatusByPath = $derived.by(() => {
    const map = new Map<string, string>();
    for (const c of $model.git?.changes ?? []) {
      const norm = c.path.replaceAll('\\', '/');
      const letter = c.conflicted ? '!' : c.untracked ? 'U' : (c.staged ? c.index_status : c.worktree_status);
      map.set(norm, letter);
    }
    return map;
  });
  let diagByPath = $derived.by(() => {
    const map = new Map<string, { errors: number; warnings: number }>();
    for (const d of $model.documents) {
      const items = $model.diagnostics[d.document_id] ?? [];
      if (!items.length) continue;
      let errors = 0, warnings = 0;
      for (const item of items) {
        if (item.severity === 1) errors += 1;
        else if (item.severity === 2) warnings += 1;
      }
      if (errors || warnings) map.set(d.relative_path.replaceAll('\\', '/'), { errors, warnings });
    }
    return map;
  });
  function rowGitLetter(path: string): string { return gitStatusByPath.get(path.replaceAll('\\', '/')) ?? ''; }
  function rowDiag(path: string) { return diagByPath.get(path.replaceAll('\\', '/')); }
  function rowClass(path: string): string {
    const d = rowDiag(path);
    if (d?.errors) return 'diag-err';
    if (d?.warnings) return 'diag-warn';
    const g = rowGitLetter(path);
    if (g === 'A' || g === 'U') return 'git-add';
    if (g === 'D') return 'git-del';
    if (g === 'M' || g === '!') return 'git-mod';
    return '';
  }

  let sidebarVisible = $state(true);
  let showMinimap = $state(true);
  let splitMode = $state<'none' | 'code' | 'preview' | 'lab' | 'trace' | 'memory'>('none');
  let traceReport = $state.raw<import('./ipc/generated/TraceReport').TraceReport | null>(null);
  let traceDocId = $state<string | null>(null);
  let traceStepIndex = $state(0);
  let traceMaxSteps = $state(2000);
  let traceLoading = $state(false);
  let traceError = $state<string | null>(null);
  async function runTrace() {
    if (!active || !trusted || !active.relative_path.endsWith('.adesh')) return;
    traceLoading = true;
    traceError = null;
    const id = active.document_id;
    try {
      const next = await controller.traceCode(id, traceMaxSteps);
      traceReport = next;
      traceDocId = id;
      traceStepIndex = 0;
      if (next.steps[0]?.line) {
        target = { documentId: id, line: Math.max(0, next.steps[0].line - 1), character: Math.max(0, next.steps[0].col - 1), token: Date.now() + Math.random() };
      }
      controller.setStatus(`Traced ${next.total_steps_recorded} steps · peak ${next.memory.summary.peak_variable_bytes} B`);
    } catch (error) {
      traceError = error instanceof Error ? error.message : 'Trace failed.';
    } finally {
      traceLoading = false;
    }
  }
  function selectTraceStep(index: number) {
    traceStepIndex = index;
    const step = traceReport?.steps[index];
    if (step && active && traceDocId === active.document_id && step.line > 0) {
      target = { documentId: active.document_id, line: Math.max(0, step.line - 1), character: Math.max(0, step.col - 1), token: Date.now() + Math.random() };
    }
  }
  let splitDocId = $state<string | null>(null);
  let previewMode = $state<PreviewMode>('markdown');
  let splitDoc = $derived($model.documents.find(d => d.document_id === splitDocId) ?? $model.documents.find(d => d.document_id === $model.activeId) ?? null);
  function openPreview(forced?: PreviewMode) {
    if (forced) {
      previewMode = forced;
    } else if (active) {
      const lower = active.relative_path.toLowerCase();
      previewMode = lower.endsWith('.md') || lower.endsWith('.markdown') ? 'markdown'
        : lower.endsWith('.html') || lower.endsWith('.htm') ? 'html'
        : lower.endsWith('.svg') ? 'svg'
        : 'localhost';
    } else {
      previewMode = 'localhost';
    }
    splitMode = splitMode === 'preview' && !forced ? 'none' : 'preview';
  }
  function toggleSplitCode() {
    if (splitMode === 'code') { splitMode = 'none'; return; }
    splitDocId = active?.document_id ?? $model.documents[0]?.document_id ?? null;
    splitMode = 'code';
  }
  let sidebarWidth = $state(268);
  let panelVisible = $state(false);
  let panelHeight = $state(230);
  let panelTab = $state<PanelTab>('output');
  let openMenu = $state<string | null>(null);
  let cursor = $state({ line: 1, column: 1, count: 1 });
  let embeddedMode = $state(false);
  let adiVisible = $state(false);
  let adiWidth = $state(360);
  let adiFocusToken = $state(0);
  let adiQuickRequest = $state<{ kind: string; token: number } | null>(null);
  function triggerAdi(kind: string) {
    adiVisible = true;
    adiQuickRequest = { kind, token: Date.now() + Math.random() };
  }
  let adiReview = $state<{ id: string; path: string; asked: string; code: string } | null>(null);
  let adiReviewDoc = $derived(adiReview ? $model.documents.find(d => d.document_id === adiReview!.id) ?? null : null);
  let selection = $state<{ text: string; from: number; to: number } | null>(null);
  function insertAdiCode(text: string) { editorCommand = { name: 'insertText', text, token: Date.now() + Math.random() }; }
  function reviewAdiCode({ path, text: asked }: { path: string; text: string }, code: string) {
    work(async () => {
      const document = await controller.openPath(path);
      const open = $model.documents.find(d => d.document_id === document.document_id);
      if (!open) return;
      // Models leave out the last line break, which is not a change worth showing.
      const text = open.text.endsWith('\n') && !code.endsWith('\n') ? `${code}\n` : code;
      adiReview = { id: open.document_id, path, asked, code: text };
    });
  }
  function applyAdiReview() {
    if (!adiReview || !adiReviewDoc) return;
    controller.edit(adiReview.id, adiReview.code);
    controller.setStatus(`Applied ADI's changes to ${adiReview.path}. Undo brings the old text back.`);
    adiReview = null;
  }
  // ADI's chats and project settings belong to the open folder.
  let adiFolder: string | null = null;
  $effect(() => {
    const folder = $model.workspace ? `${$model.workspace.workspace_id}:${$model.workspace.trusted}` : '';
    if (folder === adiFolder) return;
    adiFolder = folder;
    controller.adi.reset($model.settings.ai_default_agent || null);
    if (adiVisible) { void controller.adi.loadSetup(); if (trusted) void controller.adi.loadChats(); }
  });
  let target = $state<{ documentId: string; line: number; character: number; token: number } | null>(null);
  let editorCommand = $state<{ name: EditorCommand; token: number; text?: string } | null>(null);
  let chord = $state(false);

  type SettingsTab = 'appearance' | 'editor' | 'files' | 'terminal' | 'ai';
  let settingsDialog = $state<HTMLDialogElement>(null!);
  let settingsTab = $state<SettingsTab>('appearance');
  let draft = $state<Settings>({ ...DEFAULT_SETTINGS });
  let isMaximized = $state(false);
  let splashVisible = $state(true);
  let splashFading = $state(false);
  let splashStartedAt = Date.now();
  function dismissSplash() {
    if (!splashVisible || splashFading) return;
    splashFading = true;
    setTimeout(() => { splashVisible = false; }, 280);
  }
  const appWindow = desktopAvailable ? getCurrentWindow() : null;
  function winMinimize() { void appWindow?.minimize(); }
  function winToggleMaximize() { void appWindow?.toggleMaximize(); }
  function winClose() { void appWindow?.close(); }
  let quickSymbols = $state<WorkspaceSymbolItem[]>([]);
  let closeTarget = $state<LocalDocument | null>(null);
  let closeDialog = $state<HTMLDialogElement>(null!);
  let shortcutsDialog = $state<HTMLDialogElement>(null!);
  let selectedEntry = $state<Entry | null>(null);
  let entryEdit = $state<{ kind: 'file' | 'folder' | 'rename'; directory: string; entry?: Entry } | null>(null);
  let entryName = $state('');
  let entryInput = $state<HTMLInputElement>(null!);
  let entryError = $state<string | null>(null);
  let contextMenu = $state<{ entry: Entry; x: number; y: number } | null>(null);
  let deleteTarget = $state<Entry | null>(null);
  let deleteDialog = $state<HTMLDialogElement>(null!);
  let projectDialog = $state<HTMLDialogElement>(null!);
  let projectName = $state('');
  let transitionDialog = $state<HTMLDialogElement>(null!);
  let transition = $state<(() => Promise<void>) | null>(null);
  let runArgsDialog = $state<HTMLDialogElement>(null!);
  let runArgsInput = $state('');

  let quickOpen = $state(false);
  let quickDialog = $state<HTMLDialogElement>(null!);
  let quickInput = $state<HTMLInputElement>(null!);
  let quickQuery = $state('');
  let quickFiles = $state<Entry[]>([]);
  let quickIndex = $state(0);
  let quickSeq = 0;

  let searchQuery = $state('');
  let searchCase = $state(false);
  let searchInput = $state<HTMLInputElement>(null!);
  let searchResults = $state<{ matches: SearchMatch[]; truncated: boolean; query: string } | null>(null);
  let searching = $state(false);
  let searchError = $state<string | null>(null);

  let active = $derived($model.documents.find(d => d.document_id === $model.activeId));
  let isDirty = (d: LocalDocument) => d.pending || d.version !== d.saved_version;
  let problemCount = $derived(Object.values($model.diagnostics).reduce((sum, items) => sum + items.length, 0));
  let errorCount = $derived(Object.values($model.diagnostics).reduce((sum, items) => sum + items.filter(d => d.severity === 1).length, 0));
  let dirtyCount = $derived($model.documents.filter(isDirty).length);
  let trusted = $derived(!!$model.workspace?.trusted);
  let workspaceId = $derived($model.workspace?.workspace_id);
  let symbols = $derived(active ? outline(active.text, active.relative_path) : []);
  let grouped = $derived.by(() => {
    const groups = new Map<string, SearchMatch[]>();
    for (const match of searchResults?.matches ?? []) groups.set(match.relative_path, [...(groups.get(match.relative_path) ?? []), match]);
    return [...groups.entries()];
  });
  let flat = $derived.by(() => {
    const rows: { entry: Entry | null; path: string; depth: number; offset?: number }[] = [];
    function walk(path: string, depth: number) {
      if (depth > 64) return;
      const page = $model.entries[path];
      if (!page) return;
      for (const entry of page.entries) {
        rows.push({ entry, path, depth });
        if (entry.is_directory && $model.expanded.includes(entry.relative_path)) walk(entry.relative_path, depth + 1);
      }
      if (page.next_offset !== null) rows.push({ entry: null, path, depth, offset: page.next_offset });
    }
    walk('', 0);
    return rows;
  });

  const work = (action: () => Promise<void>) => { void controller.perform(action); };
  /** For commands that do not change open files, such as a push: editing goes on while they run. */
  const tool = (action: () => Promise<void>) => { void controller.perform(action, { background: true }); };
  let alsSession = $derived($model.language?.session_id ?? null);
  let client = $derived.by(() => { void alsSession; return controller.languageClient(); });
  let alsReady = $derived(!!active && trusted && !!$model.language && hasLanguageServer(active.relative_path));

  const navigation = new NavigationHistory();
  const here = (): Place | null => active ? { documentId: active.document_id, line: cursor.line - 1, character: cursor.column - 1 } : null;
  /** Call before a jump, so that Back returns here. */
  const leave = () => { const from = here(); if (from) navigation.leave(from); };
  function showTab(id: string) {
    if (id !== active?.document_id) leave();
    controller.select(id);
  }
  function navigate(step: 'goBack' | 'goForward') {
    const from = here();
    navigation.keep($model.documents.map(d => d.document_id));
    const place = from && navigation[step](from);
    if (!place) { controller.setStatus(step === 'goBack' ? 'No earlier position' : 'No later position'); return; }
    controller.select(place.documentId);
    goTo(place.documentId, place.line, place.character);
  }
  async function saved<T>(action: () => Promise<T>) {
    if (active && isDirty(active)) await controller.save(active.document_id);
    return action();
  }
  const applyAction = (action: CodeAction) => work(() => controller.applyEdits(action.edits));

  function openRename() {
    const document = active, at = here();
    if (!document || !at || !alsReady) return;
    tool(async () => {
      let answer: { range?: unknown; placeholder?: unknown } | null;
      try { answer = await controller.prepareRename(document.document_id, at.line, at.character) as typeof answer; }
      catch (error) { controller.setStatus(error instanceof Error ? error.message : 'The symbol at the cursor cannot be renamed'); return; }
      const span = range(answer?.range ?? answer);
      if (!answer || !span) { controller.setStatus('The symbol at the cursor cannot be renamed'); return; }
      const line = document.text.split('\n')[span.start.line] ?? '';
      const from = typeof answer.placeholder === 'string' ? answer.placeholder : line.slice(span.start.character, span.end.character);
      rename = { documentId: document.document_id, line: at.line, character: at.character, from, to: from };
      renameError = null;
      await tick(); renameDialog.showModal(); renameInput.select();
    });
  }
  async function submitRename(preview: boolean) {
    const request = rename;
    if (!request) return;
    const name = request.to.trim();
    renameError = null;
    try {
      const files = workspaceEdits(await controller.renameSymbol(request.documentId, request.line, request.character, name));
      if (!files.length) throw new Error('The language server found nothing to rename.');
      if (preview) { renamePreview = { name: `${request.from} → ${name}`, files }; panelVisible = true; }
      else await controller.applyEdits(files);
      renameDialog.close();
    } catch (error) { renameError = error instanceof Error ? error.message : 'The symbol could not be renamed.'; }
  }

  let testedPath = '';
  const runTests = () => { showPanel('tests'); testedPath = active?.relative_path ?? ''; tool(() => saved(() => controller.runTests())); };
  const openTest = (name: string) => work(async () => {
    const document = await controller.openPath(testedPath);
    const plain = name.split('::').at(-1)!.replace(/[^\w]/g, '');
    const line = document.text.split('\n').findIndex(text => new RegExp(`\\btest\\s+(?:async\\s+)?fn\\s+${plain}\\b`).test(text));
    if (line >= 0) goTo(document.document_id, line);
  });
  const compareEngines = () => { showPanel('engines'); tool(() => saved(() => controller.compareEngines())); };
  /** Scrolls the tab of `_id`, the open document, into the strip, also when the strip gets narrower. */
  function keepActiveTabVisible(strip: HTMLElement, _id: string) {
    const reveal = () => strip.querySelector('.tab.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    const wheel = (event: WheelEvent) => { if (!event.deltaX) strip.scrollLeft += event.deltaY; };
    const observer = new ResizeObserver(reveal);
    observer.observe(strip);
    strip.addEventListener('wheel', wheel, { passive: true });
    return () => { observer.disconnect(); strip.removeEventListener('wheel', wheel); };
  }

  const toggleLab = () => { splitMode = splitMode === 'lab' ? 'none' : 'lab'; };
  const toggleTrace = () => { splitMode = splitMode === 'trace' ? 'none' : 'trace'; };
  const toggleMemory = () => { splitMode = splitMode === 'memory' ? 'none' : 'memory'; };
  const editorDo = (name: EditorCommand) => { editorCommand = { name, token: Date.now() }; };
  const goTo = (documentId: string, line: number, character = 0) => { target = { documentId, line, character, token: Date.now() }; };
  const showPanel = (tab: PanelTab) => { panelTab = tab; panelVisible = true; };
  const showView = (next: View) => {
    if (sidebarVisible && view === next) { sidebarVisible = false; return; }
    view = next; sidebarVisible = true;
    if (next === 'search') tick().then(() => searchInput?.focus());
    if (next === 'git' && trusted) tool(() => controller.gitStatus());
    if (next === 'github' && trusted) tool(() => controller.githubInfo());
    if (next === 'packages' && trusted) tool(() => controller.adlStatus());
  };
  const copyText = async (text: string, label: string) => {
    try { await navigator.clipboard.writeText(text); controller.setStatus(`Copied ${label}`); }
    catch { /* clipboard unavailable */ }
  };
  const openLocation = (loc: SymbolLocation) => work(async () => {
    leave();
    const doc = await controller.openPath(loc.path);
    goTo(doc.document_id, loc.line, loc.character);
  });
  const goToDefinition = (line = cursor.line - 1, character = cursor.column - 1) => tool(async () => {
    const locs = await controller.definition(Math.max(0, line), Math.max(0, character));
    if (locs.length === 1) {
      leave();
      const doc = await controller.openPath(locs[0].path);
      goTo(doc.document_id, locs[0].line, locs[0].character);
    } else if (locs.length > 1) {
      showPanel('references');
    } else {
      controller.setStatus('No definition found at cursor');
    }
  });
  const findReferences = () => tool(async () => {
    await controller.references(Math.max(0, cursor.line - 1), Math.max(0, cursor.column - 1));
    showPanel('references');
  });
  const openEntrySmart = (entry: Entry) => {
    if (entry.is_directory) { work(() => controller.toggleDirectory(entry.relative_path)); return; }
    if (entry.name.toLowerCase().endsWith('.adob')) { work(() => controller.inspectAdob(entry.entry_id, 'inspect')); return; }
    work(() => controller.open(entry.entry_id));
  };
  const closeOthers = (keepId: string) => work(async () => {
    for (const d of [...$model.documents]) {
      if (d.document_id !== keepId && !isDirty(d)) await controller.close(d.document_id);
    }
  });
  const closeSaved = () => work(async () => {
    for (const d of [...$model.documents]) {
      if (!isDirty(d)) await controller.close(d.document_id);
    }
  });
  const save = () => work(() => controller.save());
  const canRunMode = (mode: RunMode, path?: string) => !!path && (path.endsWith('.adesh') || (mode === 'check' && path.endsWith('.adl')));
  const run = (mode: RunMode = $model.runMode, args: string[] = []) => { if (mode === 'test' && !args.length) { runTests(); return; } showPanel('output'); work(() => saved(() => controller.run(mode, args))); };
  let breakpointEdit = $state.raw<{ path: string; line: number } | null>(null);
  let debugged: { path: string; args: string[] } | null = null;
  let isDebugging = $derived($debug.phase !== 'off');
  let canDebug = $derived(!!active?.relative_path.endsWith('.adesh') && active.recovery_text === null && trusted && !$model.running);
  const startDebug = (args: string[] = [], stopOnEntry = false) => {
    debugged = { path: active!.relative_path, args };
    showPanel('debug');
    work(() => saved(() => controller.debug(args, stopOnEntry)));
  };
  const restartDebug = () => work(async () => {
    const last = debugged!;
    await controller.stopDebugging();
    await controller.openPath(last.path);
    showPanel('debug');
    await saved(() => controller.debug(last.args));
  });
  const control = (command: DebugCommand) => tool(() => controller.debugger.control(command));
  const openLine = (path: string, line: number) => tool(async () => {
    const document = $model.documents.find(d => d.relative_path === path) ?? await controller.openPath(path);
    controller.select(document.document_id);
    goTo(document.document_id, line - 1);
  });
  const toggleBreakpoint = (path: string, line: number) => tool(() => controller.debugger.toggle(path, line));
  const editBreakpoint = (path: string, line: number) => tool(async () => {
    if (!controller.debugger.view.breakpoints[path]?.some(point => point.line === line)) await controller.debugger.toggle(path, line);
    showPanel('debug');
    breakpointEdit = { path, line };
  });
  function debuggingOf(document: LocalDocument): EditorDebugging {
    const path = document.relative_path, frame = $debug.frames.find(frame => frame.id === $debug.frameId);
    return {
      points: $debug.breakpoints[path] ?? [],
      current: frame?.path === path ? { line: frame.line, isTop: frame === $debug.frames[0] } : null,
      evaluate: frame?.path === path ? expression => controller.debugger.evaluate(expression, true) : null,
    };
  }
  // Each stop shows its line once; the output of a program that ended is in the other panel.
  let seenStop = 0, wasDebugging = false;
  $effect(() => {
    const { stop, frames, frameId } = $debug;
    if (stop === seenStop || frameId === null) return;
    seenStop = stop;
    const frame = frames.find(frame => frame.id === frameId);
    if (frame?.path) untrack(() => openLine(frame.path!, frame.line));
  });
  $effect(() => {
    if (isDebugging) { wasDebugging = true; return; }
    if (!wasDebugging || $model.running) return;
    wasDebugging = false;
    if (untrack(() => panelTab === 'debug' && !!$model.output)) panelTab = 'output';
  });
  const formatDoc = () => work(() => controller.format());
  let argsForDebug = $state(false);
  const openRunArgs = (forDebug = false) => { argsForDebug = forDebug; runArgsDialog?.showModal(); };
  const zoom = (delta: number | null) => {
    const font_size = delta === null ? 14 : Math.min(28, Math.max(10, $model.settings.font_size + delta));
    if (font_size !== $model.settings.font_size) work(() => controller.settings({ ...$model.settings, font_size }));
  };
  function openSettings() { draft = { ...$model.settings }; settingsDialog?.showModal(); }
  function closeDocument(document: LocalDocument) {
    if (isDirty(document) || document.recovery_text !== null) { closeTarget = document; tick().then(() => closeDialog?.showModal()); }
    else work(() => controller.close(document.document_id));
  }
  function changeProject(action: () => Promise<void>) {
    contextMenu = null; entryEdit = null;
    if ($model.documents.some(d => isDirty(d) || d.recovery_text !== null) || $model.terminals.length || $model.running) {
      transition = action; transitionDialog.showModal();
    } else work(action);
  }
  function newProject() { projectName = ''; projectDialog.showModal(); }
  function editEntry(kind: 'file' | 'folder' | 'rename', entry = selectedEntry) {
    if (!$model.workspace || $model.busy || (kind === 'rename' && !entry)) return;
    const directory = entry ? (entry.is_directory && kind !== 'rename' ? entry.relative_path : entry.relative_path.split('/').slice(0, -1).join('/')) : '';
    entryEdit = { kind, directory, entry: entry ?? undefined };
    entryName = kind === 'rename' ? entry!.name : ''; entryError = null; contextMenu = null;
    view = 'files'; sidebarVisible = true;
    tick().then(() => { entryInput.focus(); entryInput.select(); });
  }
  async function submitEntry() {
    const edit = entryEdit;
    if (!edit) return;
    entryError = null;
    await controller.perform(async () => {
      try {
        if (edit.kind === 'rename') await controller.renameEntry(edit.entry!.entry_id, entryName);
        else await controller.createEntry(edit.directory, entryName, edit.kind === 'folder');
        entryEdit = null; selectedEntry = null;
      } catch (error) { entryError = error instanceof Error ? error.message : 'The entry could not be changed.'; }
    });
  }
  function askDelete(entry = selectedEntry) {
    if (!entry || $model.busy) return;
    deleteTarget = entry; contextMenu = null; deleteDialog.showModal();
  }
  function explorerKey(event: KeyboardEvent) {
    if (event.target instanceof HTMLInputElement || $model.busy) return;
    if (event.key === 'F2' && selectedEntry) { event.preventDefault(); editEntry('rename'); }
    if (event.key === 'Delete' && selectedEntry) { event.preventDefault(); askDelete(); }
    if ((event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) && selectedEntry) {
      event.preventDefault();
      const rect = (event.target as HTMLElement).getBoundingClientRect();
      contextMenu = { entry: selectedEntry, x: rect.left + 20, y: rect.bottom };
      tick().then(() => document.querySelector<HTMLButtonElement>('.explorer-menu button')?.focus());
    }
  }
  function cycleTab(step: number) {
    const docs = $model.documents;
    if (docs.length < 2 || !active) return;
    const index = docs.findIndex(d => d.document_id === active!.document_id);
    showTab(docs[(index + step + docs.length) % docs.length].document_id);
  }
  async function newTerminal() {
    showPanel('terminal');
    await controller.perform(async () => { await controller.startTerminal(); });
  }
  function toggleTerminal() {
    if (panelVisible && panelTab === 'terminal') { panelVisible = false; return; }
    showPanel('terminal');
    if (!$model.terminals.length && trusted) void newTerminal();
  }
  async function openQuick(prefix = '') {
    quickQuery = prefix; quickIndex = 0; quickFiles = []; quickOpen = true;
    await tick(); quickDialog?.showModal(); quickInput?.focus();
    // WebKit puts the cursor before a text that a script set.
    quickInput?.setSelectionRange(prefix.length, prefix.length);
    void refreshQuick();
  }
  async function refreshQuick() {
    const query = quickQuery;
    if (query.startsWith('>') || query.startsWith(':') || !$model.workspace) { quickFiles = []; quickSymbols = []; return; }
    if (query.startsWith('#')) {
      quickFiles = [];
      if (!trusted || !$model.language) { quickSymbols = []; return; }
      const seq = ++quickSeq;
      try { const syms = await controller.workspaceSymbols(query.slice(1).trim()); if (seq === quickSeq) { quickSymbols = syms; quickIndex = 0; } }
      catch { if (seq === quickSeq) quickSymbols = []; }
      return;
    }
    quickSymbols = [];
    const seq = ++quickSeq;
    try { const files = await controller.findFiles(query); if (seq === quickSeq) { quickFiles = files; quickIndex = 0; } }
    catch { if (seq === quickSeq) quickFiles = []; }
  }
  let quickCommands = $derived(quickQuery.startsWith('>')
    ? commands().filter(c => `${c.group} ${c.label}`.toLowerCase().includes(quickQuery.slice(1).trim().toLowerCase())) : []);
  let quickLine = $derived(quickQuery.startsWith(':') ? quickQuery.slice(1).trim() : null);
  function acceptQuick(index = quickIndex) {
    if (quickLine !== null) {
      leave();
      const [line, column] = quickLine.split(/[:,]/).map(n => Number.parseInt(n, 10));
      if (active && Number.isFinite(line)) goTo(active.document_id, Math.max(0, line - 1), Number.isFinite(column) ? Math.max(0, column - 1) : 0);
      quickDialog.close(); return;
    }
    if (quickQuery.startsWith('>')) {
      const command = quickCommands[index];
      if (command && command.enabled !== false) { quickDialog.close(); command.run(); }
      return;
    }
    if (quickQuery.startsWith('#')) {
      const sym = quickSymbols[index];
      if (sym) { quickDialog.close(); openLocation({ path: sym.path, line: sym.line, character: sym.character, end_line: sym.line, end_character: sym.character }); }
      return;
    }
    const file = quickFiles[index];
    if (file) { quickDialog.close(); leave(); work(() => controller.openEntry(file.entry_id)); }
  }
  function quickKey(event: KeyboardEvent) {
    const count = quickQuery.startsWith('>') ? quickCommands.length : quickQuery.startsWith('#') ? quickSymbols.length : quickFiles.length;
    if (event.key === 'ArrowDown') { event.preventDefault(); quickIndex = Math.min(count - 1, quickIndex + 1); }
    else if (event.key === 'ArrowUp') { event.preventDefault(); quickIndex = Math.max(0, quickIndex - 1); }
    else if (event.key === 'Enter') { event.preventDefault(); acceptQuick(); }
  }
  async function runSearch() {
    const query = searchQuery.trim();
    if (!query || !$model.workspace) { searchResults = null; return; }
    searching = true; searchError = null;
    try { const result = await controller.searchText(query, searchCase); searchResults = { ...result, query }; }
    catch (error) { searchResults = null; searchError = error instanceof Error ? error.message : 'The search failed.'; }
    finally { searching = false; }
  }
  async function openMatch(match: SearchMatch) {
    await controller.perform(async () => {
      leave();
      await controller.openEntry(match.entry_id);
      const doc = $model.documents.find(d => d.relative_path === match.relative_path);
      if (doc) goTo(doc.document_id, match.line, match.character);
    });
  }
  function drag(kind: 'sidebar' | 'panel' | 'adi', event: PointerEvent) {
    event.preventDefault();
    const start = { x: event.clientX, y: event.clientY, width: sidebarWidth, height: panelHeight, adiWidth };
    const move = (e: PointerEvent) => {
      if (kind === 'sidebar') sidebarWidth = Math.min(560, Math.max(180, start.width + e.clientX - start.x));
      else if (kind === 'adi') adiWidth = Math.min(640, Math.max(280, start.adiWidth - (e.clientX - start.x)));
      else panelHeight = Math.min(window.innerHeight - 220, Math.max(110, start.height - (e.clientY - start.y)));
    };
    const up = () => { window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up); };
    window.addEventListener('pointermove', move); window.addEventListener('pointerup', up);
  }

  function commands(): Command[] {
    const ws = !!$model.workspace, doc = !!active, busy = $model.busy;
    return [
      { id: 'file.new', group: 'File', label: 'New File…', key: 'Ctrl+N', enabled: ws && !busy, run: () => editEntry('file') },
      { id: 'file.newFolder', group: 'File', label: 'New Folder…', key: 'Ctrl+Shift+N', enabled: ws && !busy, run: () => editEntry('folder') },
      { id: 'file.newWindow', group: 'File', label: 'New Window', key: 'Ctrl+Alt+N', enabled: desktopAvailable, run: () => work(() => controller.newWindow()) },
      { id: 'file.newProject', group: 'File', label: 'New Project…', enabled: desktopAvailable && !busy, run: newProject },
      { id: 'file.open', group: 'File', label: 'Open Project / Folder…', key: 'Ctrl+O', enabled: desktopAvailable && !busy, run: () => changeProject(() => controller.chooseWorkspace()) },
      { id: 'file.closeFolder', group: 'File', label: 'Close Folder', enabled: ws && !busy, run: () => changeProject(() => controller.closeWorkspace()) },
      { id: 'file.rename', group: 'File', label: 'Rename Selected Entry…', key: 'F2', enabled: ws && !!selectedEntry && !busy, run: () => editEntry('rename') },
      { id: 'file.delete', group: 'File', label: 'Move Selected Entry to Recycle Bin…', key: 'Delete', enabled: ws && !!selectedEntry && !busy, run: () => askDelete() },
      { id: 'file.quick', group: 'File', label: 'Quick Open File…', key: 'Ctrl+P', enabled: ws, run: () => openQuick() },
      { id: 'file.save', group: 'File', label: 'Save', key: 'Ctrl+S', enabled: doc, run: save },
      { id: 'file.saveAll', group: 'File', label: 'Save All', key: 'Ctrl+Alt+S', enabled: dirtyCount > 0, run: () => work(() => controller.saveAll()) },
      { id: 'file.autoSave', group: 'File', label: $model.settings.auto_save === 'off' ? 'Auto Save' : '✓ Auto Save', enabled: desktopAvailable, run: () => work(() => controller.toggleAutoSave()) },
      { id: 'file.close', group: 'File', label: 'Close Editor', key: 'Ctrl+W', enabled: doc, run: () => active && closeDocument(active) },
      { id: 'file.closeOthers', group: 'File', label: 'Close Other Saved Editors', enabled: $model.documents.length > 1 && doc, run: () => active && closeOthers(active.document_id) },
      { id: 'file.closeSaved', group: 'File', label: 'Close All Saved Editors', enabled: $model.documents.some(d => !isDirty(d)), run: closeSaved },
      { id: 'file.reload', group: 'File', label: 'Reload Active File from Disk', enabled: doc && !isDirty(active!), run: () => active && work(() => controller.reloadDocument(active!.document_id)) },
      { id: 'file.prefs', group: 'File', label: 'Preferences…', key: 'Ctrl+,', enabled: desktopAvailable, run: openSettings },
      { id: 'edit.undo', group: 'Edit', label: 'Undo', key: 'Ctrl+Z', enabled: doc, run: () => editorDo('undo') },
      { id: 'edit.redo', group: 'Edit', label: 'Redo', key: 'Ctrl+Y', enabled: doc, run: () => editorDo('redo') },
      { id: 'edit.find', group: 'Edit', label: 'Find', key: 'Ctrl+F', enabled: doc, run: () => editorDo('find') },
      { id: 'edit.replace', group: 'Edit', label: 'Replace', key: 'Ctrl+H', enabled: doc, run: () => editorDo('replace') },
      { id: 'edit.search', group: 'Edit', label: 'Search in Workspace', key: 'Ctrl+Shift+F', enabled: ws, run: () => { view = 'files'; showView('search'); } },
      { id: 'edit.comment', group: 'Edit', label: 'Toggle Line Comment', key: 'Ctrl+/', enabled: doc, run: () => editorDo('comment') },
      { id: 'edit.format', group: 'Edit', label: 'Format Document (adesh format)', key: 'Shift+Alt+F', enabled: doc && trusted && !!active?.relative_path.endsWith('.adesh'), run: formatDoc },
      { id: 'sel.all', group: 'Selection', label: 'Select All', key: 'Ctrl+A', enabled: doc, run: () => editorDo('selectAll') },
      { id: 'sel.line', group: 'Selection', label: 'Select Current Line', key: 'Ctrl+L', enabled: doc, run: () => editorDo('selectLine') },
      { id: 'sel.next', group: 'Selection', label: 'Add Next Occurrence', key: 'Ctrl+D', enabled: doc, run: () => editorDo('selectNext') },
      { id: 'sel.allOcc', group: 'Selection', label: 'Select All Occurrences', key: 'Ctrl+Shift+L', enabled: doc, run: () => editorDo('selectAllOccurrences') },
      { id: 'sel.cursorUp', group: 'Selection', label: 'Add Cursor Above', key: 'Ctrl+Alt+↑', enabled: doc, run: () => editorDo('addCursorAbove') },
      { id: 'sel.cursorDown', group: 'Selection', label: 'Add Cursor Below', key: 'Ctrl+Alt+↓', enabled: doc, run: () => editorDo('addCursorBelow') },
      { id: 'sel.lineEnds', group: 'Selection', label: 'Add Cursors to Line Ends', key: 'Shift+Alt+I', enabled: doc, run: () => editorDo('cursorsAtLineEnds') },
      { id: 'sel.deleteLine', group: 'Selection', label: 'Delete Line', key: 'Ctrl+Shift+K', enabled: doc, run: () => editorDo('deleteLine') },
      { id: 'sel.moveUp', group: 'Selection', label: 'Move Line Up', key: 'Alt+↑', enabled: doc, run: () => editorDo('moveLineUp') },
      { id: 'sel.moveDown', group: 'Selection', label: 'Move Line Down', key: 'Alt+↓', enabled: doc, run: () => editorDo('moveLineDown') },
      { id: 'sel.copyDown', group: 'Selection', label: 'Copy Line Down', key: 'Shift+Alt+↓', enabled: doc, run: () => editorDo('copyLineDown') },
      { id: 'sel.copyUp', group: 'Selection', label: 'Copy Line Up', key: 'Shift+Alt+↑', enabled: doc, run: () => editorDo('copyLineUp') },
      { id: 'sel.bracket', group: 'Selection', label: 'Jump to Matching Bracket', key: 'Ctrl+Shift+\\', enabled: doc, run: () => editorDo('jumpToBracket') },
      { id: 'sel.upper', group: 'Selection', label: 'Transform Selection to Uppercase', enabled: doc, run: () => editorDo('uppercase') },
      { id: 'sel.lower', group: 'Selection', label: 'Transform Selection to Lowercase', enabled: doc, run: () => editorDo('lowercase') },
      { id: 'sel.title', group: 'Selection', label: 'Transform Selection to Title Case', enabled: doc, run: () => editorDo('titleCase') },
      { id: 'sel.cursor', group: 'Selection', label: 'Add Cursor (Alt+Click in Editor)', key: 'Alt+Click', enabled: doc, run: () => {} },
      { id: 'view.embedded', group: 'View', label: embeddedMode ? 'Switch to Code Editor' : 'Open Embedded IDE (Boards & Flash)', run: () => { embeddedMode = !embeddedMode; if (embeddedMode && !$model.boards.length) void controller.loadBoards().catch(() => {}); } },
      { id: 'view.adi', group: 'View', label: adiVisible ? 'Hide ADI Assistant Panel' : 'Show ADI Assistant Panel', key: 'Ctrl+Shift+A', run: () => { adiVisible = !adiVisible; } },
      { id: 'view.adiFocus', group: 'View', label: 'Ask ADI Inline Chat', key: 'Ctrl+I', run: () => { adiVisible = true; adiFocusToken += 1; } },
      { id: 'adi.explain', group: 'Run', label: 'ADI: Explain Active File', enabled: doc && trusted, run: () => triggerAdi('explain') },
      { id: 'adi.fix', group: 'Run', label: 'ADI: Fix Active File', enabled: doc && trusted, run: () => triggerAdi('fix') },
      { id: 'adi.review', group: 'Run', label: 'ADI: Review Active File', enabled: doc && trusted, run: () => triggerAdi('review') },
      { id: 'adi.optimize', group: 'Run', label: 'ADI: Optimize Active File', enabled: doc && trusted, run: () => triggerAdi('optimize') },
      { id: 'adi.security', group: 'Run', label: 'ADI: Security Scan', enabled: trusted, run: () => triggerAdi('security_scan') },
      { id: 'view.adiSettings', group: 'View', label: 'AI & ADI Settings…', enabled: desktopAvailable, run: () => { settingsTab = 'ai'; openSettings(); } },
      { id: 'view.palette', group: 'View', label: 'Command Palette…', key: 'Ctrl+Shift+P', run: () => openQuick('>') },
      { id: 'view.files', group: 'View', label: 'Files', key: 'Ctrl+Shift+E', run: () => showView('files') },
      { id: 'view.search', group: 'View', label: 'Search', key: 'Ctrl+Shift+F', enabled: ws, run: () => showView('search') },
      { id: 'view.git', group: 'View', label: 'Source Control (Git)', key: 'Ctrl+Shift+G', enabled: ws, run: () => showView('git') },
      { id: 'view.github', group: 'View', label: 'GitHub', enabled: ws, run: () => showView('github') },
      { id: 'view.packages', group: 'View', label: 'ADL Packages', enabled: ws, run: () => showView('packages') },
      { id: 'view.depGraph', group: 'View', label: 'ADL Dependency Graph', enabled: trusted, run: () => { controller.setAdlGraphOpen(true); if (!$model.adl) work(() => controller.adlStatus()); } },
      { id: 'view.outline', group: 'View', label: 'Outline', key: 'Ctrl+Shift+O', run: () => showView('outline') },
      { id: 'view.tools', group: 'View', label: 'Toolchain', run: () => showView('tools') },
      { id: 'view.sidebar', group: 'View', label: sidebarVisible ? 'Hide Side Panel' : 'Show Side Panel', key: 'Ctrl+B', run: () => { sidebarVisible = !sidebarVisible; } },
      { id: 'view.minimap', group: 'View', label: showMinimap ? 'Hide Code Minimap' : 'Show Code Minimap', run: () => { showMinimap = !showMinimap; } },
      { id: 'view.splitCode', group: 'View', label: splitMode === 'code' ? 'Close Split Editor' : 'Split Editor Right', key: 'Ctrl+\\', enabled: doc, run: toggleSplitCode },
      { id: 'view.preview', group: 'View', label: 'Open Live Preview (MD / HTML / SVG)', enabled: doc, run: () => openPreview() },
      { id: 'view.previewLocal', group: 'View', label: 'Open Localhost Preview', run: () => openPreview('localhost') },
      { id: 'view.panel', group: 'View', label: panelVisible ? 'Hide Bottom Panel' : 'Show Bottom Panel', key: 'Ctrl+J', run: () => { panelVisible = !panelVisible; } },
      { id: 'view.zoomIn', group: 'View', label: 'Larger Editor Text', key: 'Ctrl+=', enabled: desktopAvailable, run: () => zoom(1) },
      { id: 'view.zoomOut', group: 'View', label: 'Smaller Editor Text', key: 'Ctrl+-', enabled: desktopAvailable, run: () => zoom(-1) },
      { id: 'view.zoomReset', group: 'View', label: 'Reset Editor Text Size', key: 'Ctrl+0', enabled: desktopAvailable, run: () => zoom(null) },
      { id: 'view.wrap', group: 'View', label: $model.settings.word_wrap ? 'Turn Off Word Wrap' : 'Turn On Word Wrap', key: 'Alt+Z', enabled: desktopAvailable, run: () => work(() => controller.settings({ ...$model.settings, word_wrap: !$model.settings.word_wrap })) },
      { id: 'view.codeGraph', group: 'View', label: 'Visualize Folder Dependency Graph (2D/3D)…', enabled: ws && !busy, run: () => work(async () => { await controller.analyzeFolder(selectedEntry?.is_directory ? selectedEntry.relative_path : (selectedEntry?.relative_path.split('/').slice(0, -1).join('/') ?? '')); }) },
      { id: 'view.theme', group: 'View', label: `Switch Theme (${themeLabel(nextTheme($model.settings.theme))})`, enabled: desktopAvailable, run: () => work(() => controller.settings({ ...$model.settings, theme: nextTheme($model.settings.theme) })) },
      { id: 'go.line', group: 'Go', label: 'Go to Line…', key: 'Ctrl+G', enabled: doc, run: () => openQuick(':') },
      { id: 'go.file', group: 'Go', label: 'Go to File…', key: 'Ctrl+P', enabled: ws, run: () => openQuick() },
      { id: 'go.def', group: 'Go', label: 'Go to Definition (ALS)', key: 'F12', enabled: alsReady, run: () => goToDefinition() },
      { id: 'go.refs', group: 'Go', label: 'Find All References (ALS)', key: 'Shift+F12', enabled: alsReady, run: findReferences },
      { id: 'go.sig', group: 'Go', label: 'Trigger Signature Help (ALS)', key: 'Ctrl+Shift+Space', enabled: alsReady, run: () => editorDo('signature') },
      { id: 'go.wsSym', group: 'Go', label: 'Go to Workspace Symbol… (ALS)', key: 'Ctrl+T', enabled: ws && trusted && !!$model.language, run: () => openQuick('#') },
      { id: 'go.next', group: 'Go', label: 'Next Editor', key: 'Ctrl+Tab', enabled: $model.documents.length > 1, run: () => cycleTab(1) },
      { id: 'go.prev', group: 'Go', label: 'Previous Editor', key: 'Ctrl+Shift+Tab', enabled: $model.documents.length > 1, run: () => cycleTab(-1) },
      { id: 'go.problems', group: 'Go', label: 'Problems', key: 'Ctrl+Shift+M', run: () => showPanel('problems') },
      { id: 'go.tests', group: 'Go', label: 'Test Explorer', run: () => showPanel('tests') },
      { id: 'go.boards', group: 'Go', label: 'Embedded Board Registry', run: () => { showPanel('boards'); if (!$model.boards.length) void controller.loadBoards().catch(() => {}); } },
      { id: 'go.rename', group: 'Go', label: 'Rename Symbol… (ALS)', key: 'F2', enabled: alsReady, run: openRename },
      { id: 'go.actions', group: 'Go', label: 'Quick Fix and Code Actions… (ALS)', key: 'Ctrl+.', enabled: alsReady, run: () => editorDo('codeActions') },
      { id: 'go.nextProblem', group: 'Go', label: 'Next Problem in File', key: 'F8', enabled: doc, run: () => editorDo('nextProblem') },
      { id: 'go.prevProblem', group: 'Go', label: 'Previous Problem in File', key: 'Shift+F8', enabled: doc, run: () => editorDo('previousProblem') },
      { id: 'go.back', group: 'Go', label: 'Back', key: 'Alt+←', enabled: doc, run: () => navigate('goBack') },
      { id: 'go.forward', group: 'Go', label: 'Forward', key: 'Alt+→', enabled: doc, run: () => navigate('goForward') },
      { id: 'go.fold', group: 'Go', label: 'Fold Region', key: 'Ctrl+Shift+[', enabled: doc, run: () => editorDo('fold') },
      { id: 'go.unfold', group: 'Go', label: 'Unfold Region', key: 'Ctrl+Shift+]', enabled: doc, run: () => editorDo('unfold') },
      { id: 'go.foldAll', group: 'Go', label: 'Fold All Regions', enabled: doc, run: () => editorDo('foldAll') },
      { id: 'go.unfoldAll', group: 'Go', label: 'Unfold All Regions', enabled: doc, run: () => editorDo('unfoldAll') },
      { id: 'edit.sortAsc', group: 'Edit', label: 'Sort Lines Ascending', enabled: doc && active?.recovery_text === null, run: () => editorDo('sortLinesAsc') },
      { id: 'edit.sortDesc', group: 'Edit', label: 'Sort Lines Descending', enabled: doc && active?.recovery_text === null, run: () => editorDo('sortLinesDesc') },
      { id: 'edit.trimWhitespace', group: 'Edit', label: 'Trim Trailing Whitespace', enabled: doc && active?.recovery_text === null, run: () => editorDo('trimTrailingWhitespace') },
      { id: 'edit.dedupeLines', group: 'Edit', label: 'Remove Duplicate Lines', enabled: doc && active?.recovery_text === null, run: () => editorDo('deduplicateLines') },
      { id: 'edit.joinLines', group: 'Edit', label: 'Join Lines', enabled: doc && active?.recovery_text === null, run: () => editorDo('joinLines') },
      { id: 'file.copyRelPath', group: 'File', label: 'Copy Relative File Path', enabled: doc && !!active, run: () => { if (active) { void navigator.clipboard?.writeText(active.relative_path); controller.setStatus(`Copied ${active.relative_path}`); } } },
      { id: 'run.run', group: 'Run', label: `Run File (${$model.runMode})`, key: 'F5', enabled: doc && trusted && !$model.running && canRunMode($model.runMode, active?.relative_path), run: () => run($model.runMode) },
      { id: 'run.check', group: 'Run', label: 'Check File (adesh check)', key: 'Ctrl+Shift+B', enabled: doc && trusted && !$model.running && canRunMode('check', active?.relative_path), run: () => run('check') },
      { id: 'run.buildDev', group: 'Run', label: 'Build Dev Executable (O0)', enabled: doc && trusted && !$model.running && !!active?.relative_path.endsWith('.adesh'), run: () => run('build_dev') },
      { id: 'run.doctor', group: 'Run', label: 'Toolchain Health Check (adesh doctor)', enabled: !busy, run: () => { view = 'tools'; sidebarVisible = true; work(async () => { await controller.doctor(); }); } },
      { id: 'run.test', group: 'Run', label: 'Test File (adesh test)', key: 'Ctrl+Shift+T', enabled: doc && trusted && !$model.running && canRunMode('test', active?.relative_path), run: runTests },
      { id: 'run.engines', group: 'Run', label: 'Compare Engines (interpreter, Cranelift, Adesh JIT)', key: 'Ctrl+F5', enabled: doc && trusted && !$model.running && !!active?.relative_path.endsWith('.adesh'), run: compareEngines },
      { id: 'view.lab', group: 'View', label: splitMode === 'lab' ? 'Close Compiler Lab' : 'Open Compiler Lab (CFG and IR stages)', key: 'Ctrl+Alt+L', enabled: doc, run: toggleLab },
      { id: 'view.trace', group: 'View', label: splitMode === 'trace' ? 'Close Adesh Code Trace' : 'Open Adesh Code Trace (step-by-step)', key: 'Ctrl+Alt+T', enabled: doc, run: toggleTrace },
      { id: 'view.memory', group: 'View', label: splitMode === 'memory' ? 'Close Memory Intelligence' : 'Open Adesh Code Memory Intelligence', key: 'Ctrl+Alt+M', enabled: doc, run: toggleMemory },
      { id: 'run.args', group: 'Run', label: 'Run with Arguments…', enabled: doc && trusted && !$model.running && !!active?.relative_path.endsWith('.adesh'), run: () => openRunArgs() },
      { id: 'debug.start', group: 'Run', label: 'Debug File', key: 'Alt+F5', enabled: canDebug, run: () => startDebug() },
      { id: 'debug.startStopped', group: 'Run', label: 'Debug File and Stop at the First Line', enabled: canDebug, run: () => startDebug([], true) },
      { id: 'debug.args', group: 'Run', label: 'Debug with Arguments…', enabled: canDebug, run: () => openRunArgs(true) },
      { id: 'debug.continue', group: 'Run', label: 'Continue', key: 'F5', enabled: $debug.phase === 'stopped', run: () => control('continue') },
      { id: 'debug.pause', group: 'Run', label: 'Pause', key: 'F6', enabled: $debug.phase === 'running', run: () => control('pause') },
      { id: 'debug.over', group: 'Run', label: 'Step Over', key: 'F10', enabled: $debug.phase === 'stopped', run: () => control('step_over') },
      { id: 'debug.into', group: 'Run', label: 'Step Into', key: 'F11', enabled: $debug.phase === 'stopped', run: () => control('step_into') },
      { id: 'debug.out', group: 'Run', label: 'Step Out', key: 'Shift+F11', enabled: $debug.phase === 'stopped', run: () => control('step_out') },
      { id: 'debug.restart', group: 'Run', label: 'Restart Debugging', key: 'Ctrl+Shift+F5', enabled: isDebugging && $debug.phase !== 'starting' && !busy, run: restartDebug },
      { id: 'debug.toggle', group: 'Run', label: 'Toggle Breakpoint', key: 'F9', enabled: !!active?.relative_path.endsWith('.adesh'), run: () => toggleBreakpoint(active!.relative_path, cursor.line) },
      { id: 'debug.edit', group: 'Run', label: 'Edit Breakpoint (Condition, Hit Count, Log)…', enabled: !!active?.relative_path.endsWith('.adesh'), run: () => editBreakpoint(active!.relative_path, cursor.line) },
      { id: 'debug.panel', group: 'Go', label: 'Debugger', run: () => showPanel('debug') },
      { id: 'run.stop', group: 'Run', label: 'Stop Run', key: 'Shift+F5', enabled: $model.running, run: () => work(() => controller.cancelRun()) },
      { id: 'git.refresh', group: 'Go', label: 'Git: Refresh Status', enabled: trusted && !busy, run: () => { view = 'git'; sidebarVisible = true; tool(() => controller.gitStatus()); } },
      { id: 'git.stageAll', group: 'Go', label: 'Git: Stage All Changes', enabled: trusted && ($model.git?.changes.length ?? 0) > 0 && !busy, run: () => work(() => controller.gitStageAll()) },
      { id: 'git.pull', group: 'Go', label: 'Git: Pull', enabled: trusted && !!$model.git?.is_repo && !busy, run: () => work(() => controller.gitPull()) },
      { id: 'git.push', group: 'Go', label: 'Git: Push', enabled: trusted && !!$model.git?.is_repo && !busy, run: () => tool(() => controller.gitPush()) },
      { id: 'run.als', group: 'Run', label: $model.language ? 'Stop Language Server' : 'Start Language Server', enabled: trusted && !busy, run: () => work(() => $model.language ? controller.stopAls() : controller.connectAls()) },
      { id: 'run.trust', group: 'Run', label: 'Review Workspace Trust…', enabled: ws && !trusted && !busy, run: () => work(() => controller.trust()) },
      { id: 'run.restrict', group: 'Run', label: 'Restrict Workspace and Stop Tools', enabled: trusted && !busy, run: () => work(() => controller.restrict()) },
      { id: 'run.output', group: 'Run', label: 'Clear Output', enabled: !$model.running && !!$model.output, run: () => controller.clearOutput() },
      { id: 'term.new', group: 'Terminal', label: 'New Terminal', key: 'Ctrl+Shift+`', enabled: trusted && $model.terminals.length < 4, run: () => void newTerminal() },
      { id: 'term.toggle', group: 'Terminal', label: 'Toggle Terminal', key: 'Ctrl+`', enabled: ws, run: toggleTerminal },
      { id: 'term.kill', group: 'Terminal', label: 'Kill Active Terminal', enabled: !!$model.activeTerminalId, run: () => { const id = $model.activeTerminalId; if (id) work(() => controller.closeTerminal(id)); } },
      { id: 'help.shortcuts', group: 'Help', label: 'Keyboard Shortcuts', key: 'Ctrl+K Ctrl+S', run: () => shortcutsDialog?.showModal() },
      { id: 'help.palette', group: 'Help', label: 'Show All Commands', key: 'F1', run: () => openQuick('>') },
    ];
  }
  const menus = ['File', 'Edit', 'Selection', 'View', 'Go', 'Run', 'Terminal', 'Help'];
  let allCommands = $derived(commands());
  let byId = $derived(new Map(allCommands.map(c => [c.id, c])));
  const exec = (id: string) => { const c = byId.get(id); if (c && c.enabled !== false) c.run(); };

  onMount(() => {
    void controller.initialize();
    let unlisten: (() => void) | undefined;
    if (appWindow) {
      const sync = () => { void appWindow.isMaximized().then(v => { isMaximized = v; }).catch(() => {}); };
      sync();
      void appWindow.onResized(sync).then(fn => { unlisten = fn; }).catch(() => {});
    }
    const isOutsideDialog = (dialog: HTMLDialogElement, event: MouseEvent | PointerEvent) => {
      const rect = dialog.getBoundingClientRect();
      return event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom;
    };
    let backdropDown: HTMLDialogElement | null = null;
    const onDialogPointerDown = (event: PointerEvent) => {
      backdropDown = event.target instanceof HTMLDialogElement && event.target.open && isOutsideDialog(event.target, event)
        ? event.target
        : null;
    };
    const onDialogClick = (event: MouseEvent) => {
      const dialog = backdropDown;
      backdropDown = null;
      if (dialog && event.target === dialog && dialog.open && isOutsideDialog(dialog, event)) {
        dialog.close();
      }
    };
    document.addEventListener('pointerdown', onDialogPointerDown, true);
    document.addEventListener('click', onDialogClick, true);
    return () => {
      document.removeEventListener('pointerdown', onDialogPointerDown, true);
      document.removeEventListener('click', onDialogClick, true);
      unlisten?.();
      controller.dispose();
    };
  });
  $effect(() => {
    document.documentElement.dataset.theme = $model.settings.theme;
    document.documentElement.style.setProperty('--editor-font', fontStack($model.settings.font_family));
    document.documentElement.style.setProperty('--editor-ligatures', $model.settings.font_ligatures ? 'normal' : 'none');
  });
  // Reopen the editors of the last session, then keep the session up to date.
  let restoredFor = $state<string | undefined>();
  $effect(() => {
    const id = workspaceId;
    untrack(() => {
      navigation.clear(); renamePreview = null;
      if (!id || id === restoredFor) return;
      const root = $model.workspace!.root, session = $model.documents.length ? null : loadSession(root);
      tool(async () => {
        for (const path of session?.paths ?? []) {
          if (workspaceId !== id) return;
          try { await controller.openPath(path); } catch { /* moved or deleted since */ }
        }
        const last = $model.documents.find(d => d.relative_path === session?.active);
        if (last) controller.select(last.document_id);
        restoredFor = id;
      });
    });
  });
  $effect(() => {
    if (workspaceId && restoredFor === workspaceId) saveSession($model.workspace!.root, { paths: $model.documents.map(d => d.relative_path), active: active?.relative_path ?? null });
  });
  $effect(() => { void workspaceId; selectedEntry = null; entryEdit = null; contextMenu = null; searchResults = null; });
  $effect(() => { void quickQuery; if (quickOpen) { const t = setTimeout(() => void refreshQuick(), 90); return () => clearTimeout(t); } });
  $effect(() => {
    if ($model.readyMs !== null && splashVisible && !splashFading) {
      const elapsed = Date.now() - splashStartedAt;
      const wait = Math.max(0, 650 - elapsed);
      const t = setTimeout(dismissSplash, wait);
      return () => clearTimeout(t);
    }
  });

  function keydown(event: KeyboardEvent) {
    if ($model.closing) { event.preventDefault(); return; }
    if (event.defaultPrevented) return;
    if (document.querySelector('dialog[open]')) return;
    const key = event.key.toLowerCase(), ctrl = event.ctrlKey || event.metaKey, shift = event.shiftKey, alt = event.altKey;
    let id: string | null = null;
    if (chord) {
      chord = false;
      if (ctrl && key === 's') id = 'help.shortcuts';
      if (id) { event.preventDefault(); exec(id); }
      return;
    }
    if (key === 'f1') id = 'help.palette';
    else if (key === 'f5') id = alt ? 'debug.start' : ctrl && shift ? 'debug.restart' : shift ? 'run.stop' : ctrl ? 'run.engines' : isDebugging ? 'debug.continue' : 'run.run';
    else if (key === 'f6') id = 'debug.pause';
    else if (key === 'f9') id = 'debug.toggle';
    else if (key === 'f10') id = 'debug.over';
    else if (key === 'f11') id = shift ? 'debug.out' : 'debug.into';
    else if (key === 'f8') id = shift ? 'go.prevProblem' : 'go.nextProblem';
    else if (alt && !ctrl && !shift && key === 'arrowleft') id = 'go.back';
    else if (alt && !ctrl && !shift && key === 'arrowright') id = 'go.forward';
    else if (key === 'f12') id = shift ? 'go.refs' : 'go.def';
    else if (alt && !ctrl && key === 'z') id = 'view.wrap';
    else if (alt && shift && !ctrl && key === 'f') id = 'edit.format';
    else if (ctrl && !alt) {
      if (key === 'k' && !shift) { event.preventDefault(); chord = true; setTimeout(() => { chord = false; }, 1500); return; }
      const table: Record<string, string> = shift
        ? { n: 'file.newFolder', p: 'view.palette', f: 'view.search', e: 'view.files', g: 'view.git', o: 'view.outline', m: 'go.problems', b: 'run.check', t: 'run.test', a: 'view.adi', ' ': 'go.sig', '`': 'term.new', '~': 'term.new', tab: 'go.prev' }
        : { n: 'file.new', o: 'file.open', p: 'file.quick', s: 'file.save', w: 'file.close', t: 'go.wsSym', i: 'view.adiFocus', '\\': 'view.splitCode', ',': 'file.prefs', h: 'edit.replace', b: 'view.sidebar', j: 'view.panel',
            '=': 'view.zoomIn', '+': 'view.zoomIn', '-': 'view.zoomOut', '0': 'view.zoomReset', g: 'go.line', tab: 'go.next', '`': 'term.toggle', enter: 'run.run' };
      id = table[key] ?? null;
    } else if (ctrl && alt && key === 's') id = 'file.saveAll';
    else if (ctrl && alt && key === 'n') id = 'file.newWindow';
    else if (ctrl && alt && key === 'l') id = 'view.lab';
    else if (ctrl && alt && key === 't') id = 'view.trace';
    else if (ctrl && alt && key === 'm') id = 'view.memory';
    if (id) { event.preventDefault(); openMenu = null; exec(id); }
    else if (key === 'escape' && openMenu) openMenu = null;
    else if (key === 'escape') { contextMenu = null; entryEdit = null; }
  }
  function closeMenus(event: PointerEvent) {
    if (openMenu && !(event.target as HTMLElement).closest('.menubar')) openMenu = null;
    if (contextMenu && !(event.target as HTMLElement).closest('.explorer-menu')) contextMenu = null;
  }
</script>

{#snippet icon(name: string)}
  <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
    {#if name === 'files'}<path d="M5 4h7l4 4v12H5z"/><path d="M12 4v4h4"/><path d="M16 8h3v12h-3"/>
    {:else if name === 'search'}<circle cx="10.5" cy="10.5" r="6"/><path d="m15 15 5 5"/>
    {:else if name === 'outline'}<path d="M5 6h3M5 12h3M5 18h3M11 6h8M11 12h8M11 18h8"/>
    {:else if name === 'tools'}<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/>
    {:else if name === 'settings'}<circle cx="12" cy="12" r="3"/><path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M5.6 18.4l2.1-2.1M16.3 7.7l2.1-2.1"/>
    {:else if name === 'terminal'}<rect x="3.5" y="5" width="17" height="14" rx="2"/><path d="m7.5 10 3 2.5-3 2.5M12.5 15.5h4"/>
    {:else if name === 'play'}<path d="M8 5.5v13l10-6.5z"/>
    {:else if name === 'pause'}<path d="M9 6v12M15 6v12"/>
    {:else if name === 'debug'}<ellipse cx="12" cy="13.5" rx="4.5" ry="5.5"/><path d="M9.5 8.5a2.5 2.5 0 0 1 5 0M12 8.5V19M7.5 11.5 4.5 9.5M7.5 14h-3.5M8 17l-2.5 2M16.5 11.5l3-2M16.5 14h3.5M16 17l2.5 2"/>
    {:else if name === 'over'}<path d="M4.5 12a7.5 7.5 0 0 1 14.2-3.4M19 4.5v4.5h-4.5"/><circle cx="12" cy="16.5" r="1.8"/>
    {:else if name === 'into'}<path d="M12 3.5v9M8 9l4 4 4-4"/><circle cx="12" cy="18.5" r="1.8"/>
    {:else if name === 'out'}<path d="M12 13V4M8 7.5l4-4 4 4"/><circle cx="12" cy="18.5" r="1.8"/>
    {:else if name === 'restart'}<path d="M18.5 12a6.5 6.5 0 1 1-2-4.7M17.5 3.5v4.5H13"/>
    {:else if name === 'stop'}<rect x="7" y="7" width="10" height="10" rx="1.5"/>
    {:else if name === 'plus'}<path d="M12 5v14M5 12h14"/>
    {:else if name === 'trash'}<path d="M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12"/>
    {:else if name === 'panel'}<rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M3.5 14.5h17"/>
    {:else if name === 'sidebar'}<rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M9.5 4.5v15"/>
    {:else if name === 'chip'}<rect x="7" y="7" width="10" height="10" rx="1.5"/><path d="M9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4"/>
    {:else if name === 'git'}<circle cx="6.5" cy="6.5" r="2.2"/><circle cx="17.5" cy="8.5" r="2.2"/><circle cx="6.5" cy="17.5" r="2.2"/><path d="M6.5 8.7v6.6M8.7 17.5h4.3a4.5 4.5 0 0 0 4.5-4.5v-2.3"/>
    {:else if name === 'github'}<circle cx="12" cy="12" r="8.5"/><path d="M9 17.5v-2c0-1 .4-1.7 1-2-2.2-.3-3.5-1.2-3.5-3.4 0-.8.3-1.5.8-2-.2-.6-.1-1.3.1-1.8.8 0 1.6.4 2.1.8.8-.2 1.7-.3 2.5-.3s1.7.1 2.5.3c.5-.4 1.3-.8 2.1-.8.2.5.3 1.2.1 1.8.5.5.8 1.2.8 2 0 2.2-1.3 3.1-3.5 3.4.6.3 1 1 1 2v2"/>
    {:else if name === 'packages'}<path d="M12 3 4 7.5v9L12 21l8-4.5v-9L12 3z"/><path d="M4 7.5 12 12l8-4.5M12 12v9"/>
    {:else if name === 'graph'}<circle cx="6" cy="6.5" r="2.2"/><circle cx="18" cy="6.5" r="2.2"/><circle cx="12" cy="17.5" r="2.5"/><path d="M8 7.5l8 0M7.2 8.4l3.5 7M16.8 8.4l-3.5 7"/>
    {/if}
  </svg>
{/snippet}

<svelte:window onkeydown={keydown} onpointerdown={closeMenus} onblur={() => controller.onWindowBlur()} />

{#if splashVisible}
  <div class={["studio-splash", { fading: splashFading }]} role="status" aria-live="polite" aria-label="Loading Adesh Studio">
    <div class="splash-card">
      <div class="splash-logo-wrap">
        <div class="splash-glow"></div>
        <img src={logo} alt="Adesh Studio" width="76" height="76" />
      </div>
      <div class="splash-title">Adesh<strong>Studio</strong></div>
      <div class="splash-subtitle">Systems IDE &amp; Compiler Workbench · v0.1.0</div>
      <div class="splash-track" aria-hidden="true"><div class="splash-bar"></div></div>
      <div class="splash-status">
        {#if $model.readyMs !== null}
          {$model.workspace ? `Opened ${$model.workspace.name}` : 'Ready'}
        {:else}
          Initializing workspace &amp; toolchain…
        {/if}
      </div>
    </div>
  </div>
{/if}

<div class={["studio", { closing: $model.closing, 'no-status-bar': embeddedMode || !($model.settings.show_status_bar ?? true) }]} style:--sidebar-width="{sidebarVisible ? sidebarWidth : 0}px">
  <header class="forge-bar" data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region><img src={logo} alt="" width="24" height="24" data-tauri-drag-region /><span class="brand-name" data-tauri-drag-region>Adesh<strong data-tauri-drag-region>Studio</strong></span></div>
    <nav class="menubar" aria-label="Application menu">
      {#each menus as menu}
        <div class="menu-root">
          <button class={["menu-button", { open: openMenu === menu }]} aria-haspopup="menu" aria-expanded={openMenu === menu}
            onclick={() => { openMenu = openMenu === menu ? null : menu; }} onpointerenter={() => { if (openMenu) openMenu = menu; }}>{menu}</button>
          {#if openMenu === menu}
            <div class="menu-popover" role="menu">
              {#each allCommands.filter(c => c.group === menu) as command, index}
                {#if index > 0 && ['file.close', 'file.prefs', 'edit.find', 'edit.comment', 'view.sidebar', 'view.zoomIn', 'view.theme', 'go.next', 'go.problems', 'run.als', 'run.output', 'term.kill'].includes(command.id)}<div class="menu-separator"></div>{/if}
                <button role="menuitem" disabled={command.enabled === false} onclick={() => { openMenu = null; command.run(); }}>
                  <span>{command.label}</span>{#if command.key}<kbd>{command.key}</kbd>{/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/each}
    </nav>
    <button class="command-trigger" onclick={() => openQuick()} aria-label="Quick open">
      {@render icon('search')}<span>{$model.workspace ? `Search ${$model.workspace.name}` : 'Search files and commands'}</span><kbd>Ctrl P</kbd>
    </button>
    <div class="forge-actions">
      {#if $model.language}
        <button class="chip connected" disabled={$model.busy} onclick={() => work(() => controller.stopAls())} title="Stop language server"><span class="status-dot connected"></span>ALS {$model.language.version ?? ''}</button>
      {:else}
        <button class="chip" disabled={!trusted || $model.busy} onclick={() => work(() => controller.connectAls())} title={trusted ? 'Start language server' : 'Trust the workspace first'}><span class="status-dot"></span>ALS off</button>
      {/if}
      <button type="button" class={["adi-toggle-chip", { active: adiVisible }]} title="Toggle ADI Assistant Panel (Ctrl+Shift+A)" onclick={() => { adiVisible = !adiVisible; }}>✦ ADI</button>
      <select class="mode-select" aria-label="Run mode" value={$model.runMode}
        onchange={event => controller.setRunMode((event.currentTarget as HTMLSelectElement).value as RunMode)}>
        <option value="interpreter">Interpreter</option>
        <option value="native_jit">Native JIT</option>
        <option value="adesh_jit">Adesh JIT</option>
        <option value="build_dev">Build (O0)</option>
        <option value="check">Check</option>
        <option value="test">Test</option>
      </select>
      {#if isDebugging}
        <div class="debug-controls" role="toolbar" aria-label="Debugger">
          {#if $debug.phase === 'stopped'}<button class="icon-button" title="Continue (F5)" aria-label="Continue" onclick={() => exec('debug.continue')}>{@render icon('play')}</button>
          {:else}<button class="icon-button" title="Pause (F6)" aria-label="Pause" disabled={$debug.phase !== 'running'} onclick={() => exec('debug.pause')}>{@render icon('pause')}</button>{/if}
          {#each [['debug.over', 'over', 'Step over (F10)'], ['debug.into', 'into', 'Step into (F11)'], ['debug.out', 'out', 'Step out (Shift+F11)'], ['debug.restart', 'restart', 'Restart (Ctrl+Shift+F5)']] as [id, name, title] (id)}
            <button class="icon-button" {title} aria-label={title} disabled={byId.get(id)?.enabled === false} onclick={() => exec(id)}>{@render icon(name)}</button>
          {/each}
        </div>
      {/if}
      {#if $model.running}
        <button class="run-pill stop" onclick={() => work(() => controller.cancelRun())}>{@render icon('stop')}Stop</button>
      {:else}
        <button class="debug-pill" disabled={!canDebug} title="Debug file (Alt+F5)" aria-label="Debug file" onclick={() => exec('debug.start')}>{@render icon('debug')}Debug</button>
        <button class="run-pill" disabled={byId.get('run.run')?.enabled === false} onclick={() => run($model.runMode)} title="Run saved file (F5)">{@render icon('play')}{$model.runMode === 'check' ? 'Check' : $model.runMode === 'test' ? 'Test' : $model.runMode === 'build_dev' ? 'Build' : 'Run'}</button>
      {/if}
    </div>
    <div class="window-controls" aria-label="Window controls">
      <button type="button" class="win-btn" title="Minimize" aria-label="Minimize window" disabled={!desktopAvailable} onclick={winMinimize}>
        <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M2 6h8" /></svg>
      </button>
      <button type="button" class="win-btn" title={isMaximized ? 'Restore Down' : 'Maximize'} aria-label={isMaximized ? 'Restore window' : 'Maximize window'} disabled={!desktopAvailable} onclick={winToggleMaximize}>
        {#if isMaximized}
          <svg viewBox="0 0 12 12" aria-hidden="true"><rect x="2" y="4" width="6" height="6" rx="0.6" /><path d="M4 4V2.5a.5.5 0 0 1 .5-.5h5a.5.5 0 0 1 .5.5v5a.5.5 0 0 1-.5.5H8" /></svg>
        {:else}
          <svg viewBox="0 0 12 12" aria-hidden="true"><rect x="2.2" y="2.2" width="7.6" height="7.6" rx="0.8" /></svg>
        {/if}
      </button>
      <button type="button" class="win-btn close" title="Close" aria-label="Close window" disabled={!desktopAvailable} onclick={winClose}>
        <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 2.5l7 7M9.5 2.5l-7 7" /></svg>
      </button>
    </div>
  </header>

  {#if embeddedMode}
    <EmbeddedWorkbench
      {controller}
      settings={$model.settings}
      language={$model.language}
      {client}
      boards={$model.boards}
      {trusted}
      activeDocument={active ?? null}
      diagnostics={active && !active.pending ? $model.diagnostics[active.document_id] ?? [] : []}
      busy={$model.busy}
      onclose={() => { embeddedMode = false; }}
      onverify={() => { embeddedMode = false; panelVisible = true; panelTab = 'output'; run('check'); }}
      onbuild={() => { embeddedMode = false; panelVisible = true; panelTab = 'output'; run('build_dev'); }}
      onformat={formatDoc}
      onsave={save}
      ontoggleAls={() => work(() => $model.language ? controller.stopAls() : controller.connectAls())}
    />
  {:else}
  <div class={["body", { 'with-adi': adiVisible }]} style:--adi-width="{adiWidth}px">
    <nav class="dock" aria-label="Views">
      {#each [['files', 'Files'], ['search', 'Search'], ['git', 'Git'], ['github', 'GitHub'], ['packages', 'ADL'], ['outline', 'Outline'], ['tools', 'Tools']] as [id, label]}
        <button class={["dock-item", { active: sidebarVisible && view === id }]} title={label} aria-pressed={sidebarVisible && view === id} onclick={() => showView(id as View)}>
          {@render icon(id)}<span>{label}</span>
          {#if id === 'git' && ($model.git?.changes.length ?? 0) > 0}<span class="dock-badge">{$model.git!.changes.length}</span>{/if}
        </button>
      {/each}
      <button class={["dock-item", { active: !!$model.codeGraph }]} title="Dependency Graph 2D/3D & Static Analysis" disabled={!$model.workspace || $model.busy} onclick={() => work(async () => { await controller.analyzeFolder(selectedEntry?.is_directory ? selectedEntry.relative_path : (selectedEntry?.relative_path.split('/').slice(0, -1).join('/') ?? '')); })}>{@render icon('graph')}<span>Graph</span></button>
      <button class={["dock-item", { active: embeddedMode }]} title="Embedded IDE — Boards, Ports & Flashing" onclick={() => { embeddedMode = !embeddedMode; if (embeddedMode && !$model.boards.length) void controller.loadBoards().catch(() => {}); }}>{@render icon('chip')}<span>Embed</span></button>
      <div class="dock-spacer"></div>
      <button class="dock-item" title="Preferences (Ctrl+,)" disabled={!desktopAvailable} onclick={openSettings}>{@render icon('settings')}<span>Prefs</span></button>
    </nav>

    {#if sidebarVisible}
      <aside class="sidebar" aria-label="Side panel">
        {#if view === 'files'}
          <div class="side-heading"><span>Files</span>
            <div><button class="icon-button" title="New file (Ctrl+N)" aria-label="New file" disabled={!$model.workspace || $model.busy} onclick={() => editEntry('file')}>+▤</button>
            <button class="icon-button" title="New folder (Ctrl+Shift+N)" aria-label="New folder" disabled={!$model.workspace || $model.busy} onclick={() => editEntry('folder')}>+▱</button>
            <button class="icon-button" title="Visualize Dependency Graph (2D/3D)" aria-label="Visualize dependency graph" disabled={!$model.workspace || $model.busy} onclick={() => work(async () => { await controller.analyzeFolder(selectedEntry?.is_directory ? selectedEntry.relative_path : (selectedEntry?.relative_path.split('/').slice(0, -1).join('/') ?? '')); })}>{@render icon('graph')}</button>
            <button class="icon-button" title="Refresh" aria-label="Refresh explorer" disabled={!$model.workspace || $model.busy} onclick={() => work(() => controller.list(''))}>↻</button></div>
          </div>
          {#if $model.workspace}
            <div class="workspace-heading"><span class="project-mark">{$model.workspace.name.slice(0, 1).toUpperCase()}</span><strong title={displayPath($model.workspace.root)}>{$model.workspace.name}</strong>{#if dirtyCount}<span class="count">{dirtyCount}</span>{/if}
              <button class="icon-button" aria-label="Create at project root" title="Create file at project root" disabled={$model.busy} onclick={() => editEntry('file', null)}>+</button></div>
            {#if entryEdit}
              <form class="entry-form" onsubmit={event => { event.preventDefault(); void submitEntry(); }}>
                <label for="entry-name">{entryEdit.kind === 'rename' ? 'Rename' : entryEdit.kind === 'folder' ? 'New folder' : 'New file'} <small>in {entryEdit.directory || $model.workspace.name}</small></label>
                <input id="entry-name" bind:this={entryInput} bind:value={entryName} required maxlength="240" disabled={$model.busy} autocomplete="off" placeholder={entryEdit.kind === 'folder' ? 'Folder name' : 'File name, including extension'} onkeydown={event => { if (event.key === 'Escape') { event.preventDefault(); entryEdit = null; } }} />
                {#if entryError}<p class="field-error" role="alert">{entryError}</p>{/if}
                <div><button type="button" class="subtle-button" disabled={$model.busy} onclick={() => { entryEdit = null; }}>Cancel</button><button type="submit" class="primary-button" disabled={$model.busy || !entryName}>{entryEdit.kind === 'rename' ? 'Rename' : 'Create'}</button></div>
              </form>
            {/if}
            <div class="tree" role="group" aria-label="Workspace files">
              {#each flat as row (row.entry?.entry_id ?? `${row.path}-more`)}
                {#if row.entry}
                  <div class={["tree-entry", { selected: selectedEntry?.entry_id === row.entry.entry_id }]}>
                  <button class={["tree-row", rowClass(row.entry!.relative_path), { "tree-active": active?.relative_path === row.entry!.relative_path }]} style:padding-left="{10 + row.depth * 14}px" disabled={$model.busy}
                    aria-expanded={row.entry!.is_directory ? $model.expanded.includes(row.entry!.relative_path) : undefined} title={row.entry!.relative_path}
                    onfocus={() => { selectedEntry = row.entry; }}
                    onkeydown={explorerKey}
                    oncontextmenu={event => { event.preventDefault(); selectedEntry = row.entry; contextMenu = { entry: row.entry!, x: event.clientX, y: event.clientY }; tick().then(() => document.querySelector<HTMLButtonElement>('.explorer-menu button')?.focus()); }}
                    onclick={() => { selectedEntry = row.entry; openEntrySmart(row.entry!); }}>
                    <span class="tree-chevron">{row.entry!.is_directory ? ($model.expanded.includes(row.entry!.relative_path) ? '▾' : '▸') : ''}</span>
                    {#if row.entry!.is_directory}<span class="folder-glyph"></span>{:else}<span class="file-badge" style:--badge={fileBadge(row.entry!.name).color}>{fileBadge(row.entry!.name).text}</span>{/if}
                    <span class="file-name">{row.entry!.name}</span>
                    {#if !row.entry!.is_directory && rowDiag(row.entry!.relative_path)?.errors}
                      <span class="tree-diag err" title="Errors">{rowDiag(row.entry!.relative_path)!.errors}</span>
                    {:else if !row.entry!.is_directory && rowDiag(row.entry!.relative_path)?.warnings}
                      <span class="tree-diag warn" title="Warnings">{rowDiag(row.entry!.relative_path)!.warnings}</span>
                    {/if}
                    {#if !row.entry!.is_directory && rowGitLetter(row.entry!.relative_path)}
                      <span class={["tree-git", rowClass(row.entry!.relative_path)]} title="Git status">{rowGitLetter(row.entry!.relative_path)}</span>
                    {/if}
                  </button>
                  <button class="entry-more" aria-label="Actions for {row.entry.name}" disabled={$model.busy} onclick={event => { selectedEntry = row.entry; const rect = event.currentTarget.getBoundingClientRect(); contextMenu = { entry: row.entry!, x: rect.right, y: rect.bottom }; }}>⋯</button>
                  </div>
                {:else}
                  <button class="tree-more" onclick={() => work(() => controller.list(row.path, row.offset))}>Load more…</button>
                {/if}
              {/each}
              {#if flat.length === 0}<p class="sidebar-hint">This folder is empty.</p>{/if}
            </div>
            {#if !trusted}
              <div class="trust-card">
                <div class="trust-label"><span class="status-dot"></span>Restricted mode</div>
                <p>Editing works. Trust the folder to use ALS, Run, and terminals.</p>
                <button class="subtle-button" onclick={() => work(() => controller.trust())} disabled={$model.busy}>Review trust…</button>
              </div>
            {/if}
          {:else}
            <div class="empty-explorer"><span class="folder-glyph large"></span><strong>No folder open</strong><p>Open a project to browse and edit its files.</p><button class="subtle-button" disabled={!desktopAvailable || $model.busy} onclick={() => changeProject(() => controller.chooseWorkspace())}>Open project</button><button class="subtle-button" disabled={!desktopAvailable || $model.busy} onclick={newProject}>New project</button></div>
          {/if}
        {:else if view === 'search'}
          <div class="side-heading"><span>Search</span></div>
          <form class="search-form" onsubmit={event => { event.preventDefault(); void runSearch(); }}>
            <div class="search-box"><input bind:this={searchInput} bind:value={searchQuery} placeholder="Search text in workspace" aria-label="Search text" disabled={!$model.workspace} />
              <button type="button" class={["toggle", { on: searchCase }]} title="Match case" aria-pressed={searchCase} onclick={() => { searchCase = !searchCase; void runSearch(); }}>Aa</button></div>
            <button class="subtle-button" type="submit" disabled={!$model.workspace || searching || !searchQuery.trim()}>{searching ? 'Searching…' : 'Search'}</button>
          </form>
          <div class="search-results">
            {#if searchError}<p class="field-error" role="alert">{searchError}</p>
            {:else if searchResults}
              <p class="search-summary">{searchResults.matches.length}{searchResults.truncated ? '+' : ''} results in {grouped.length} files{searchResults.truncated ? ' (limit reached)' : ''}</p>
              {#each grouped as [path, matches]}
                <div class="result-file"><span class="file-badge" style:--badge={fileBadge(path).color}>{fileBadge(path).text}</span><span>{path}</span><span class="count">{matches.length}</span></div>
                {#each matches as match}
                  <button class="result-row" onclick={() => openMatch(match)} title="{path}:{match.line + 1}">
                    <span class="result-line">{match.line + 1}</span>
                    <span class="result-preview">{match.preview.slice(0, match.character).trimStart()}<mark>{match.preview.slice(match.character, match.character + match.length)}</mark>{match.preview.slice(match.character + match.length)}</span>
                  </button>
                {/each}
              {/each}
            {:else}<p class="sidebar-hint">{$model.workspace ? 'Press Enter to search UTF-8 files. Build folders are skipped.' : 'Open a folder to search.'}</p>{/if}
          </div>
        {:else if view === 'git'}
          <GitPanel hasWorkspace={!!$model.workspace} {trusted} busy={$model.toolBusy} git={$model.git} commits={$model.gitLog}
            onrefresh={() => tool(() => controller.gitStatus())}
            oninit={() => work(() => controller.gitInit())}
            ontrust={() => work(() => controller.trust())}
            ondiff={(path, staged) => work(() => controller.gitDiff(path, staged))}
            onstage={paths => work(() => controller.gitStage(paths))}
            onstageAll={() => work(() => controller.gitStageAll())}
            onunstage={paths => work(() => controller.gitUnstage(paths))}
            ondiscard={path => work(() => controller.gitDiscard(path))}
            oncommit={async msg => { let ok = false; await controller.perform(async () => { await controller.gitCommit(msg); ok = true; }); return ok; }}
            oncheckout={branch => work(() => controller.gitCheckout(branch))}
            oncreateBranch={async name => { let ok = false; await controller.perform(async () => { await controller.gitCreateBranch(name); ok = true; }); return ok; }}
            onpull={() => work(() => controller.gitPull())}
            onpush={() => tool(() => controller.gitPush())}
            onloadLog={() => tool(() => controller.gitLog())} />
        {:else if view === 'github'}
          <GitHubPanel hasWorkspace={!!$model.workspace} {trusted} busy={$model.toolBusy} github={$model.github}
            onrefresh={() => tool(() => controller.githubInfo())}
            ontrust={() => work(() => controller.trust())}
            oncreatePr={async (title, body, base, draft) => { let ok = false; await controller.perform(async () => { await controller.githubCreatePr(title, body, base, draft); ok = true; }, { background: true }); return ok; }} />
        {:else if view === 'packages'}
          <AdlPanel hasWorkspace={!!$model.workspace} {trusted} busy={$model.toolBusy} adl={$model.adl} output={$model.adlOutput}
            onrefresh={() => tool(() => controller.adlStatus())}
            ontrust={() => work(() => controller.trust())}
            onaction={async (cmd, pkg, ver) => { let ok = false; await controller.perform(async () => { await controller.adlAction(cmd, pkg ?? null, ver ?? null); ok = true; }); return ok; }}
            onopenGraph={() => { controller.setAdlGraphOpen(true); if (!$model.adl) work(() => controller.adlStatus()); }} />
        {:else if view === 'outline'}
          <div class="side-heading"><span>Outline</span><small>lexical</small></div>
          <div class="tree">
            {#each symbols as symbol}
              <button class="tree-row" style:padding-left="{12 + symbol.depth * 12}px" onclick={() => { if (active) { leave(); goTo(active.document_id, symbol.line); } }}>
                <span class={["symbol-kind", symbol.kind]}>{symbol.kind.slice(0, 2)}</span><span class="file-name">{symbol.name}</span><small class="symbol-line">{symbol.line + 1}</small>
              </button>
            {/each}
            {#if !symbols.length}<p class="sidebar-hint">{active ? 'No declarations found in this file.' : 'Open a file to see its outline.'}</p>{/if}
          </div>
        {:else}
          <div class="side-heading"><span>Toolchain</span><span class="count">{$model.tools.length}</span></div>
          <div class="tools-view">
            {#each $model.tools as tool}<div class="tool-row"><strong>{tool.name}</strong><small>{tool.provenance}</small><span title={tool.path}>{tool.path}</span></div>{/each}
            {#if !$model.tools.length}<p class="sidebar-hint">No Adesh tools detected. Editing works without the compiler.</p>{/if}
            <div class="tool-note"><strong>Language server</strong><span>{$model.language ? `${$model.language.name} ${$model.language.version ?? ''} · full document sync` : 'Stopped'}</span></div>
            <div class="tool-note"><strong>Run engine</strong><span>Supports <code>--interpreter</code>, <code>--njit</code>, <code>--adesh-njit</code>, <code>build -O0</code>, <code>check</code> (<code>.adesh</code> / <code>.adl</code>), <code>test</code>, <code>format</code>, and <code>adob</code>.</span></div>
            <div class="panel-pad"><button class="subtle-button" disabled={$model.busy} onclick={() => work(async () => { await controller.doctor(); })}>Run health check (adesh doctor)</button></div>
            {#if $model.doctor}
              <pre class="doctor-output">{$model.doctor.text}</pre>
            {/if}
          </div>
        {/if}
      </aside>
      <div class="splitter vertical" role="separator" aria-orientation="vertical" aria-label="Resize side panel" onpointerdown={event => drag('sidebar', event)}></div>
    {/if}

    <main class="main">
      {#if $model.error}
        <div class="error-banner" role="alert"><span>{$model.error}</span><button aria-label="Dismiss error" onclick={() => controller.clearError()}>×</button></div>
      {/if}

      {#if $model.codeGraph}
        <div class="editor-area">
          <CodeGraphView
            report={$model.codeGraph}
            onclose={() => controller.closeCodeGraph()}
            onrefresh={folder => work(async () => { await controller.analyzeFolder(folder); })}
            onopenFile={path => work(async () => { const d = await controller.openPath(path); controller.closeCodeGraph(); controller.select(d.document_id); })}
          />
        </div>
      {:else if $model.adlGraphOpen}
        {#if $model.documents.length}
          <div class="tabstrip" role="tablist" aria-label="Open files">
            {#each $model.documents as document (document.document_id)}
              <div class={["tab", { dirty: isDirty(document) }]} role="presentation">
                <button role="tab" aria-selected="false" class="tab-select" onclick={() => showTab(document.document_id)} title={document.relative_path}>
                  <span class="file-badge" style:--badge={fileBadge(document.relative_path).color}>{fileBadge(document.relative_path).text}</span>{document.relative_path.split('/').at(-1)}
                </button>
                <button class="tab-close" aria-label="Close {document.relative_path}" onclick={() => closeDocument(document)}><span class="dirty-dot"></span><span class="x">×</span></button>
              </div>
            {/each}
          </div>
        {/if}
        <div class="editor-area">
          <DepGraphView adl={$model.adl} busy={$model.busy} output={$model.adlOutput}
            onclose={() => controller.setAdlGraphOpen(false)}
            onrefresh={() => tool(() => controller.adlStatus())}
            onwhy={pkg => work(async () => { await controller.adlAction('why', pkg); })} />
        </div>
      {:else if $model.adob}
        {#if $model.documents.length}
          <div class="tabstrip" role="tablist" aria-label="Open files">
            {#each $model.documents as document (document.document_id)}
              <div class={["tab", { dirty: isDirty(document) }]} role="presentation">
                <button role="tab" aria-selected="false" class="tab-select" onclick={() => showTab(document.document_id)} title={document.relative_path}>
                  <span class="file-badge" style:--badge={fileBadge(document.relative_path).color}>{fileBadge(document.relative_path).text}</span>{document.relative_path.split('/').at(-1)}
                </button>
                <button class="tab-close" aria-label="Close {document.relative_path}" onclick={() => closeDocument(document)}><span class="dirty-dot"></span><span class="x">×</span></button>
              </div>
            {/each}
          </div>
        {/if}
        <div class="editor-area">
          <AdobView adob={$model.adob} fontSize={$model.settings.font_size} busy={$model.busy}
            onmode={mode => { const eid = $model.adob!.entryId; work(() => controller.inspectAdob(eid, mode)); }}
            onhex={(offset, length) => { const eid = $model.adob!.entryId; work(async () => { await controller.inspectAdobHex(eid, offset, length); }); }}
            onclose={() => controller.closeAdob()} />
        </div>
      {:else if $model.gitDiff}
        {#if $model.documents.length}
          <div class="tabstrip" role="tablist" aria-label="Open files">
            {#each $model.documents as document (document.document_id)}
              <div class={["tab", { dirty: isDirty(document) }]} role="presentation">
                <button role="tab" aria-selected="false" class="tab-select" onclick={() => showTab(document.document_id)} title={document.relative_path}>
                  <span class="file-badge" style:--badge={fileBadge(document.relative_path).color}>{fileBadge(document.relative_path).text}</span>{document.relative_path.split('/').at(-1)}
                </button>
                <button class="tab-close" aria-label="Close {document.relative_path}" onclick={() => closeDocument(document)}><span class="dirty-dot"></span><span class="x">×</span></button>
              </div>
            {/each}
          </div>
        {/if}
        <div class="editor-area">
          <DiffView diff={$model.gitDiff} fontSize={$model.settings.font_size} busy={$model.busy}
            onclose={() => controller.closeDiff()}
            onstage={() => { const p = $model.gitDiff!.path; work(async () => { await controller.gitStage([p]); await controller.gitDiff(p, true); }); }}
            onunstage={() => { const p = $model.gitDiff!.path; work(async () => { await controller.gitUnstage([p]); await controller.gitDiff(p, false); }); }}
            ondiscard={() => { const p = $model.gitDiff!.path; work(() => controller.gitDiscard(p)); }} />
        </div>
      {:else if active}
        <div class="tabrow">
        <div class="tabstrip" role="tablist" aria-label="Open files" {@attach strip => keepActiveTabVisible(strip, active.document_id)}>
          {#each $model.documents as document (document.document_id)}
            <div class={["tab", rowClass(document.relative_path), { active: document.document_id === active.document_id, dirty: isDirty(document) }]} role="presentation"
              onauxclick={event => { if (event.button === 1) closeDocument(document); }}>
              <button role="tab" aria-selected={document.document_id === active.document_id} class="tab-select" onclick={() => showTab(document.document_id)} title={document.relative_path}>
                <span class="file-badge" style:--badge={fileBadge(document.relative_path).color}>{fileBadge(document.relative_path).text}</span>{document.relative_path.split('/').at(-1)}
                {#if rowDiag(document.relative_path)?.errors}<span class="tab-diag err">{rowDiag(document.relative_path)!.errors}</span>
                {:else if rowDiag(document.relative_path)?.warnings}<span class="tab-diag warn">{rowDiag(document.relative_path)!.warnings}</span>{/if}
              </button>
              <button class="tab-close" aria-label="Close {document.relative_path}" onclick={() => closeDocument(document)}><span class="dirty-dot"></span><span class="x">×</span></button>
            </div>
          {/each}
        </div>
          <div class="tabstrip-actions">
            <button type="button" class={["tab-action-btn", { active: splitMode === 'trace' }]} title="Adesh Code Trace: step-by-step execution trace (Ctrl+Alt+T)" onclick={toggleTrace}>⌖ Trace</button>
            <button type="button" class={["tab-action-btn", { active: splitMode === 'memory' }]} title="Adesh Code Memory Intelligence: headers, layouts, allocations (Ctrl+Alt+M)" onclick={toggleMemory}>▦ Memory</button>
            <button type="button" class={["tab-action-btn", { active: splitMode === 'lab' }]} title="Compiler Lab: control flow and IR stages, live (Ctrl+Alt+L)" onclick={toggleLab}>⌬ Lab</button>
            <button type="button" class={["tab-action-btn", { active: splitMode === 'preview' }]} title="Open Live Preview (Markdown + Mermaid, HTML, SVG, Localhost)" onclick={() => openPreview()}>◉ Preview</button>
            <button type="button" class={["tab-action-btn", { active: splitMode === 'code' }]} title="Split Editor Right (Ctrl+\)" onclick={toggleSplitCode}>⊞ Split</button>
          </div>
        </div>
        <div class="crumbs"><span>{$model.workspace?.name}</span>{#each active.relative_path.split('/') as part}<span class="crumb-sep">›</span><span>{part}</span>{/each}</div>
        {#if active.recovery_text !== null}
          <div class="recovery-banner" role="status"><span>Unsaved recovery is available for this file. The file on disk has not changed.</span><button onclick={() => work(() => controller.recovery(active!.document_id, true))}>Restore edits</button><button onclick={() => work(() => controller.recovery(active!.document_id, false))}>Discard recovery</button></div>
        {/if}
        <div class={["editor-area", { 'is-split': splitMode !== 'none' && splitMode !== 'trace' && splitMode !== 'memory' }]}>
          <div class="editor-pane-primary">
            <Editor document={active} openIds={$model.documents.map(d => d.document_id)} settings={$model.settings} readOnly={$model.closing || $model.busy} {showMinimap}
              diagnostics={active.pending ? [] : $model.diagnostics[active.document_id] ?? []} {target} command={editorCommand}
              onchange={(id, text) => controller.edit(id, text)} onsave={save} onrun={() => run($model.runMode)}
              oncursor={(line, column, count) => { cursor = { line, column, count }; }}
              onselection={value => { selection = value; }}
              debugging={debuggingOf(active)} onbreakpoint={line => toggleBreakpoint(active!.relative_path, line)} onbreakpointedit={line => editBreakpoint(active!.relative_path, line)}
              {client} onapply={applyAction} ondefinition={goToDefinition} onrename={openRename} onstatus={message => controller.setStatus(message)}
              language={(...args) => controller.languageResult(...args)} />
            {#if adiReview && adiReviewDoc && active.document_id === adiReview.id}
              <div class="adi-review"><AdiReview path={adiReview.path} before={adiReviewDoc.text} after={adiReview.code} fontSize={$model.settings.font_size} stale={adiReviewDoc.text !== adiReview.asked}
                onapply={applyAdiReview} onclose={() => { adiReview = null; }} /></div>
            {/if}
          </div>
          {#if splitMode === 'preview'}
            <PreviewPane
              mode={previewMode}
              fileName={active.relative_path.split('/').at(-1) ?? active.relative_path}
              content={active.text}
              onmode={m => { previewMode = m; }}
              onclose={() => { splitMode = 'none'; }}
            />
          {:else if splitMode === 'lab'}
            <CompilerLab document={active} {trusted} fontSize={$model.settings.font_size} inspect={(id, stage) => controller.inspectIr(id, stage)} onclose={() => { splitMode = 'none'; }} />
          {:else if splitMode === 'trace'}
            <CodeTraceView
              document={active}
              {trusted}
              report={traceDocId === active.document_id ? traceReport : null}
              loading={traceLoading}
              error={traceError}
              stepIndex={traceStepIndex}
              maxSteps={traceMaxSteps}
              onmaxsteps={n => { traceMaxSteps = n; }}
              onrun={runTrace}
              onstep={selectTraceStep}
              onopenmemory={() => { splitMode = 'memory'; }}
              onlivedebug={() => startDebug([], true)}
              onclose={() => { splitMode = 'none'; }}
            />
          {:else if splitMode === 'memory'}
            <MemoryIntelView
              document={active}
              {trusted}
              report={traceDocId === active.document_id ? traceReport : null}
              loading={traceLoading}
              error={traceError}
              stepIndex={traceStepIndex}
              onrun={runTrace}
              onjumpstep={selectTraceStep}
              onopentrace={() => { splitMode = 'trace'; }}
              onclose={() => { splitMode = 'none'; }}
            />
          {:else if splitMode === 'code' && splitDoc}
            <div class="editor-pane-split">
              <div class="split-pane-head">
                <select aria-label="Split pane file" value={splitDoc.document_id} onchange={e => { splitDocId = (e.currentTarget as HTMLSelectElement).value; }}>
                  {#each $model.documents as d (d.document_id)}
                    <option value={d.document_id}>{d.relative_path}</option>
                  {/each}
                </select>
                <button type="button" class="icon-button" title="Close split editor (Ctrl+\)" aria-label="Close split editor" onclick={() => { splitMode = 'none'; }}>×</button>
              </div>
              <div class="split-pane-body">
                <Editor document={splitDoc} openIds={$model.documents.map(d => d.document_id)} settings={$model.settings} readOnly={$model.closing || $model.busy} showMinimap={false}
                  diagnostics={splitDoc.pending ? [] : $model.diagnostics[splitDoc.document_id] ?? []} target={null}
                  onchange={(id, text) => controller.edit(id, text)} onsave={() => work(() => controller.save(splitDoc!.document_id))} onrun={() => run($model.runMode)}
                  oncursor={() => {}}
                  debugging={debuggingOf(splitDoc)} onbreakpoint={line => toggleBreakpoint(splitDoc!.relative_path, line)} onbreakpointedit={line => editBreakpoint(splitDoc!.relative_path, line)}
                  {client} onapply={applyAction} onstatus={message => controller.setStatus(message)}
                  language={(...args) => controller.languageResult(...args)} />
              </div>
            </div>
          {/if}
        </div>
      {:else}
        <div class="welcome">
          <div class="welcome-content">
            <img class="welcome-logo" src={logo} alt="Adesh logo" width="84" height="84" />
            <h1>{$model.workspace ? $model.workspace.name : 'Adesh Studio'}</h1>
            <p class="welcome-description">{$model.workspace ? 'Pick a file from Files, or jump straight to one.' : 'A focused, local-first workspace for Adesh and the files around it.'}</p>
            <div class="welcome-actions">
              {#if !$model.workspace}<button class="primary-button" disabled={!desktopAvailable || $model.busy} onclick={() => changeProject(() => controller.chooseWorkspace())}>Open project <kbd>Ctrl O</kbd></button><button class="subtle-button" disabled={!desktopAvailable || $model.busy} onclick={newProject}>New project</button>
              {:else}<button class="primary-button" disabled={$model.busy} onclick={() => editEntry('file')}>New file <kbd>Ctrl N</kbd></button>{/if}
              <button class="subtle-button" disabled={!$model.workspace} onclick={() => openQuick()}>Go to file <kbd>Ctrl P</kbd></button>
              <button class="subtle-button" onclick={() => openQuick('>')}>All commands <kbd>Ctrl Shift P</kbd></button>
              <button class="subtle-button" disabled={!trusted} onclick={toggleTerminal}>Terminal <kbd>Ctrl `</kbd></button>
            </div>
            {#if !desktopAvailable}<p class="browser-notice">Desktop app required. This browser preview cannot open files or start tools.</p>{/if}
            {#if $model.recents.length && !$model.workspace}
              <h2 class="recent-heading">Recent</h2>
              {#each $model.recents as recent}<button class="recent-row" disabled={$model.busy} onclick={() => changeProject(() => controller.chooseWorkspace(recent.id))}><span class="folder-glyph"></span><span><strong>{recent.name}</strong><small>{displayPath(recent.root)}</small></span></button>{/each}
            {/if}
            <div class="shortcut-grid">
              {#each [['Quick open', 'Ctrl P'], ['Search workspace', 'Ctrl Shift F'], ['Go to line', 'Ctrl G'], ['Toggle side panel', 'Ctrl B'], ['Toggle bottom panel', 'Ctrl J'], ['Run file', 'F5']] as [label, keys]}<div><span>{label}</span><kbd>{keys}</kbd></div>{/each}
            </div>
          </div>
        </div>
      {/if}

      {#if panelVisible}
        <div class="splitter horizontal" role="separator" aria-orientation="horizontal" aria-label="Resize bottom panel" onpointerdown={event => drag('panel', event)}></div>
        <section class="bottom-panel" style:height="{panelHeight}px" aria-label="Bottom panel">
          <div class="panel-header">
            <div class="panel-tabs" role="tablist">
              <button role="tab" aria-selected={panelTab === 'terminal'} class={{ selected: panelTab === 'terminal' }} onclick={() => { panelTab = 'terminal'; }}>Terminal{#if $model.terminals.length}<span class="count">{$model.terminals.length}</span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'output'} class={{ selected: panelTab === 'output' }} onclick={() => { panelTab = 'output'; }}>Output{#if $model.running}<span class="status-dot connected"></span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'debug'} class={{ selected: panelTab === 'debug' }} onclick={() => { panelTab = 'debug'; }}>Debug{#if isDebugging}<span class="status-dot connected"></span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'problems'} class={{ selected: panelTab === 'problems' }} onclick={() => { panelTab = 'problems'; }}>Problems <span class={["count", { danger: errorCount > 0 }]}>{problemCount}</span></button>
              <button role="tab" aria-selected={panelTab === 'references'} class={{ selected: panelTab === 'references' }} onclick={() => { panelTab = 'references'; }}>References{#if $model.references}<span class="count">{$model.references.items.length}</span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'history'} class={{ selected: panelTab === 'history' }} onclick={() => { panelTab = 'history'; void controller.loadBuildHistory().catch(() => {}); }}>History{#if $model.buildHistory.length}<span class="count">{$model.buildHistory.length}</span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'tests'} class={{ selected: panelTab === 'tests' }} onclick={() => { panelTab = 'tests'; }}>Tests{#if $model.testReport}<span class={["count", { danger: $model.testReport.failed > 0 }]}>{$model.testReport.total}</span>{/if}</button>
              <button role="tab" aria-selected={panelTab === 'engines'} class={{ selected: panelTab === 'engines' }} onclick={() => { panelTab = 'engines'; }}>Engines</button>
              <button role="tab" aria-selected={panelTab === 'boards'} class={{ selected: panelTab === 'boards' }} onclick={() => { panelTab = 'boards'; if (!$model.boards.length) void controller.loadBoards().catch(() => {}); }}>Boards{#if $model.boards.length}<span class="count">{$model.boards.length}</span>{/if}</button>
            </div>
            {#if panelTab === 'terminal'}
              <div class="terminal-sessions">
                {#each $model.terminals as session (session.id)}
                  <button class={["session-chip", { active: session.id === $model.activeTerminalId, exited: session.exited }]} onclick={() => controller.selectTerminal(session.id)}>{@render icon('terminal')}{session.title}</button>
                {/each}
              </div>
              <button class="icon-button" title="New terminal (Ctrl+Shift+`)" aria-label="New terminal" disabled={!trusted || $model.terminals.length >= 4} onclick={() => void newTerminal()}>{@render icon('plus')}</button>
              <button class="icon-button" title="Kill terminal" aria-label="Kill terminal" disabled={!$model.activeTerminalId} onclick={() => exec('term.kill')}>{@render icon('trash')}</button>
            {:else if panelTab === 'output'}
              <span class="panel-caption">Process output from Run</span>
              <button class="panel-clear" onclick={() => controller.clearOutput()} disabled={$model.running || !$model.output}>Clear</button>
            {:else if panelTab === 'references'}
              <span class="panel-caption">{$model.references ? $model.references.label : 'Press Shift+F12 on a symbol'}</span>
            {:else if panelTab === 'history'}
              <span class="panel-caption">Recorded runs (up to 200 per workspace)</span>
              <button class="panel-clear" onclick={() => work(async () => { await controller.loadBuildHistory(); })} disabled={$model.busy || !$model.workspace}>Refresh</button>
            {:else if panelTab === 'tests'}
              <span class="panel-caption">From adesh test</span>
            {:else if panelTab === 'debug'}
              <span class="panel-caption">Runs on the interpreter</span>
            {:else if panelTab === 'engines'}
              <span class="panel-caption">Interpreter, Cranelift JIT and Adesh JIT</span>
            {:else if panelTab === 'boards'}
              <span class="panel-caption">Audited embedded target capability registry</span>
              <button class="panel-clear" onclick={() => work(async () => { await controller.loadBoards(); })} disabled={$model.busy}>Refresh</button>
            {:else}
              <span class="panel-caption">{$model.language ? 'From installed ALS' : 'ALS not connected'}</span>
            {/if}
            <button class="icon-button" title="Hide panel (Ctrl+J)" aria-label="Hide panel" onclick={() => { panelVisible = false; }}>×</button>
          </div>
          <div class="panel-body">
            <div class={["terminal-stack", { hidden: panelTab !== 'terminal' }]}>
              {#each $model.terminals as session (session.id)}
                <TerminalView {controller} id={session.id} visible={panelTab === 'terminal' && session.id === $model.activeTerminalId} fontSize={$model.settings.terminal_font_size ?? 13} theme={$model.settings.theme} fontFamily={$model.settings.font_family} fontLigatures={$model.settings.font_ligatures} cursorBlink={$model.settings.terminal_cursor_blink ?? true} />
              {/each}
              {#if !$model.terminals.length}
                <div class="output-empty"><span class="output-prompt">›_</span><div><strong>{trusted ? 'No terminal yet.' : 'Terminals need a trusted workspace.'}</strong>
                  <p>{trusted ? 'Open a shell in the workspace folder. Up to four sessions run at once.' : 'Shells run with your account permissions and can reach files outside this folder.'}</p>
                  {#if trusted}<button class="subtle-button" onclick={() => void newTerminal()}>New terminal</button>{:else if $model.workspace}<button class="subtle-button" onclick={() => work(() => controller.trust())}>Review trust…</button>{/if}</div></div>
              {/if}
            </div>
            {#if panelTab === 'output'}
              <div class="output-panel" role="log">
                {#if $model.output}<AnsiOutput text={$model.output} />{:else}<div class="output-empty"><span class="output-prompt">›_</span><div><strong>Nothing has run yet.</strong><p>Save an <code>.adesh</code> file and press F5 (or pick a mode in the top bar). <code>Ctrl+Shift+B</code> checks <code>.adesh</code> and <code>.adl</code> files; <code>Ctrl+Shift+T</code> runs tests. Use the Terminal for interactive programs.</p></div></div>{/if}
              </div>
            {:else if panelTab === 'references'}
              <div class="problems-panel">
                {#each $model.references?.items ?? [] as loc}
                  <button class="problem-row" onclick={() => openLocation(loc)}>
                    <span class="diagnostic-mark">↳</span>
                    <span class="problem-message">{loc.path}</span>
                    <span>{loc.line + 1}:{loc.character + 1}</span>
                  </button>
                {/each}
                {#if !$model.references?.items.length}<p class="no-problems">{$model.references ? 'No references found.' : 'Connect ALS and press Shift+F12 on a symbol to find references.'}</p>{/if}
              </div>
            {:else if panelTab === 'history'}
              <div class="problems-panel">
                <BuildHistoryPanel runs={$model.buildHistory} busy={$model.busy} hasWorkspace={!!$model.workspace}
                  onopen={path => work(async () => { await controller.openPath(path); })}
                  onrefresh={() => work(async () => { await controller.loadBuildHistory(); })} />
              </div>
            {:else if panelTab === 'tests'}
              <div class="problems-panel">
                <TestExplorerPanel report={$model.testReport} running={$model.running} {trusted} canRun={byId.get('run.test')?.enabled !== false}
                  onrun={runTests} onopen={name => { leave(); openTest(name); }} />
              </div>
            {:else if panelTab === 'debug'}
              <DebugPanel dbg={controller.debugger} canStart={canDebug} bind:editing={breakpointEdit} act={action => tool(async () => { await action(); })} onstart={() => startDebug()} onrestart={restartDebug} onopen={(path, line) => { leave(); openLine(path, line); }} />
            {:else if panelTab === 'engines'}
              <div class="problems-panel"><EnginesPanel comparison={$model.engines} running={$model.running} canRun={byId.get('run.engines')?.enabled !== false} oncompare={compareEngines} /></div>
            {:else if panelTab === 'boards'}
              <div class="problems-panel">
                <BoardsPanel boards={$model.boards} busy={$model.busy}
                  onrefresh={() => work(async () => { await controller.loadBoards(); })} />
              </div>
            {:else if panelTab === 'problems'}
              <div class="problems-panel">
                {#each $model.documents as document}{#each $model.diagnostics[document.document_id] ?? [] as diagnostic}
                  <button class="problem-row" onclick={() => { leave(); controller.select(document.document_id); goTo(document.document_id, diagnostic.range.start.line, diagnostic.range.start.character); }}><span class={["diagnostic-mark", { "error-mark": diagnostic.severity === 1 }]}>{diagnostic.severity === 1 ? '●' : '▲'}</span><span class="problem-message">{diagnostic.message}</span><span>{document.relative_path}:{diagnostic.range.start.line + 1}:{diagnostic.range.start.character + 1}</span></button>
                {/each}{/each}
                {#if !problemCount}<p class="no-problems">{$model.language ? 'No diagnostics reported for open documents.' : 'Start ALS in a trusted workspace to receive diagnostics.'}</p>{/if}
              </div>
            {/if}
            {#if renamePreview}
              <RenamePreviewPanel name={renamePreview.name} files={renamePreview.files} root={$model.workspace?.root ?? ''} busy={$model.busy} onclose={() => { renamePreview = null; }}
                onapply={() => { const { files } = renamePreview!; work(async () => { await controller.applyEdits(files); renamePreview = null; }); }} />
            {/if}
          </div>
        </section>
      {/if}
    </main>
    {#if adiVisible}
      <div class="splitter vertical" role="separator" aria-orientation="vertical" aria-label="Resize ADI panel" onpointerdown={event => drag('adi', event)}></div>
      <AdiPanel
        chat={controller.adi}
        settings={$model.settings}
        {trusted}
        file={active ? { path: active.relative_path, text: active.text } : null}
        {selection}
        problems={active && !active.pending ? ($model.diagnostics[active.document_id] ?? []).filter(d => (d.severity ?? 1) <= 2).map(d => `${d.range.start.line + 1}:${d.range.start.character + 1} ${d.severity === 2 ? 'warning' : 'error'}: ${d.message}`) : []}
        focusToken={adiFocusToken}
        request={adiQuickRequest}
        onrequested={() => { adiQuickRequest = null; }}
        onclose={() => { adiVisible = false; }}
        onsettings={() => { settingsTab = 'ai'; openSettings(); }}
        ontrust={() => work(() => controller.trust())}
        oninsert={insertAdiCode}
        onreview={reviewAdiCode}
        onstatus={message => controller.setStatus(message)}
      />
    {/if}
  </div>
  {/if}

  {#if !embeddedMode && ($model.settings.show_status_bar ?? true)}
  <footer class="statusbar">
    <div>
      <span class={["status-seg brand-seg", { trusted }]}>{$model.workspace ? (trusted ? 'Trusted' : 'Restricted') : 'No folder'}</span>
      {#if $model.git?.is_repo && $model.git.branch}
        <button class="status-seg" onclick={() => showView('git')} title="Source Control (Ctrl+Shift+G)">⎇ {$model.git.branch}{#if $model.git.ahead || $model.git.behind} ↑{$model.git.ahead}↓{$model.git.behind}{/if}</button>
      {/if}
      <button class="status-seg" onclick={() => showPanel('problems')} title="Problems (Ctrl+Shift+M)"><span class="error-mark">●</span> {errorCount} <span>▲</span> {problemCount - errorCount}</button>
      <span class="status-seg" aria-live="polite">{$model.toolBusy ? 'Working…' : $model.status}</span>
      {#if dirtyCount}<span class="status-seg">{dirtyCount} unsaved</span>{/if}
    </div>
    <div>
      {#if active}
        <button class="status-seg" onclick={() => openQuick(':')} title="Go to line (Ctrl+G)">Ln {cursor.line}, Col {cursor.column}{cursor.count > 1 ? ` (${cursor.count} cursors)` : ''}</button>
        <span class="status-seg">{active.has_bom ? 'UTF-8 BOM' : 'UTF-8'}</span>
        <span class="status-seg">{active.newline.toUpperCase()}</span>
        <span class="status-seg">{languageLabel(active.relative_path)}{hasLanguageServer(active.relative_path) && $model.language ? ' · ALS' : ''}</span>
      {/if}
      <button class="status-seg" onclick={() => exec('view.wrap')} title="Toggle word wrap (Alt+Z)">{$model.settings.word_wrap ? 'Wrap' : 'No wrap'}</button>
      <button class="status-seg" onclick={() => exec('view.theme')} disabled={!desktopAvailable}>{themeLabel($model.settings.theme)}</button>
      {#if chord}<span class="status-seg">Ctrl+K pressed…</span>{/if}
    </div>
  </footer>
  {/if}
</div>

{#if contextMenu}
  <div class="menu-popover explorer-menu" role="menu" tabindex="-1" aria-label="Entry actions" style:left="{Math.max(4, Math.min(contextMenu.x, window.innerWidth - 285))}px" style:top="{Math.max(4, Math.min(contextMenu.y, window.innerHeight - 210))}px" onkeydown={event => { if (event.key === 'Escape') contextMenu = null; }}>
    <div class="context-path">{contextMenu.entry.name}</div>
    <button role="menuitem" onclick={() => editEntry('file', contextMenu!.entry)}>New file here… <kbd>Ctrl N</kbd></button>
    <button role="menuitem" onclick={() => editEntry('folder', contextMenu!.entry)}>New folder here… <kbd>Ctrl Shift N</kbd></button>
    <div class="menu-separator"></div>
    <button role="menuitem" onclick={() => { const entry = contextMenu!.entry; const folder = entry.is_directory ? entry.relative_path : entry.relative_path.split('/').slice(0, -1).join('/'); contextMenu = null; work(async () => { await controller.analyzeFolder(folder); }); }}>Visualize Dependencies (2D/3D)…</button>
    <button role="menuitem" onclick={() => editEntry('rename', contextMenu!.entry)}>Rename… <kbd>F2</kbd></button>
    {#if contextMenu.entry.name.toLowerCase().endsWith('.adob')}
      <button role="menuitem" onclick={() => { const eid = contextMenu!.entry.entry_id; contextMenu = null; work(() => controller.inspectAdob(eid, 'inspect')); }}>Inspect ADOB binary…</button>
    {/if}
    <button role="menuitem" onclick={() => { const rel = contextMenu!.entry.relative_path; contextMenu = null; void copyText(rel, 'relative path'); }}>Copy relative path</button>
    <button role="menuitem" onclick={() => { const full = $model.workspace ? `${displayPath($model.workspace.root)}\\${contextMenu!.entry.relative_path.replaceAll('/', '\\')}` : contextMenu!.entry.relative_path; contextMenu = null; void copyText(full, 'full path'); }}>Copy full path</button>
    <button role="menuitem" onclick={() => askDelete(contextMenu!.entry)}>Move to Recycle Bin… <kbd>Delete</kbd></button>
  </div>
{/if}

<dialog class="studio-dialog" bind:this={renameDialog} onclose={() => { rename = null; }}>
  {#if rename}
    <h2>Rename symbol</h2>
    <form onsubmit={event => { event.preventDefault(); void submitRename(false); }}>
      <label>New name for {rename.from}<input bind:this={renameInput} bind:value={rename.to} required maxlength="240" autocomplete="off" spellcheck="false" /></label>
      {#if renameError}<p class="field-error" role="alert">{renameError}</p>{/if}
      <div class="dialog-actions"><button type="button" class="subtle-button" onclick={() => renameDialog.close()}>Cancel</button>
        <button type="button" class="subtle-button" disabled={!rename.to.trim() || rename.to.trim() === rename.from} onclick={() => void submitRename(true)}>Preview</button>
        <button class="primary-button" type="submit" disabled={!rename.to.trim() || rename.to.trim() === rename.from}>Rename</button></div>
    </form>
  {/if}
</dialog>

<dialog class="studio-dialog" bind:this={runArgsDialog}>
  <h2>Run with arguments</h2>
  <p>Arguments are passed after <code>--</code> to <code>adesh {$model.runMode === 'test' ? 'test' : 'run'}</code>. Quotes group spaces.</p>
  <form onsubmit={event => { event.preventDefault(); const args = parseProgramArgs(runArgsInput); runArgsDialog.close(); if (argsForDebug) startDebug(args); else run($model.runMode === 'check' ? 'interpreter' : $model.runMode, args); }}>
    <label>Program arguments<input bind:value={runArgsInput} placeholder='--port 8080 "hello world"' autocomplete="off" /></label>
    <div class="dialog-actions"><button type="button" class="subtle-button" onclick={() => runArgsDialog.close()}>Cancel</button><button class="primary-button" type="submit" disabled={$model.busy}>{argsForDebug ? 'Debug' : 'Run'}</button></div>
  </form>
</dialog>

<dialog class="studio-dialog" bind:this={projectDialog}>
  <h2>New project</h2><p>Create an empty project folder. Choose its parent folder in the next step. Studio will not overwrite an existing folder.</p>
  {#if $model.error}<p class="field-error" role="alert">{$model.error}</p>{/if}
  <form onsubmit={event => { event.preventDefault(); projectDialog.close(); const name = projectName; changeProject(() => controller.newWorkspace(name)); }}>
    <label>Project name<input bind:value={projectName} required maxlength="240" placeholder="my-project" autocomplete="off" /></label>
    <div class="dialog-actions"><button type="button" class="subtle-button" onclick={() => projectDialog.close()}>Cancel</button><button class="primary-button" type="submit" disabled={!projectName || $model.busy}>Choose location…</button></div>
  </form>
</dialog>

<dialog class="studio-dialog" bind:this={transitionDialog} onclose={() => { transition = null; }}>
  <h2>Before leaving this project</h2><p>Save or discard open edits and recovery first. Running tools and terminal sessions will stop when the folder changes. Cancelling a folder picker keeps the current project open.</p>
  {#if $model.error}<p class="field-error" role="alert">{$model.error}</p>{/if}
  <div class="dialog-actions">
    <button class="subtle-button" disabled={$model.busy} onclick={() => transitionDialog.close()}>Cancel</button>
    <button class="danger-button" disabled={$model.busy} onclick={() => work(async () => { await controller.resolveAll(false); const next = transition!; transitionDialog.close(); await next(); })}>Discard edits and continue</button>
    <button class="primary-button" disabled={$model.busy} onclick={() => work(async () => { await controller.resolveAll(true); const next = transition!; transitionDialog.close(); await next(); })}>Save all and continue</button>
  </div>
</dialog>

<dialog class="studio-dialog" bind:this={deleteDialog}>
  <h2>Move to Recycle Bin?</h2><p><strong>{deleteTarget?.relative_path}</strong>{deleteTarget?.is_directory ? ' and everything inside it' : ''} will move to the Windows Recycle Bin. Save or discard affected edits and resolve recovery first.</p>
  {#if $model.error}<p class="field-error" role="alert">{$model.error}</p>{/if}
  <div class="dialog-actions"><button class="subtle-button" disabled={$model.busy} onclick={() => deleteDialog.close()}>Cancel</button><button class="danger-button" disabled={$model.busy} onclick={() => work(async () => { await controller.deleteEntry(deleteTarget!.entry_id); deleteDialog.close(); deleteTarget = null; selectedEntry = null; })}>Move to Recycle Bin</button></div>
</dialog>

<dialog class="studio-dialog settings-dialog" bind:this={settingsDialog}>
  <div class="settings-header">
    <div>
      <h2>Preferences</h2>
      <p>Stored locally on this machine. No account or network connection required.</p>
    </div>
    <button type="button" class="icon-button" aria-label="Close preferences" onclick={() => settingsDialog.close()}>×</button>
  </div>
  <form class="settings-form" onsubmit={async event => {
    event.preventDefault();
    await controller.perform(async () => {
      await controller.settings({
        ...draft,
        font_size: Number(draft.font_size),
        line_height: Number(draft.line_height),
        tab_size: Number(draft.tab_size),
        auto_save_delay_ms: Number(draft.auto_save_delay_ms),
        terminal_font_size: Number(draft.terminal_font_size),
        ai_temperature: Number(draft.ai_temperature),
        ai_max_tokens: Number(draft.ai_max_tokens),
        ai_panel_width: Number(draft.ai_panel_width),
      });
      adiWidth = Number(draft.ai_panel_width) || 360;
      settingsDialog.close();
    });
  }}>
    <div class="settings-layout">
      <nav class="settings-nav" aria-label="Settings categories">
        {#each [
          ['appearance', 'Appearance', 'Theme, fonts & layout'],
          ['editor', 'Editor', 'Indentation, guides & cursor'],
          ['files', 'Files & Saving', 'Auto save & hygiene'],
          ['terminal', 'Terminal', 'Font size & cursor'],
          ['ai', 'AI & ADI', 'Provider, agents & context'],
        ] as [id, title, sub]}
          <button type="button" class={["settings-tab", { active: settingsTab === id }]} onclick={() => { settingsTab = id as SettingsTab; }}>
            <strong>{title}</strong>
            <small>{sub}</small>
          </button>
        {/each}
      </nav>
      <div class="settings-content">
        {#if settingsTab === 'appearance'}
          <section class="settings-group">
            <h3>Color Theme</h3>
            <div class="theme-swatches" role="radiogroup" aria-label="Color theme">
              {#each THEMES as t}
                <button type="button" role="radio" aria-checked={draft.theme === t.id} class={["theme-swatch", { active: draft.theme === t.id }]} onclick={() => { draft.theme = t.id; }}>
                  <span class="theme-dot" style:background={t.swatch} style:box-shadow="inset 0 0 0 2px {t.bg}"></span>
                  <span>{t.label}</span>
                </button>
              {/each}
            </div>
          </section>
          <section class="settings-group">
            <h3>Typography</h3>
            <div class="settings-grid">
              <label>Font family
                <select bind:value={draft.font_family}>
                  {#each FONTS as f}
                    <option value={f.id} style:font-family={f.css}>{f.label}</option>
                  {/each}
                </select>
                <span class="field-help">Used in Editor, Terminal, Output & Hover docs.</span>
              </label>
              <label>Font size (px)
                <input type="number" min="10" max="28" required bind:value={draft.font_size} />
                <span class="field-help">10–28 px. Ctrl+= / Ctrl+- also adjust.</span>
              </label>
              <label>Line height
                <input type="number" min="1.2" max="2.2" step="0.05" required bind:value={draft.line_height} />
                <span class="field-help">Vertical breathing room (1.2–2.2).</span>
              </label>
            </div>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.font_ligatures} />
              <span><strong>Enable font ligatures</strong><small>Combine operators like <code>-&gt;</code>, <code>=&gt;</code>, <code>!=</code>, and <code>&lt;=</code> when supported by the font.</small></span>
            </label>
            <div class="settings-preview" style:font-family={fontStack(draft.font_family)} style:font-size="{Math.min(20, Math.max(11, Number(draft.font_size) || 14))}px" style:line-height={draft.line_height} style:font-variant-ligatures={draft.font_ligatures ? 'normal' : 'none'}>
              <span class="pv-kw">fn</span> <span class="pv-fn">greet</span>(name: <span class="pv-ty">String</span>): <span class="pv-ty">Bool</span> {'{'}<br />
              &nbsp;&nbsp;<span class="pv-kw">return</span> name != <span class="pv-str">""</span> =&gt; <span class="pv-str">`"Hello, ${'{name}'}"`</span>;<br />
              {'}'}
            </div>
          </section>
          <section class="settings-group">
            <h3>Workbench Layout</h3>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.show_status_bar} />
              <span><strong>Show status bar</strong><small>Display branch, diagnostics, cursor position, encoding, and theme controls at the bottom.</small></span>
            </label>
          </section>
        {:else if settingsTab === 'editor'}
          <section class="settings-group">
            <h3>Indentation & Wrapping</h3>
            <div class="settings-grid">
              <label>Tab size
                <input type="number" min="2" max="8" required bind:value={draft.tab_size} />
                <span class="field-help">2–8 columns per indent level.</span>
              </label>
            </div>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.insert_spaces} />
              <span><strong>Insert spaces when pressing Tab</strong><small>Uncheck to indent with literal tab characters.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.word_wrap} />
              <span><strong>Wrap long lines</strong><small>Soft-wrap lines that exceed the editor viewport width (Alt+Z).</small></span>
            </label>
          </section>
          <section class="settings-group">
            <h3>Gutter & Visual Aids</h3>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.line_numbers} />
              <span><strong>Show line numbers</strong><small>Display line numbers in the left editor gutter.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.fold_gutter} />
              <span><strong>Show code folding controls</strong><small>Allow collapsing blocks and functions from the gutter.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.highlight_active_line} />
              <span><strong>Highlight active line</strong><small>Subtly accent the line and gutter number holding the cursor.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.bracket_matching} />
              <span><strong>Bracket pair matching</strong><small>Highlight matching parentheses, braces, and brackets around the cursor.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.auto_close_brackets} />
              <span><strong>Auto-close brackets & quotes</strong><small>Automatically insert matching closing delimiters while typing.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.show_whitespace} />
              <span><strong>Render whitespace characters</strong><small>Show spaces and tabs subtly inside source lines.</small></span>
            </label>
          </section>
          <section class="settings-group">
            <h3>Adesh Language</h3>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.auto_start_als} />
              <span><strong>Start the language server automatically</strong><small>Starts ALS when a trusted workspace opens.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.inlay_hints} />
              <span><strong>Show inlay hints</strong><small>Inferred types and parameter names inside the code.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.inline_diagnostics} />
              <span><strong>Show problems at the end of the line</strong><small>The first error or warning of each line, next to the code.</small></span>
            </label>
          </section>
        {:else if settingsTab === 'files'}
          <section class="settings-group">
            <h3>Auto Save</h3>
            <div class="settings-grid">
              <label>Auto Save mode
                <select bind:value={draft.auto_save}>
                  <option value="off">Off</option>
                  <option value="after_delay">After delay</option>
                  <option value="on_focus_change">On focus change</option>
                  <option value="on_window_change">On window change</option>
                </select>
                <span class="field-help">Skips files with unresolved recovery. Quick toggle: File → Auto Save.</span>
              </label>
              {#if draft.auto_save === 'after_delay'}
                <label>Auto Save delay (ms)
                  <input type="number" min="300" max="60000" step="100" required bind:value={draft.auto_save_delay_ms} />
                  <span class="field-help">300–60000 ms after your last edit.</span>
                </label>
              {/if}
            </div>
          </section>
          <section class="settings-group">
            <h3>On Manual Save</h3>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.format_on_save} />
              <span><strong>Format .adesh files on save</strong><small>Runs the Adesh formatter when saving manually in a trusted workspace.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.trim_trailing_whitespace_on_save} />
              <span><strong>Trim trailing whitespace on save</strong><small>Removes extra spaces or tabs at the end of lines when saving manually.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.insert_final_newline_on_save} />
              <span><strong>Insert final newline on save</strong><small>Ensures non-empty files end with a newline matching the file's EOL style.</small></span>
            </label>
          </section>
        {:else if settingsTab === 'terminal'}
          <section class="settings-group">
            <h3>Integrated Terminal</h3>
            <div class="settings-grid">
              <label>Terminal font size (px)
                <input type="number" min="10" max="24" required bind:value={draft.terminal_font_size} />
                <span class="field-help">10–24 px. Independent of the code editor font size.</span>
              </label>
            </div>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.terminal_cursor_blink} />
              <span><strong>Blinking cursor</strong><small>Animate the terminal cursor when the shell pane is focused.</small></span>
            </label>
            <p class="settings-note">Open or toggle the integrated shell anytime with <kbd>Ctrl</kbd> + <kbd>`</kbd> or via <strong>Terminal → New Terminal</strong>.</p>
          </section>
        {:else if settingsTab === 'ai'}
          <section class="settings-group">
            <h3>Provider &amp; model</h3>
            <p class="settings-note">Changes here take effect at once, for Studio and for <code>adesh ai</code> in the terminal.</p>
            <AdiSetup chat={controller.adi} />
          </section>
          <section class="settings-group">
            <h3>Answers &amp; panel</h3>
            <div class="settings-grid">
              <label>Specialist
                <select bind:value={draft.ai_default_agent}>
                  <option value="">General</option>
                  {#each $adi.setup?.agents ?? [{ id: draft.ai_default_agent, name: draft.ai_default_agent }].filter(a => a.id) as agent (agent.id)}<option value={agent.id}>{agent.name.replace(/^Adesh | Agent$/g, '')}</option>{/each}
                </select>
                <span class="field-help">Who answers in a new chat.</span>
              </label>
              <label>Temperature
                <input type="number" min="0" max="2" step="0.05" required bind:value={draft.ai_temperature} />
                <span class="field-help">0 is predictable, 2 is varied. Models that set their own ignore this.</span>
              </label>
              <label>Max tokens
                <input type="number" min="128" max="32768" step="128" required bind:value={draft.ai_max_tokens} />
                <span class="field-help">The longest answer, 128 – 32768 tokens.</span>
              </label>
              <label>Right panel width (px)
                <input type="number" min="280" max="640" step="10" required bind:value={draft.ai_panel_width} />
                <span class="field-help">280 – 640 px. Also drag the vertical splitter.</span>
              </label>
            </div>
          </section>
          <section class="settings-group">
            <h3>Context &amp; Custom Instructions</h3>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.ai_include_active_file} />
              <span><strong>Attach the open file by default</strong><small>Sends its text, unsaved changes included, with each question.</small></span>
            </label>
            <label class="settings-toggle">
              <input type="checkbox" bind:checked={draft.ai_include_diagnostics} />
              <span><strong>Attach its problems by default</strong><small>Sends the errors and warnings of the open file with each question.</small></span>
            </label>
            <label>Custom instructions
              <textarea rows="3" bind:value={draft.ai_custom_instructions} placeholder="Optional preferences for Adesh code style, conventions, or constraints…"></textarea>
              <span class="field-help">Sent with every question. Stored in your Studio settings.</span>
            </label>
          </section>
        {/if}
      </div>
    </div>
    <div class="settings-footer">
      <button type="button" class="subtle-button" onclick={() => { draft = { ...DEFAULT_SETTINGS }; }}>Reset defaults</button>
      <div class="dialog-actions">
        <button type="button" class="subtle-button" onclick={() => settingsDialog.close()}>Cancel</button>
        <button class="primary-button" type="submit" disabled={$model.busy}>Save preferences</button>
      </div>
    </div>
  </form>
</dialog>

<dialog class="studio-dialog" bind:this={closeDialog} onclose={() => { closeTarget = null; }}>
  {#if closeTarget}
    <h2>Keep your changes?</h2><p>{closeTarget.relative_path} has unsaved edits or unresolved recovery. They are discarded only if you choose Discard.</p>
    <div class="dialog-actions"><button class="subtle-button" onclick={() => closeDialog.close()}>Cancel</button><button class="danger-button" onclick={() => { const id = closeTarget!.document_id; work(async () => { await controller.close(id, true); closeDialog.close(); }); }}>Discard</button><button class="primary-button" onclick={() => { const id = closeTarget!.document_id; const recovered = closeTarget!.recovery_text !== null; work(async () => { if (recovered) await controller.recovery(id, true); await controller.save(id); await controller.close(id); closeDialog.close(); }); }}>{closeTarget.recovery_text !== null ? 'Restore, save and close' : 'Save and close'}</button></div>
  {/if}
</dialog>

<dialog class="studio-dialog shortcuts-dialog" bind:this={shortcutsDialog}>
  <div class="dialog-heading"><h2>Keyboard shortcuts</h2><button class="icon-button" aria-label="Close" onclick={() => shortcutsDialog.close()}>×</button></div>
  <div class="shortcut-columns">
    {#each menus as menu}
      <section><h3>{menu}</h3>{#each allCommands.filter(c => c.group === menu && c.key) as command}<div><span>{command.label}</span><kbd>{command.key}</kbd></div>{/each}</section>
    {/each}
    <section><h3>Editor</h3>
      {#each [['Multiple cursors', 'Alt+Click'], ['Indent / outdent', 'Tab / Shift+Tab'], ['Delete line', 'Ctrl+Shift+K'], ['Jump to bracket', 'Ctrl+Shift+\\'], ['Trigger completion', 'Ctrl+Space'], ['Select line', 'Ctrl+L']] as [label, key]}<div><span>{label}</span><kbd>{key}</kbd></div>{/each}
    </section>
  </div>
</dialog>

<dialog class="studio-dialog palette-dialog" bind:this={quickDialog} onclose={() => { quickOpen = false; }}>
  <input bind:this={quickInput} bind:value={quickQuery} onkeydown={quickKey} aria-label="Quick open" placeholder={$model.workspace ? 'File · > command · # symbol · : line' : '> command'} />
  <div class="command-list" role="listbox">
    {#if quickLine !== null}
      <button class="selected" onclick={() => acceptQuick()}>{active ? `Go to line ${quickLine || '…'} in ${active.relative_path}` : 'Open a file first'}</button>
    {:else if quickQuery.startsWith('>')}
      {#each quickCommands as command, index}
        <button role="option" aria-selected={index === quickIndex} class={{ selected: index === quickIndex }} disabled={command.enabled === false} onpointermove={() => { quickIndex = index; }} onclick={() => acceptQuick(index)}>
          <span><small>{command.group}:</small> {command.label}</span>{#if command.key}<kbd>{command.key}</kbd>{/if}</button>
      {/each}
      {#if !quickCommands.length}<p>No matching commands.</p>{/if}
    {:else if quickQuery.startsWith('#')}
      {#each quickSymbols as sym, index}
        <button role="option" aria-selected={index === quickIndex} class={{ selected: index === quickIndex }} onpointermove={() => { quickIndex = index; }} onclick={() => acceptQuick(index)}>
          <span class="quick-file"><span class={["symbol-kind", sym.kind]}>{sym.kind}</span>{sym.name}<small>{sym.path}:{sym.line + 1}</small></span></button>
      {/each}
      {#if !quickSymbols.length}<p>{$model.language ? 'No matching workspace symbols.' : 'Connect ALS in a trusted workspace to search symbols.'}</p>{/if}
    {:else}
      {#each quickFiles as file, index}
        <button role="option" aria-selected={index === quickIndex} class={{ selected: index === quickIndex }} onpointermove={() => { quickIndex = index; }} onclick={() => acceptQuick(index)}>
          <span class="quick-file"><span class="file-badge" style:--badge={fileBadge(file.name).color}>{fileBadge(file.name).text}</span>{file.name}<small>{file.relative_path}</small></span></button>
      {/each}
      {#if !quickFiles.length}<p>{$model.workspace ? 'No matching files. Type > for commands or : for a line.' : 'Open a folder to find files. Type > for commands.'}</p>{/if}
    {/if}
  </div>
</dialog>
