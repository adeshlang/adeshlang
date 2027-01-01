import { Facet, StateEffect, StateField, Prec, type EditorState, type Extension, type Range, type StateEffectType } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, WidgetType, keymap, showTooltip, type DecorationSet, type Tooltip, type ViewUpdate } from '@codemirror/view';
import { foldService, matchBrackets } from '@codemirror/language';
import { LineIndex, applicableCodeActions, decodeSemanticTokens, parseFolding, parseHighlights, parseInlayHints, parseSignature,
  type CodeAction, type LspRange, type SignatureInfo } from './lsp';
import { renderHoverDom } from './hoverMarkdown';
import type { Diagnostic } from '../ipc/generated/Diagnostic';

/** Language server queries for one workspace. A query answers null when it cannot be served. */
export interface LanguageClient {
  /** Server capabilities, or null while no server is connected. */
  readonly capabilities: unknown;
  semanticTokens(id: string): Promise<unknown>;
  inlayHints(id: string, startLine: number, endLine: number): Promise<unknown>;
  foldingRanges(id: string): Promise<unknown>;
  documentHighlight(id: string, line: number, character: number): Promise<unknown>;
  signature(id: string, line: number, character: number): Promise<unknown>;
  codeActions(id: string, range: LspRange): Promise<unknown>;
}

export interface LanguageFeatureOptions {
  readonly documentId: string;
  readonly client: () => LanguageClient | null;
  readonly inlayHints: () => boolean;
  readonly inlineDiagnostics: () => boolean;
  readonly onapply: (action: CodeAction) => void;
  readonly ondefinition: (line: number, character: number) => void;
  readonly onstatus: (message: string) => void;
}

const SETTLE_MS = 350;
const CURSOR_MS = 160;

const options = Facet.define<LanguageFeatureOptions, LanguageFeatureOptions | null>({ combine: values => values[0] ?? null });
/** Asks for everything again: the server connected, stopped, or a setting changed. */
export const refreshLanguage = StateEffect.define<null>();

function decorations(effect: StateEffectType<DecorationSet>): StateField<DecorationSet> {
  return StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(value, tr) {
      for (const e of tr.effects) if (e.is(effect)) return e.value;
      return tr.docChanged ? value.map(tr.changes) : value;
    },
    provide: field => EditorView.decorations.from(field),
  });
}

const setTokens = StateEffect.define<DecorationSet>();
const setHints = StateEffect.define<DecorationSet>();
const setOccurrences = StateEffect.define<DecorationSet>();
const setInline = StateEffect.define<DecorationSet>();
const fields = [setTokens, setHints, setOccurrences, setInline].map(decorations);

// --- Semantic tokens ------------------------------------------------------

/** The modifiers that say something the token's type does not. */
const shownModifiers = new Set(['moved', 'borrowed', 'unsafe', 'deprecated', 'mutable']);

function tokenDecorations(state: EditorState, raw: unknown, capabilities: unknown): DecorationSet {
  const index = new LineIndex(state.doc.toString());
  const marks: Range<Decoration>[] = [];
  for (const token of decodeSemanticTokens(raw, capabilities)) {
    // The lexer colours these well already, and a comment token can cross lines.
    if (token.type === 'comment' || token.type === 'string' || token.type === 'operator') continue;
    const from = index.offset(token), to = index.offset({ line: token.line, character: token.character + token.length });
    if (from === null || to === null) continue;
    const names = [`tok-${token.type}`, ...token.modifiers.filter(m => shownModifiers.has(m)).map(m => `tok-mod-${m}`)];
    marks.push(Decoration.mark({ class: names.join(' ') }).range(from, to));
  }
  return Decoration.set(marks, true);
}

// --- Inlay hints and inline diagnostics -----------------------------------

class TextWidget extends WidgetType {
  constructor(readonly text: string, readonly className: string) { super(); }
  eq(other: TextWidget) { return other.text === this.text && other.className === this.className; }
  toDOM() {
    const span = document.createElement('span');
    span.className = this.className;
    span.textContent = this.text;
    // The editor text is what a screen reader should read; diagnostics are in the Problems panel.
    span.setAttribute('aria-hidden', 'true');
    return span;
  }
}

function hintDecorations(state: EditorState, raw: unknown): DecorationSet {
  const index = new LineIndex(state.doc.toString());
  return Decoration.set(parseInlayHints(raw).flatMap(hint => {
    const at = index.offset(hint.position);
    if (at === null) return [];
    const spacing = `${hint.before ? ' pad-left' : ''}${hint.after ? ' pad-right' : ''}`;
    return [Decoration.widget({ widget: new TextWidget(hint.label, `cm-inlay cm-inlay-${hint.kind}${spacing}`), side: hint.kind === 'parameter' ? -1 : 1 }).range(at)];
  }), true);
}

export function inlineDiagnostics(state: EditorState, items: readonly Diagnostic[]): DecorationSet {
  const byLine = new Map<number, { item: Diagnostic; count: number }>();
  for (const item of items) {
    const line = item.range.start.line + 1;
    if (line < 1 || line > state.doc.lines || (item.severity ?? 3) > 2) continue;
    const known = byLine.get(line);
    const worse = !known || (item.severity ?? 3) < (known.item.severity ?? 3);
    byLine.set(line, { item: worse ? item : known.item, count: (known?.count ?? 0) + 1 });
  }
  return Decoration.set([...byLine].map(([line, { item, count }]) => {
    const message = item.message.split('\n')[0].trim();
    const text = `${message.length > 140 ? `${message.slice(0, 139)}…` : message}${count > 1 ? `  (+${count - 1})` : ''}`;
    return Decoration.widget({ widget: new TextWidget(text, `cm-inline-diagnostic ${item.severity === 1 ? 'error' : 'warning'}`), side: 2 }).range(state.doc.line(line).to);
  }), true);
}

export function showInlineDiagnostics(view: EditorView, items: readonly Diagnostic[]) {
  const shown = view.state.facet(options)?.inlineDiagnostics() ? inlineDiagnostics(view.state, items) : Decoration.none;
  view.dispatch({ effects: setInline.of(shown) });
}

// --- Folding --------------------------------------------------------------

const setFolds = StateEffect.define<ReadonlyMap<number, number>>();
/** Server folds as offsets: start of the first line to start of the last line. */
const folds = StateField.define<ReadonlyMap<number, number>>({
  create: () => new Map(),
  update(value, tr) {
    for (const e of tr.effects) if (e.is(setFolds)) return e.value;
    if (!tr.docChanged || !value.size) return value;
    return new Map([...value].map(([from, to]) => [tr.changes.mapPos(from), tr.changes.mapPos(to)]));
  },
});

function foldTo(state: EditorState, lineStart: number, lastLine: number) {
  const first = state.doc.lineAt(lineStart), last = state.doc.line(lastLine);
  // Leave a closing bracket visible: `fn main() {…}`.
  const closer = /^\s*[}\])]/.exec(last.text);
  const to = closer ? last.from + closer[0].length - 1 : last.to;
  return last.number > first.number && to > first.to ? { from: first.to, to } : null;
}

/** Folds a line that ends in an opening bracket. Works with no language server. */
export function bracketFold(state: EditorState, lineStart: number) {
  const line = state.doc.lineAt(lineStart);
  const open = /[{[(]\s*(?:\/\/.*)?$/.exec(line.text);
  if (!open) return null;
  const match = matchBrackets(state, line.from + open.index, 1, { maxScanDistance: 200_000 });
  return match?.matched && match.end ? foldTo(state, lineStart, state.doc.lineAt(match.end.from).number) : null;
}

const folding: Extension = [folds, foldService.of((state, lineStart) => {
  const to = state.field(folds).get(lineStart);
  return (to !== undefined && foldTo(state, lineStart, state.doc.lineAt(to).number)) || bracketFold(state, lineStart);
})];

// --- Signature help and code actions (tooltips at the cursor) --------------

const setSignature = StateEffect.define<SignatureInfo | null>();
const signatureField = StateField.define<{ info: SignatureInfo; tooltip: Tooltip } | null>({
  create: () => null,
  update(value, tr) {
    for (const e of tr.effects) if (e.is(setSignature)) return e.value && { info: e.value, tooltip: signatureTooltip(tr.state.selection.main.head, e.value) };
    return value && tr.docChanged ? { info: value.info, tooltip: { ...value.tooltip, pos: tr.changes.mapPos(value.tooltip.pos) } } : value;
  },
  provide: field => showTooltip.from(field, value => value?.tooltip ?? null),
});

function signatureTooltip(pos: number, info: SignatureInfo): Tooltip {
  return { pos, above: true, create() {
    const dom = document.createElement('div');
    dom.className = 'cm-signature';
    const label = dom.appendChild(document.createElement('code'));
    const [from, to] = info.active ?? [0, 0];
    label.append(info.label.slice(0, from));
    if (to > from) label.appendChild(document.createElement('strong')).textContent = info.label.slice(from, to);
    label.append(info.label.slice(to));
    if (info.count > 1) dom.appendChild(document.createElement('small')).textContent = `${info.index + 1} of ${info.count}`;
    if (info.documentation) dom.appendChild(renderHoverDom(info.documentation.slice(0, 2000)));
    return { dom };
  } };
}

const setActions = StateEffect.define<readonly CodeAction[] | null>();
const actionsField = StateField.define<Tooltip | null>({
  create: () => null,
  update(value, tr) {
    for (const e of tr.effects) if (e.is(setActions)) return e.value && actionsTooltip(tr.state.selection.main.head, e.value);
    // The listed edits were computed for the old text.
    return tr.docChanged ? null : value;
  },
  provide: field => showTooltip.from(field),
});

function actionsTooltip(pos: number, actions: readonly CodeAction[]): Tooltip {
  return { pos, above: false, strictSide: false, create(view) {
    const dom = document.createElement('div');
    dom.className = 'cm-code-actions';
    dom.setAttribute('role', 'menu');
    dom.setAttribute('aria-label', 'Code actions');
    const close = () => { view.dispatch({ effects: setActions.of(null) }); view.focus(); };
    for (const action of actions) {
      const button = dom.appendChild(document.createElement('button'));
      button.type = 'button';
      button.setAttribute('role', 'menuitem');
      button.textContent = action.title;
      button.onclick = () => { close(); view.state.facet(options)?.onapply(action); };
    }
    dom.onkeydown = event => {
      const buttons = [...dom.querySelectorAll('button')];
      const step = event.key === 'ArrowDown' ? 1 : event.key === 'ArrowUp' ? -1 : 0;
      if (step) buttons[(buttons.indexOf(document.activeElement as HTMLButtonElement) + step + buttons.length) % buttons.length].focus();
      else if (event.key === 'Escape') close();
      else return;
      event.preventDefault();
      event.stopPropagation();
    };
    dom.addEventListener('focusout', event => { if (event.relatedTarget && !dom.contains(event.relatedTarget as Node)) view.dispatch({ effects: setActions.of(null) }); });
    return { dom, mount: () => dom.querySelector('button')?.focus() };
  } };
}

// --- Synchronisation ------------------------------------------------------

const positionOf = (state: EditorState, offset: number) => {
  const line = state.doc.lineAt(offset);
  return { line: line.number - 1, character: offset - line.from };
};

class LanguageSync {
  private settle: ReturnType<typeof setTimeout> | undefined;
  private cursor: ReturnType<typeof setTimeout> | undefined;
  private closed = false;

  constructor(private readonly view: EditorView) { this.scheduleDocument(0); this.scheduleCursor(); }

  update(update: ViewUpdate) {
    const refresh = update.transactions.some(tr => tr.effects.some(e => e.is(refreshLanguage)));
    if (update.docChanged || refresh) this.scheduleDocument(refresh ? 0 : SETTLE_MS);
    if (update.docChanged || update.selectionSet || refresh) this.scheduleCursor();
    const typed = update.transactions.some(tr => tr.isUserEvent('input') && tr.docChanged);
    const head = update.state.selection.main.head;
    const open = update.state.field(signatureField);
    if (typed && /[(,]/.test(update.state.sliceDoc(head - 1, head + 1)) || open && (update.docChanged || update.selectionSet)) {
      queueMicrotask(() => void this.signature());
    }
  }

  destroy() { this.closed = true; clearTimeout(this.settle); clearTimeout(this.cursor); }

  /** Runs a query, then drops the answer if the document or the editor moved on. */
  private async ask(query: (client: LanguageClient, id: string) => Promise<unknown>, apply: (raw: unknown, client: LanguageClient) => void) {
    const config = this.view.state.facet(options), client = config?.client();
    if (this.closed || !config || !client?.capabilities) return false;
    const doc = this.view.state.doc;
    let raw: unknown = null;
    try { raw = await query(client, config.documentId); } catch { return false; /* stale version, timeout or a stopped server */ }
    if (this.closed || this.view.state.doc !== doc) return false;
    apply(raw, client);
    return true;
  }

  private scheduleDocument(delay: number) {
    clearTimeout(this.settle);
    this.settle = setTimeout(() => {
      const { view } = this, config = view.state.facet(options);
      if (!config?.client()?.capabilities) {
        view.dispatch({ effects: [setTokens.of(Decoration.none), setHints.of(Decoration.none), setFolds.of(new Map())] });
        return;
      }
      void this.ask((c, id) => c.semanticTokens(id), (raw, c) => view.dispatch({ effects: setTokens.of(tokenDecorations(view.state, raw, c.capabilities)) }));
      void this.ask((c, id) => c.foldingRanges(id), raw => {
        const starts = [...parseFolding(raw)].filter(([, end]) => end < view.state.doc.lines);
        view.dispatch({ effects: setFolds.of(new Map(starts.map(([start, end]) => [view.state.doc.line(start + 1).from, view.state.doc.line(end + 1).from]))) });
      });
      if (config.inlayHints()) void this.ask((c, id) => c.inlayHints(id, 0, view.state.doc.lines), raw => view.dispatch({ effects: setHints.of(hintDecorations(view.state, raw)) }));
      else view.dispatch({ effects: setHints.of(Decoration.none) });
    }, delay);
  }

  private scheduleCursor() {
    clearTimeout(this.cursor);
    this.cursor = setTimeout(() => {
      const { view } = this, selection = view.state.selection.main;
      const clear = () => view.dispatch({ effects: setOccurrences.of(Decoration.none) });
      if (!selection.empty || !/\w/.test(view.state.sliceDoc(Math.max(0, selection.head - 1), selection.head + 1))) { clear(); return; }
      const at = positionOf(view.state, selection.head);
      void this.ask((c, id) => c.documentHighlight(id, at.line, at.character), raw => {
        if (view.state.selection.main.head !== selection.head) return;
        const index = new LineIndex(view.state.doc.toString());
        view.dispatch({ effects: setOccurrences.of(Decoration.set(parseHighlights(raw).flatMap(item => {
          const from = index.offset(item.range.start), to = index.offset(item.range.end);
          return from !== null && to !== null && to > from ? [Decoration.mark({ class: item.write ? 'cm-occurrence write' : 'cm-occurrence' }).range(from, to)] : [];
        }), true)) });
      }).then(answered => { if (!answered && !this.closed) clear(); });
    }, CURSOR_MS);
  }

  async signature(explicit = false) {
    const head = this.view.state.selection.main.head, at = positionOf(this.view.state, head);
    await this.ask((c, id) => c.signature(id, at.line, at.character), raw => {
      if (this.view.state.selection.main.head !== head) return;
      const info = parseSignature(raw);
      if (info || this.view.state.field(signatureField)) this.view.dispatch({ effects: setSignature.of(info) });
      if (!info && explicit) this.view.state.facet(options)?.onstatus('No signature help at the cursor');
    });
  }

  async codeActions() {
    const { from, to } = this.view.state.selection.main;
    const range = { start: positionOf(this.view.state, from), end: positionOf(this.view.state, to) };
    const config = this.view.state.facet(options);
    if (!config?.client()?.capabilities) { config?.onstatus('Start the language server to use code actions'); return; }
    await this.ask((c, id) => c.codeActions(id, range), raw => {
      const actions = applicableCodeActions(raw);
      if (!actions.length) config.onstatus('No code actions at the cursor');
      this.view.dispatch({ effects: setActions.of(actions.length ? actions : null) });
    });
  }
}

const sync = ViewPlugin.fromClass(LanguageSync);

export function triggerSignature(view: EditorView) { void view.plugin(sync)?.signature(true); return true; }
export function triggerCodeActions(view: EditorView) { void view.plugin(sync)?.codeActions(); return true; }

export function languageFeatures(config: LanguageFeatureOptions): Extension {
  return [
    options.of(config), fields, folding, signatureField, actionsField, sync,
    Prec.high(keymap.of([
      { key: 'Mod-.', run: triggerCodeActions },
      { key: 'Mod-Shift-Space', run: triggerSignature },
      { key: 'Escape', run: view => {
        if (!view.state.field(signatureField) && !view.state.field(actionsField)) return false;
        view.dispatch({ effects: [setSignature.of(null), setActions.of(null)] });
        return true;
      } },
    ])),
    EditorView.domEventHandlers({
      mousedown(event, view) {
        if (event.button !== 0 || !(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return false;
        const offset = view.posAtCoords({ x: event.clientX, y: event.clientY });
        if (offset === null || !config.client()?.capabilities) return false;
        event.preventDefault();
        view.dispatch({ selection: { anchor: offset } });
        const at = positionOf(view.state, offset);
        config.ondefinition(at.line, at.character);
        return true;
      },
    }),
  ];
}
