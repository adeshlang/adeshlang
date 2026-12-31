<script lang="ts">
  import { onMount } from 'svelte';
  import { Compartment, EditorState } from '@codemirror/state';
  import { EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter,
    highlightSpecialChars, drawSelection, dropCursor, hoverTooltip } from '@codemirror/view';
  import { defaultKeymap, history, historyKeymap, indentWithTab,
    undo, redo, selectAll, toggleComment, moveLineUp, moveLineDown, copyLineDown, copyLineUp } from '@codemirror/commands';
  import { bracketMatching, foldGutter, foldKeymap, foldCode, unfoldCode, foldAll, unfoldAll, indentOnInput, indentUnit } from '@codemirror/language';
  import { searchKeymap, highlightSelectionMatches, openSearchPanel, selectNextOccurrence } from '@codemirror/search';
  import { autocompletion, completionKeymap, closeBrackets, closeBracketsKeymap,
    type CompletionContext, type Completion, type CompletionResult } from '@codemirror/autocomplete';
  import { setDiagnostics, type Diagnostic as EditorDiagnostic } from '@codemirror/lint';
  import { languageId, languageSupport, studioHighlighting } from './languages';
  import type { LocalDocument } from '../controller';
  import type { Settings } from '../ipc/generated/Settings';
  import type { Diagnostic } from '../ipc/generated/Diagnostic';
  import { offsetAt, plainHover } from './positions';
  import { renderHoverDom } from './hoverMarkdown';
  import { isLightTheme } from '../appearance';
  import { deduplicateLines, joinLines, sortLines, trimTrailingWhitespace } from './textTransforms';

  export type EditorCommandName =
    | 'find' | 'replace' | 'undo' | 'redo' | 'selectAll'
    | 'fold' | 'unfold' | 'foldAll' | 'unfoldAll' | 'comment' | 'selectNext'
    | 'moveLineUp' | 'moveLineDown' | 'copyLineDown' | 'copyLineUp'
    | 'sortLinesAsc' | 'sortLinesDesc' | 'trimTrailingWhitespace' | 'deduplicateLines' | 'joinLines';

  interface Props {
    document: LocalDocument;
    openIds: string[];
    settings: Settings;
    diagnostics: Diagnostic[];
    target: { documentId: string; line: number; character: number; token: number } | null;
    readOnly: boolean;
    command?: { name: EditorCommandName; token: number } | null;
    onchange: (id: string, text: string) => void;
    onsave: () => void;
    onrun: () => void;
    oncursor: (line: number, column: number) => void;
    language: (kind: 'hover' | 'complete', id: string, line: number, character: number, text: string) => Promise<unknown>;
  }
  let { document: doc, openIds, settings, diagnostics, target, command, readOnly, onchange, onsave, onrun, oncursor, language }: Props = $props();
  let container: HTMLDivElement;
  let view = $state.raw<EditorView>();
  const states = new Map<string, EditorState>();
  let active = '';
  let updating = false;
  const appearance = new Compartment();
  const wrapping = new Compartment();
  const editable = new Compartment();
  const coloring = new Compartment();
  const syntax = new Compartment();
  const indentation = new Compartment();

  async function complete(context: CompletionContext): Promise<CompletionResult | null> {
    if (languageId(doc.relative_path) !== 'adesh') return null;
    const word = context.matchBefore(/\w*/);
    if (!word || (!context.explicit && word.from === word.to)) return null;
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
      const item = raw as { label?: unknown; detail?: unknown; insertText?: unknown; insertTextFormat?: number; textEdit?: { newText?: unknown; range?: { start: { line: number; character: number }; end: { line: number; character: number } } }; additionalTextEdits?: unknown[] };
      if (typeof item.label !== 'string' || item.insertTextFormat === 2 || item.additionalTextEdits?.length) continue;
      const replacement = item.textEdit?.newText ?? item.insertText ?? item.label;
      if (typeof replacement !== 'string') continue;
      const range = item.textEdit?.range;
      const from = range ? offsetAt(text, range.start.line, range.start.character) : word.from;
      const to = range ? offsetAt(text, range.end.line, range.end.character) : context.pos;
      if (from === null || to === null || from > to) continue;
      options.push({
        label: item.label,
        detail: typeof item.detail === 'string' ? item.detail : undefined,
        apply(editor, _completion, defaultFrom, defaultTo) {
          editor.dispatch({ changes: { from: range ? from : defaultFrom, to: range ? to : defaultTo, insert: replacement },
            selection: { anchor: (range ? from : defaultFrom) + replacement.length } });
        },
      });
    }
    return { from: word.from, options, validFor: /^\w*$/ };
  }

  const hover = hoverTooltip(async (editor, pos) => {
    if (languageId(doc.relative_path) !== 'adesh') return null;
    const text = editor.state.doc.toString();
    const line = editor.state.doc.lineAt(pos);
    try {
      const data = await language('hover', active, line.number - 1, pos - line.from, text) as { contents?: unknown } | null;
      const content = plainHover(data?.contents).slice(0, 8192);
      if (!content || editor.state.doc.toString() !== text) return null;
      return { pos, above: true, create() {
        return { dom: renderHoverDom(content) };
      } };
    } catch { return null; }
  }, { hoverTime: 450 });

  function createState(text: string) {
    return EditorState.create({ doc: text, extensions: [
      lineNumbers(), highlightActiveLineGutter(), highlightSpecialChars(), history(),
      foldGutter(), drawSelection(), dropCursor(), indentOnInput(), bracketMatching(),
      closeBrackets(), highlightActiveLine(), highlightSelectionMatches(),
      syntax.of(languageSupport(doc.relative_path)), coloring.of(studioHighlighting(settings.theme)), hover,
      EditorState.allowMultipleSelections.of(true),
      EditorView.clickAddsSelectionRange.of(event => event.altKey),
      autocompletion({ ...(languageId(doc.relative_path) === 'adesh' ? { override: [complete] } : {}), maxRenderedOptions: 80 }),
      keymap.of([
        { key: 'Mod-s', run: () => { onsave(); return true; } },
        { key: 'Mod-Enter', run: () => { onrun(); return true; } },
        indentWithTab, ...closeBracketsKeymap, ...defaultKeymap, ...historyKeymap, ...searchKeymap, ...foldKeymap, ...completionKeymap,
      ]),
      wrapping.of(settings.word_wrap ? EditorView.lineWrapping : []),
      indentation.of([EditorState.tabSize.of(settings.tab_size ?? 4), indentUnit.of(' '.repeat(settings.tab_size ?? 4))]),
      appearance.of(EditorView.theme({}, { dark: !isLightTheme(settings.theme) })),
      editable.of(EditorState.readOnly.of(readOnly)),
      EditorView.contentAttributes.of({ 'aria-label': 'Source editor', 'aria-describedby': 'editor-help', spellcheck: 'false' }),
      EditorView.updateListener.of(update => {
        if (update.docChanged && !updating) onchange(active, update.state.doc.toString());
        if (update.docChanged || update.selectionSet) {
          const pos = update.state.selection.main.head;
          const line = update.state.doc.lineAt(pos);
          oncursor(line.number, pos - line.from + 1);
        }
      }),
    ] });
  }

  onMount(() => {
    active = doc.document_id;
    const editor = new EditorView({ state: createState(doc.text), parent: container });
    view = editor;
    editor.focus();
    return () => { editor.destroy(); states.clear(); };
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
      }
      if (editor.state.doc.toString() !== document.text) editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: document.text } });
    } finally { updating = false; }
  });

  $effect(() => {
    if (!view) return;
    view.dispatch({ effects: [
      editable.reconfigure(EditorState.readOnly.of(readOnly)),
      wrapping.reconfigure(settings.word_wrap ? EditorView.lineWrapping : []),
      indentation.reconfigure([EditorState.tabSize.of(settings.tab_size ?? 4), indentUnit.of(' '.repeat(settings.tab_size ?? 4))]),
      appearance.reconfigure(EditorView.theme({}, { dark: !isLightTheme(settings.theme) })),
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
  });

  $effect(() => {
    for (const id of states.keys()) if (!openIds.includes(id)) states.delete(id);
  });

  $effect(() => {
    if (!view || !target || target.documentId !== doc.document_id) return;
    const offset = offsetAt(doc.text, target.line, target.character);
    if (offset !== null) { view.dispatch({ selection: { anchor: offset }, scrollIntoView: true }); view.focus(); }
  });

  $effect(() => {
    if (!view || !command) return;
    switch (command.name) {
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
      case 'moveLineUp': moveLineUp(view); break;
      case 'moveLineDown': moveLineDown(view); break;
      case 'copyLineDown': copyLineDown(view); break;
      case 'copyLineUp': copyLineUp(view); break;
      case 'sortLinesAsc': applyTransform(view, t => sortLines(t, 'asc')); break;
      case 'sortLinesDesc': applyTransform(view, t => sortLines(t, 'desc')); break;
      case 'trimTrailingWhitespace': applyTransform(view, trimTrailingWhitespace, true); break;
      case 'deduplicateLines': applyTransform(view, deduplicateLines); break;
      case 'joinLines': applyTransform(view, joinLines); break;
    }
    view.focus();
  });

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
</script>

<div class="editor-host" bind:this={container} style:font-size="{settings.font_size}px"></div>
<span class="sr-only" id="editor-help">Source editor. Control S saves. Control Enter runs a saved file. Control F finds text. Alt Click adds a cursor. Tab moves focus when completion is closed.</span>
