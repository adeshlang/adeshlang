import { EditorState } from '@codemirror/state';
import { expect, it } from 'vitest';
import type { Diagnostic } from '../ipc/generated/Diagnostic';
import { diagnosticLines, showDiagnosticLines } from './diagnosticLines';

const at = (line: number, severity: number): Diagnostic => ({ range: { start: { line, character: 0 }, end: { line, character: 1 } }, severity, message: '' });
const shown = (state: EditorState) => {
  const out: string[] = [];
  state.field(diagnosticLines).between(0, state.doc.length, (from, _to, value) => { out.push(`${state.doc.lineAt(from).number}:${value.spec.class}`); });
  return out;
};

it('tints each line by its worst problem and leaves hints alone', () => {
  const state = EditorState.create({ doc: 'a\nb\nc', extensions: diagnosticLines });
  expect(shown(showDiagnosticLines(state, [at(2, 2), at(0, 2), at(0, 1), at(1, 4), at(9, 1)]).state)).toEqual(['1:cm-diag-error-line', '3:cm-diag-warn-line']);
});

it('keeps every tint inside the text when lines are deleted', () => {
  let state = EditorState.create({ doc: 'first\nsecond\nthird\nfourth', extensions: diagnosticLines });
  state = showDiagnosticLines(state, [at(1, 1), at(3, 1)]).state;
  state = state.update({ changes: { from: 0, to: 6 } }).state;
  expect(shown(state)).toContain('3:cm-diag-error-line');
  state = state.update({ changes: { from: 0, to: state.doc.length, insert: 'x' } }).state;
  state.field(diagnosticLines).between(0, 1e9, from => { expect(from).toBeLessThanOrEqual(state.doc.length); });
});
