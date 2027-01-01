<script lang="ts">
  import { diagnosticLines, showDiagnosticLines } from './diagnosticLines';
  import { onMount } from 'svelte';
  import { breakpointGutter, expressionAt, showDebugging, type EditorDebugging } from './debugging';
  import { Compartment, EditorSelection, EditorState } from '@codemirror/state';
  import { EditorView, Decoration, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter,
    highlightSpecialChars, highlightWhitespace, drawSelection, dropCursor, hoverTooltip } from '@codemirror/view';
  import { defaultKeymap, history, historyKeymap, indentWithTab,
    undo, redo, selectAll, toggleComment, moveLineUp, moveLineDown, copyLineDown, copyLineUp,
    addCursorAbove, addCursorBelow, deleteLine, selectLine, insertBlankLine, simplifySelection } from '@codemirror/commands';
  import { bracketMatching, foldGutter, foldKeymap, foldCode, unfoldCode, foldAll, unfoldAll, indentOnInput, indentUnit, matchBrackets } from '@codemirror/language';
  import { searchKeymap, highlightSelectionMatches, openSearchPanel, selectNextOccurrence, selectSelectionMatches } from '@codemirror/search';
  import { autocompletion, completionKeymap, snippet, closeBrackets, closeBracketsKeymap,
    type CompletionContext, type Completion, type CompletionResult } from '@codemirror/autocomplete';
  import { setDiagnostics, nextDiagnostic, previousDiagnostic, type Diagnostic as EditorDiagnostic } from '@codemirror/lint';
  import { hasLanguageServer, languageSupport, studioHighlighting } from './languages';
  import { languageFeatures, refreshLanguage, showInlineDiagnostics, triggerCodeActions, triggerSignature, type LanguageClient } from './languageFeatures';
  import { completionType, snippetTemplate, type CodeAction } from './lsp';
  import type { LocalDocument } from '../controller';
  import type { Settings } from '../ipc/generated/Settings';
  import type { Diagnostic } from '../ipc/generated/Diagnostic';
  import { offsetAt, plainHover } from './positions';
  import { renderHoverDom } from './hoverMarkdown';
  import { isLightTheme } from '../appearance';
  import { deduplicateLines, joinLines, sortLines, toTitleCase, trimTrailingWhitespace } from './textTransforms';

  export type EditorCommandName =
    | 'insertText' | 'find' | 'replace' | 'undo' | 'redo' | 'selectAll'
    | 'fold' | 'unfold' | 'foldAll' | 'unfoldAll' | 'comment' | 'selectNext'
    | 'selectAllOccurrences' | 'addCursorAbove' | 'addCursorBelow' | 'cursorsAtLineEnds'
    | 'deleteLine' | 'selectLine' | 'insertLineAbove' | 'jumpToBracket'
    | 'moveLineUp' | 'moveLineDown' | 'copyLineDown' | 'copyLineUp'
    | 'uppercase' | 'lowercase' | 'titleCase'
    | 'sortLinesAsc' | 'sortLinesDesc' | 'trimTrailingWhitespace' | 'deduplicateLines' | 'joinLines'
    | 'nextProblem' | 'previousProblem' | 'codeActions' | 'signature';

  interface Props {
    document: LocalDocument;
    openIds: string[];
    settings: Settings;
    diagnostics: Diagnostic[];
    target: { documentId: string; line: number; character: number; token: number } | null;
    readOnly: boolean;
    showMinimap?: boolean;
    command?: { name: EditorCommandName; token: number; text?: string } | null;
    onchange: (id: string, text: string) => void;
    onsave: () => void;
    onrun: () => void;
    oncursor: (line: number, column: number, count: number) => void;
    onselection?: (selection: { text: string; from: number; to: number } | null) => void;
    language: (kind: 'hover' | 'complete', id: string, line: number, character: number, text: string) => Promise<unknown>;
    client?: LanguageClient | null;
    debugging?: EditorDebugging | null;
    onbreakpoint?: (line: number) => void;
    onbreakpointedit?: (line: number) => void;
    onapply?: (action: CodeAction) => void;
    ondefinition?: (line: number, character: number) => void;
    onrename?: () => void;
    onstatus?: (message: string) => void;
  }
  let { document: doc, openIds, settings, diagnostics, target, readOnly, showMinimap = true, command, onchange, onsave, onrun, oncursor, onselection, language,
    client = null, debugging = null, onbreakpoint, onbreakpointedit, onapply, ondefinition, onrename, onstatus }: Props = $props();
  let container: HTMLDivElement;
  let minimapEl = $state<HTMLDivElement | null>(null);
  let sliderTop = $state(0);
  let sliderHeight = $state(36);
  let draggingMinimap = false;
  let view = $state.raw<EditorView>();

  let minimapLines = $derived.by(() => {
    const raw = doc.text.split('\n');
    const maxSample = 240;
    const step = raw.length > maxSample ? raw.length / maxSample : 1;
    const count = Math.min(raw.length, maxSample);
    const errLines = new Set<number>();
    const warnLines = new Set<number>();
    for (const d of diagnostics) {
      const ln = d.range.start.line;
      if (d.severity === 1) errLines.add(ln);
      else if (d.severity === 2) warnLines.add(ln);
    }
    const items: { text: string; kind: 'err' | 'warn' | 'cmt' | 'kw' | 'code' }[] = [];
    for (let i = 0; i < count; i++) {
      const idx = Math.floor(i * step);
      const line = (raw[idx] ?? '').slice(0, 120);
      const trimmed = line.trim();
      let kind: 'err' | 'warn' | 'cmt' | 'kw' | 'code' = 'code';
      if (errLines.has(idx)) kind = 'err';
      else if (warnLines.has(idx)) kind = 'warn';
      else if (trimmed.startsWith('//') || trimmed.startsWith('/*') || trimmed.startsWith('#')) kind = 'cmt';
      else if (/^(fn|let|const|if|else|for|while|match|return|class|struct|enum|interface|import|export|async|await|pub)\b/.test(trimmed)) kind = 'kw';
      items.push({ text: line || ' ', kind });
    }
    return items;
  });

  function syncMinimap() {
    const editor = view;
    const mm = minimapEl;
    if (!editor || !mm) return;
    const scroller = editor.scrollDOM;
    const scrollH = Math.max(1, scroller.scrollHeight);
    const clientH = scroller.clientHeight;
    const mmH = Math.max(1, mm.clientHeight - 8);
    const renderedH = Math.min(mmH, Math.max(16, minimapLines.length * 4));
    if (scrollH <= clientH) {
      sliderHeight = renderedH;
      sliderTop = 4;
      return;
    }
    const ratio = clientH / scrollH;
    sliderHeight = Math.max(16, Math.round(renderedH * ratio));
    const maxScroll = scrollH - clientH;
    const pct = Math.min(1, Math.max(0, scroller.scrollTop / maxScroll));
    sliderTop = 4 + Math.round(pct * Math.max(0, renderedH - sliderHeight));
  }

  function jumpMinimap(clientY: number) {
    const editor = view;
    const mm = minimapEl;
    if (!editor || !mm) return;
    const rect = mm.getBoundingClientRect();
    const mmH = Math.max(1, rect.height - 8);
    const renderedH = Math.min(mmH, Math.max(16, minimapLines.length * 4));
    const usable = Math.max(1, renderedH - sliderHeight);
    const targetTop = Math.min(usable, Math.max(0, clientY - rect.top - 4 - sliderHeight / 2));
    const pct = targetTop / usable;
    const scroller = editor.scrollDOM;
    const maxScroll = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
    scroller.scrollTop = pct * maxScroll;
    syncMinimap();
  }

  function handleMinimapWheel(event: WheelEvent) {
    const editor = view;
    if (!editor) return;
    event.preventDefault();
    editor.scrollDOM.scrollTop += event.deltaY;
    editor.scrollDOM.scrollLeft += event.deltaX;
    syncMinimap();
  }
  const states = new Map<string, EditorState>();
  let active = '';
  let updating = false;
  const appearance = new Compartment();
  const wrapping = new Compartment();
  const editable = new Compartment();
  const coloring = new Compartment();
  const syntax = new Compartment();
  const indentation = new Compartment();
  const gutterConf = new Compartment();
  const activeLineConf = new Compartment();
  const bracketsConf = new Compartment();
  const closeBracketsConf = new Compartment();
  const foldConf = new Compartment();
  const whitespaceConf = new Compartment();
  function indentExtensions() {
    const size = settings.tab_size ?? 4;
    const unit = (settings.insert_spaces ?? true) ? ' '.repeat(size) : '\t';
    return [EditorState.tabSize.of(size), indentUnit.of(unit)];
  }

  function themeExtension() {
    return EditorView.theme({
      '.cm-content': { lineHeight: String(settings.line_height ?? 1.55) },
      '.cm-gutter': { lineHeight: String(settings.line_height ?? 1.55) },
    }, { dark: !isLightTheme(settings.theme) });
  }

  async function complete(context: CompletionContext): Promise<CompletionResult | null> {
    if (!hasLanguageServer(doc.relative_path)) return null;
    const word = context.matchBefore(/\w*/);
    if (!word) return null;
    const trigger = word.from > 0 ? context.state.sliceDoc(word.from - 1, word.from) : '';
    if (!context.explicit && word.from === word.to && !'.:@'.includes(trigger || ' ')) return null;
    const text = context.state.doc.toString();
    const line = context.state.doc.lineAt(context.pos);
    let response: unknown;
    try { response = await language('complete', active, line.number - 1, context.pos - line.from, text); }
    catch { return null; }
    const items = Array.isArray(response) ? response : (response as { items?: unknown[] } | null)?.items;
    if (!Array.isArray(items)) return null;
    const options: Completion[] = [];
    for (const raw of items.slice(0, 1000)) {
      if (!raw || typeof raw !== 'object') continue;
      const item = raw as { label?: unknown; kind?: unknown; detail?: unknown; documentation?: unknown; sortText?: unknown; insertText?: unknown; insertTextFormat?: number; textEdit?: { newText?: unknown; range?: { start: { line: number; character: number }; end: { line: number; character: number } } }; additionalTextEdits?: unknown };
      if (typeof item.label !== 'string') continue;
      const replacement = item.textEdit?.newText ?? item.insertText ?? item.label;
      if (typeof replacement !== 'string') continue;
      const range = item.textEdit?.range;
      const from = range ? offsetAt(text, range.start.line, range.start.character) : word.from;
      const to = range ? offsetAt(text, range.end.line, range.end.character) : context.pos;
      if (from === null || to === null || from > to) continue;
      const extra: { from: number; to: number; insert: string }[] = [];
      const additional = Array.isArray(item.additionalTextEdits) ? item.additionalTextEdits as { newText: string; range: { start: { line: number; character: number }; end: { line: number; character: number } } }[] : [];
      for (const edit of additional) {
        const start = offsetAt(text, edit.range.start.line, edit.range.start.character), end = offsetAt(text, edit.range.end.line, edit.range.end.character);
        // An import above the cursor keeps its position while the word is being typed.
        if (start !== null && end !== null && start <= end && end <= from) extra.push({ from: start, to: end, insert: edit.newText });
      }
      // Without its import the completion would insert code that does not compile.
      if (extra.length !== additional.length) continue;
      const documentation = plainHover(item.documentation).slice(0, 8192);
      options.push({
        label: item.label,
        type: completionType(item.kind),
        detail: typeof item.detail === 'string' ? item.detail : undefined,
        sortText: typeof item.sortText === 'string' ? item.sortText : undefined,
        info: documentation ? () => renderHoverDom(documentation) : undefined,
        apply(editor, completion, defaultFrom, defaultTo) {
          let start = range ? from : defaultFrom, end = range ? Math.max(to, defaultTo) : defaultTo;
          if (extra.length) {
            const changes = editor.state.changes(extra);
            editor.dispatch({ changes });
            start = changes.mapPos(start, 1); end = changes.mapPos(end, 1);
          }
          if (item.insertTextFormat === 2) snippet(snippetTemplate(replacement))(editor, completion, start, end);
          else editor.dispatch({ changes: { from: start, to: end, insert: replacement }, selection: { anchor: start + replacement.length }, userEvent: 'input.complete' });
        },
      });
    }
    return { from: word.from, options, validFor: /^\w*$/ };
  }

  const hover = hoverTooltip(async (editor, pos) => {
    if (!hasLanguageServer(doc.relative_path)) return null;
    const text = editor.state.doc.toString();
    const line = editor.state.doc.lineAt(pos);
    const name = debugging?.evaluate ? expressionAt(line.text, pos - line.from) : null;
    const [value, content] = await Promise.all([
      name ? debugging!.evaluate!(name.expression).catch(() => null) : null,
      language('hover', active, line.number - 1, pos - line.from, text).then(data => plainHover((data as { contents?: unknown } | null)?.contents).slice(0, 8192), () => ''),
    ]);
    if ((!value && !content) || editor.state.doc.toString() !== text) return null;
    return { pos, above: true, create() {
      const dom = document.createElement('div');
      if (value) {
        const shown = dom.appendChild(document.createElement('div'));
        shown.className = 'cm-debug-value';
        shown.textContent = `${name!.expression} = ${value.value}`;
      }
      if (content) dom.append(renderHoverDom(content));
      return { dom };
    } };
  }, { hoverTime: 450 });

  function createState(text: string) {
    const documentId = doc.document_id;
    return EditorState.create({ doc: text, extensions: [
      hasLanguageServer(doc.relative_path) ? languageFeatures({
        documentId,
        client: () => client,
        inlayHints: () => settings.inlay_hints ?? true,
        inlineDiagnostics: () => settings.inline_diagnostics ?? true,
        onapply: action => onapply?.(action),
        ondefinition: (line, character) => ondefinition?.(line, character),
        onstatus: message => onstatus?.(message),
      }) : [],
      onbreakpoint && doc.relative_path.endsWith('.adesh') ? breakpointGutter({ toggle: line => onbreakpoint(line), edit: line => onbreakpointedit?.(line) }) : [],
      gutterConf.of((settings.line_numbers ?? true) ? lineNumbers() : []),
      activeLineConf.of((settings.highlight_active_line ?? true) ? [highlightActiveLine(), highlightActiveLineGutter()] : []),
      highlightSpecialChars(),
      whitespaceConf.of((settings.show_whitespace ?? false) ? highlightWhitespace() : []),
      history(),
      foldConf.of((settings.fold_gutter ?? true) ? foldGutter() : []),
      drawSelection(), dropCursor(), indentOnInput(),
      bracketsConf.of((settings.bracket_matching ?? true) ? bracketMatching() : []),
      closeBracketsConf.of((settings.auto_close_brackets ?? true) ? closeBrackets() : []),
      highlightSelectionMatches(),
      syntax.of(languageSupport(doc.relative_path)), coloring.of(studioHighlighting(settings.theme)), hover,
      EditorState.allowMultipleSelections.of(true),
      EditorView.clickAddsSelectionRange.of(event => event.altKey),
      autocompletion({ ...(hasLanguageServer(doc.relative_path) ? { override: [complete] } : {}), maxRenderedOptions: 80 }),
      keymap.of([
        { key: 'Mod-s', run: () => { onsave(); return true; } },
        { key: 'Mod-Enter', run: () => { onrun(); return true; } },
        { key: 'Mod-Alt-ArrowUp', run: addCursorAbove },
        { key: 'Mod-Alt-ArrowDown', run: addCursorBelow },
        { key: 'Mod-Shift-l', run: selectSelectionMatches },
        { key: 'Shift-Alt-i', run: editor => addCursorsToLineEnds(editor) },
        { key: 'Mod-Shift-k', run: deleteLine },
        { key: 'Mod-l', run: selectLine },
        { key: 'Mod-Shift-Enter', run: insertBlankLine },
        { key: 'Mod-Shift-\\', run: editor => jumpToMatchingBracket(editor) },
        { key: 'Escape', run: simplifySelection },
        { key: 'F8', run: nextDiagnostic, shift: previousDiagnostic },
        { key: 'F2', run: () => { if (!onrename || !hasLanguageServer(doc.relative_path)) return false; onrename(); return true; } },
        indentWithTab, ...closeBracketsKeymap, ...defaultKeymap.filter(k => k.key !== 'Alt-ArrowLeft' && k.key !== 'Alt-ArrowRight'), ...historyKeymap, ...searchKeymap.filter(k => k.key !== 'Mod-g'), ...foldKeymap, ...completionKeymap,
      ]),
      wrapping.of(settings.word_wrap ? EditorView.lineWrapping : []),
      indentation.of(indentExtensions()),
      appearance.of(themeExtension()),
      diagnosticLines,
      editable.of(EditorState.readOnly.of(readOnly)),
      EditorView.contentAttributes.of({ 'aria-label': 'Source editor', 'aria-describedby': 'editor-help', spellcheck: 'false' }),
      EditorView.updateListener.of(update => {
        if (update.docChanged && !updating) onchange(active, update.state.doc.toString());
        if (update.docChanged || update.geometryChanged) requestAnimationFrame(syncMinimap);
        if (update.docChanged || update.selectionSet) {
          const pos = update.state.selection.main.head;
          const line = update.state.doc.lineAt(pos);
          oncursor(line.number, pos - line.from + 1, update.state.selection.ranges.length);
          reportSelection(update.state);
        }
      }),
    ] });
  }

  onMount(() => {
    active = doc.document_id;
    const editor = new EditorView({ state: createState(doc.text), parent: container });
    view = editor;
    editor.focus();
    const onScroll = () => syncMinimap();
    editor.scrollDOM.addEventListener('scroll', onScroll, { passive: true });
    const ro = new ResizeObserver(syncMinimap);
    ro.observe(editor.scrollDOM);
    requestAnimationFrame(syncMinimap);
    return () => {
      editor.scrollDOM.removeEventListener('scroll', onScroll);
      ro.disconnect();
      editor.destroy();
      states.clear();
    };
  });

  $effect(() => {
    const editor = view;
    if (!editor) return;
    const document = doc;
    updating = true;
    try {
      if (active !== document.document_id) {
        states.set(active, editor.state);
        active = document.document_id;
        editor.setState(states.get(active) ?? createState(document.text));
        editor.focus();
        const { selection, doc: text } = editor.state, line = text.lineAt(selection.main.head);
        oncursor(line.number, selection.main.head - line.from + 1, selection.ranges.length);
        reportSelection(editor.state);
      }
      const old = editor.state.doc.toString(), text = document.text;
      if (old !== text) {
        // Replace only the part that differs: the cursor, folds and scroll position stay where they are.
        let from = 0, end = old.length, to = text.length;
        while (from < end && from < to && old[from] === text[from]) from++;
        while (end > from && to > from && old[end - 1] === text[to - 1]) { end--; to--; }
        editor.dispatch({ changes: { from, to: end, insert: text.slice(from, to) } });
      }
    } finally { updating = false; }
  });

  $effect(() => {
    if (!view) return;
    view.dispatch({ effects: [
      editable.reconfigure(EditorState.readOnly.of(readOnly)),
      wrapping.reconfigure(settings.word_wrap ? EditorView.lineWrapping : []),
      indentation.reconfigure(indentExtensions()),
      gutterConf.reconfigure((settings.line_numbers ?? true) ? lineNumbers() : []),
      activeLineConf.reconfigure((settings.highlight_active_line ?? true) ? [highlightActiveLine(), highlightActiveLineGutter()] : []),
      bracketsConf.reconfigure((settings.bracket_matching ?? true) ? bracketMatching() : []),
      closeBracketsConf.reconfigure((settings.auto_close_brackets ?? true) ? closeBrackets() : []),
      foldConf.reconfigure((settings.fold_gutter ?? true) ? foldGutter() : []),
      whitespaceConf.reconfigure((settings.show_whitespace ?? false) ? highlightWhitespace() : []),
      appearance.reconfigure(themeExtension()),
      coloring.reconfigure(studioHighlighting(settings.theme)),
      syntax.reconfigure(languageSupport(doc.relative_path)),
    ] });
  });

  $effect(() => {
    if (!view) return;
    const text = doc.text;
    const marks: EditorDiagnostic[] = [];
    for (const diagnostic of diagnostics) {
      const from = offsetAt(text, diagnostic.range.start.line, diagnostic.range.start.character);
      const to = offsetAt(text, diagnostic.range.end.line, diagnostic.range.end.character);
      if (from === null || to === null || from > to) continue;
      marks.push({ from, to, message: diagnostic.message,
        severity: diagnostic.severity === 1 ? 'error' : diagnostic.severity === 2 ? 'warning' : 'info' });
    }
    view.dispatch(setDiagnostics(view.state, marks));
    if (hasLanguageServer(doc.relative_path)) showInlineDiagnostics(view, diagnostics);
    view.dispatch(showDiagnosticLines(view.state, diagnostics));
  });

  $effect(() => { void doc; if (view && debugging && doc.relative_path.endsWith('.adesh')) showDebugging(view, debugging); });

  $effect(() => {
    // Read the inputs here: the extension reads them later, outside this effect.
    void client; void settings.inlay_hints;
    if (view && hasLanguageServer(doc.relative_path)) view.dispatch({ effects: refreshLanguage.of(null) });
  });

  $effect(() => {
    for (const id of states.keys()) if (!openIds.includes(id)) states.delete(id);
  });

  let reached = 0;
  $effect(() => {
    // Typing changes the document too: without the token it would pull the cursor back here.
    if (!view || !target || target.token === reached || target.documentId !== doc.document_id) return;
    reached = target.token;
    const offset = offsetAt(doc.text, target.line, target.character);
    if (offset !== null) { view.dispatch({ selection: { anchor: offset }, effects: EditorView.scrollIntoView(offset, { yMargin: 90 }) }); view.focus(); }
  });

  $effect(() => {
    if (!view || !command) return;
    switch (command.name) {
      case 'insertText': if (!readOnly && command.text) view.dispatch(view.state.replaceSelection(command.text)); break;
      case 'find':
      case 'replace': openSearchPanel(view); break;
      case 'undo': undo(view); break;
      case 'redo': redo(view); break;
      case 'selectAll': selectAll(view); break;
      case 'fold': foldCode(view); break;
      case 'unfold': unfoldCode(view); break;
      case 'foldAll': foldAll(view); break;
      case 'unfoldAll': unfoldAll(view); break;
      case 'comment': toggleComment(view); break;
      case 'selectNext': selectNextOccurrence(view); break;
      case 'selectAllOccurrences': selectSelectionMatches(view); break;
      case 'addCursorAbove': addCursorAbove(view); break;
      case 'addCursorBelow': addCursorBelow(view); break;
      case 'cursorsAtLineEnds': addCursorsToLineEnds(view); break;
      case 'deleteLine': deleteLine(view); break;
      case 'selectLine': selectLine(view); break;
      case 'insertLineAbove': insertBlankLine(view); break;
      case 'jumpToBracket': jumpToMatchingBracket(view); break;
      case 'moveLineUp': moveLineUp(view); break;
      case 'moveLineDown': moveLineDown(view); break;
      case 'copyLineDown': copyLineDown(view); break;
      case 'copyLineUp': copyLineUp(view); break;
      case 'uppercase': applySelectionTransform(view, t => t.toUpperCase()); break;
      case 'lowercase': applySelectionTransform(view, t => t.toLowerCase()); break;
      case 'titleCase': applySelectionTransform(view, toTitleCase); break;
      case 'sortLinesAsc': applyTransform(view, t => sortLines(t, 'asc')); break;
      case 'sortLinesDesc': applyTransform(view, t => sortLines(t, 'desc')); break;
      case 'trimTrailingWhitespace': applyTransform(view, trimTrailingWhitespace, true); break;
      case 'deduplicateLines': applyTransform(view, deduplicateLines); break;
      case 'joinLines': applyTransform(view, joinLines); break;
      case 'nextProblem': nextDiagnostic(view); break;
      case 'previousProblem': previousDiagnostic(view); break;
      case 'codeActions': triggerCodeActions(view); return;
      case 'signature': triggerSignature(view); break;
    }
    view.focus();
  });

  function reportSelection(state: EditorState) {
    const { from, to, empty } = state.selection.main;
    onselection?.(empty ? null : { text: state.doc.sliceString(from, to), from: state.doc.lineAt(from).number, to: state.doc.lineAt(to).number });
  }

  function applyTransform(editor: EditorView, fn: (input: string) => string, wholeDocIfEmpty = false) {
    if (readOnly) return;
    const sel = editor.state.selection.main;
    const useDoc = sel.empty && wholeDocIfEmpty;
    const from = useDoc ? 0 : editor.state.doc.lineAt(sel.from).from;
    const to = useDoc ? editor.state.doc.length : editor.state.doc.lineAt(sel.to).to;
    const before = editor.state.doc.sliceString(from, to);
    const after = fn(before);
    if (after !== before) {
      editor.dispatch({ changes: { from, to, insert: after } });
    }
  }

  function applySelectionTransform(editor: EditorView, fn: (input: string) => string) {
    if (readOnly) return;
    const changes = editor.state.changeByRange(range => {
      if (range.empty) return { range };
      const before = editor.state.sliceDoc(range.from, range.to);
      const after = fn(before);
      return {
        changes: { from: range.from, to: range.to, insert: after },
        range: EditorSelection.range(range.from, range.from + after.length),
      };
    });
    editor.dispatch(changes);
  }

  function addCursorsToLineEnds(editor: EditorView): boolean {
    const { doc, selection } = editor.state;
    const ranges = [];
    for (const range of selection.ranges) {
      const startLine = doc.lineAt(range.from).number;
      const endLine = doc.lineAt(range.to).number;
      for (let ln = startLine; ln <= endLine; ln++) {
        ranges.push(EditorSelection.cursor(doc.line(ln).to));
      }
    }
    if (!ranges.length) return false;
    editor.dispatch({ selection: EditorSelection.create(ranges, ranges.length - 1) });
    return true;
  }

  function jumpToMatchingBracket(editor: EditorView): boolean {
    const pos = editor.state.selection.main.head;
    const match = matchBrackets(editor.state, pos, 1) ?? matchBrackets(editor.state, pos, -1);
    if (!match?.end) return false;
    editor.dispatch({ selection: EditorSelection.cursor(match.end.from), scrollIntoView: true });
    return true;
  }
</script>

<div class="editor-shell">
  <div class="editor-host" bind:this={container} style:font-size="{settings.font_size}px"></div>
  {#if showMinimap}
    <div
      class="editor-minimap"
      bind:this={minimapEl}
      aria-hidden="true"
      onwheel={handleMinimapWheel}
      onpointerdown={e => { draggingMinimap = true; (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId); jumpMinimap(e.clientY); }}
      onpointermove={e => { if (draggingMinimap) jumpMinimap(e.clientY); }}
      onpointerup={() => { draggingMinimap = false; }}
      onpointercancel={() => { draggingMinimap = false; }}
    >
      <div class="minimap-content">
        {#each minimapLines as line}
          <div class={["minimap-text-line", line.kind]}>{line.text}</div>
        {/each}
      </div>
      <div class="minimap-slider" style:top="{sliderTop}px" style:height="{sliderHeight}px"></div>
    </div>
  {/if}
</div>
<span class="sr-only" id="editor-help">Source editor. Control S saves. Control Enter runs a saved file. Control F finds text. Alt Click adds a cursor. Tab moves focus when completion is closed.</span>
