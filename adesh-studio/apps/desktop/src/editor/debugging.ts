import { RangeSet, StateEffect, StateField, type Extension } from '@codemirror/state';
import { Decoration, EditorView, GutterMarker, gutter, type DecorationSet } from '@codemirror/view';
import { isPlain, type Breakpoint } from '../debug/breakpoints';
import type { DebugVariable } from '../ipc/generated/DebugVariable';

/** What the editor shows of the debugger for its file. Lines count from 1. */
export interface EditorDebugging {
  readonly points: readonly Breakpoint[];
  /** The line of the selected call. `isTop` is false for a caller. */
  readonly current: { readonly line: number; readonly isTop: boolean } | null;
  /** Null for an expression without a value here. */
  readonly evaluate: ((expression: string) => Promise<DebugVariable>) | null;
}

class Mark extends GutterMarker {
  constructor(readonly look: string, readonly title: string) { super(); }
  eq(other: Mark) { return other.look === this.look && other.title === this.title; }
  toDOM() {
    const mark = document.createElement('span');
    mark.className = `cm-breakpoint ${this.look}`;
    mark.title = this.title;
    return mark;
  }
}

/** The look of a breakpoint and what to say about it. */
export function describe(point: Breakpoint): { look: string; title: string } {
  const notes = [point.condition && `if ${point.condition}`, point.hit_count && `hits: ${point.hit_count}`, point.log_message && `logs: ${point.log_message}`].filter(Boolean);
  const refused = point.placed && !point.placed.verified;
  const look = [point.log_message ? 'log' : isPlain(point) ? 'plain' : 'condition', !point.enabled && 'disabled', refused && 'refused'].filter(Boolean).join(' ');
  const state = !point.enabled ? 'Disabled breakpoint' : point.log_message ? 'Log point' : 'Breakpoint';
  const placed = refused ? point.placed!.message ?? 'The program cannot stop here.' : point.placed && point.placed.line !== point.line ? `Stops at line ${point.placed.line}.` : '';
  return { look, title: [[state, ...notes].join(', '), placed].filter(Boolean).join('. ') };
}

const show = StateEffect.define<{ marks: RangeSet<GutterMarker>; line: DecorationSet }>();
const shown = StateField.define<{ marks: RangeSet<GutterMarker>; line: DecorationSet }>({
  create: () => ({ marks: RangeSet.empty, line: Decoration.none }),
  update(value, tr) {
    for (const effect of tr.effects) if (effect.is(show)) return effect.value;
    return tr.docChanged ? { marks: value.marks.map(tr.changes), line: value.line.map(tr.changes) } : value;
  },
  provide: field => EditorView.decorations.from(field, value => value.line),
});

export function breakpointGutter(on: { toggle: (line: number) => void; edit: (line: number) => void }): Extension {
  const lineAt = (view: EditorView, from: number) => view.state.doc.lineAt(from).number;
  return [shown, gutter({
    class: 'cm-breakpoints',
    markers: view => view.state.field(shown).marks,
    initialSpacer: () => new Mark('spacer', ''),
    domEventHandlers: {
      mousedown(view, line, event) {
        if ((event as MouseEvent).button !== 0) return false;
        on.toggle(lineAt(view, line.from));
        return true;
      },
      contextmenu(view, line, event) { event.preventDefault(); on.edit(lineAt(view, line.from)); return true; },
    },
  })];
}

export function showDebugging(view: EditorView, { points, current }: EditorDebugging) {
  const { doc } = view.state;
  const marks = points.filter(point => point.line <= doc.lines).map(point => {
    const { look, title } = describe(point);
    return new Mark(look, title).range(doc.line(point.line).from);
  });
  const line = current && current.line >= 1 && current.line <= doc.lines
    ? Decoration.set([Decoration.line({ class: current.isTop ? 'cm-debug-line' : 'cm-debug-caller-line' }).range(doc.line(current.line).from)])
    : Decoration.none;
  view.dispatch({ effects: show.of({ marks: RangeSet.of(marks, true), line }) });
}

/** The name at `column` with what it is a part of: `user.address` for `address` in `user.address.city`. */
export function expressionAt(text: string, column: number): { from: number; to: number; expression: string } | null {
  for (const match of text.matchAll(/[\p{L}_][\p{L}\p{N}_]*(?:\.[\p{L}_][\p{L}\p{N}_]*)*/gu)) {
    const from = match.index, end = from + match[0].length;
    if (column < from || column > end) continue;
    const rest = match[0].slice(column - from).indexOf('.');
    const to = rest < 0 ? end : column + rest;
    return { from, to, expression: text.slice(from, to) };
  }
  return null;
}
