import { StateEffect, StateField, type EditorState } from '@codemirror/state';
import { Decoration, EditorView, type DecorationSet } from '@codemirror/view';
import type { Diagnostic } from '../ipc/generated/Diagnostic';

const setLines = StateEffect.define<DecorationSet>();
const ERROR = Decoration.line({ class: 'cm-diag-error-line' });
const WARNING = Decoration.line({ class: 'cm-diag-warn-line' });

/**
 * Tints the lines that have an error or a warning. The tints move with the
 * text: fixed positions would point past the end once lines are deleted, which
 * stops the editor from drawing.
 */
export const diagnosticLines = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(lines, tr) {
    for (const effect of tr.effects) if (effect.is(setLines)) return effect.value;
    return lines.map(tr.changes);
  },
  provide: field => EditorView.decorations.from(field),
});

export function showDiagnosticLines(state: EditorState, items: readonly Diagnostic[]) {
  const worst = new Map<number, number>();
  for (const { range, severity } of items) {
    const line = range.start.line + 1, level = severity ?? 3;
    if (line > state.doc.lines || level > 2) continue;
    worst.set(line, Math.min(level, worst.get(line) ?? level));
  }
  return state.update({
    effects: setLines.of(Decoration.set([...worst].map(([line, level]) => (level === 1 ? ERROR : WARNING).range(state.doc.line(line).from)), true)),
  });
}
