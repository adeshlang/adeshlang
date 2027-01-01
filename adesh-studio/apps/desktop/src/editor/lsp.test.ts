import { describe, expect, it } from 'vitest';
import { EditorState } from '@codemirror/state';
import { snippet } from '@codemirror/autocomplete';
import { LineIndex, applicableCodeActions, applyTextEdits, decodeSemanticTokens, parseFolding, parseInlayHints, parseSignature, snippetTemplate, workspaceEdits } from './lsp';

const at = (line: number, character: number, endLine = line, end = character) => ({ start: { line, character }, end: { line: endLine, character: end } });
const capabilities = { semanticTokensProvider: { legend: { tokenTypes: ['type', 'function', 'movedVariable'], tokenModifiers: ['declaration', 'readonly', 'moved'] } } };

describe('semantic tokens', () => {
  it('decodes relative positions and modifier bits', () => {
    expect(decodeSemanticTokens({ data: [1, 2, 3, 1, 1, 0, 5, 4, 2, 6, 2, 0, 1, 0, 0] }, capabilities)).toEqual([
      { line: 1, character: 2, length: 3, type: 'function', modifiers: ['declaration'] },
      { line: 1, character: 7, length: 4, type: 'movedVariable', modifiers: ['readonly', 'moved'] },
      { line: 3, character: 0, length: 1, type: 'type', modifiers: [] },
    ]);
  });
  it('keeps positions when a type is unknown and stops at a corrupt delta', () => {
    const tokens = decodeSemanticTokens({ data: [0, 1, 1, 99, 0, 0, 4, 2, 0, 0, -1, 0, 1, 0, 0, 0, 0, 1, 0, 0] }, capabilities);
    expect(tokens).toEqual([{ line: 0, character: 5, length: 2, type: 'type', modifiers: [] }]);
    expect(decodeSemanticTokens(null, capabilities)).toEqual([]);
    expect(decodeSemanticTokens({ data: [0, 0, 1, 0, 0] }, {})).toEqual([]);
  });
});

describe('edits', () => {
  it('applies unordered edits, and insertions at one point in order', () => {
    expect(applyTextEdits('let a = 1;\nprint(a);\n', [
      { range: at(1, 6, 1, 7), newText: 'total' }, { range: at(0, 4, 0, 5), newText: 'total' },
      { range: at(0, 0), newText: '// one\n' }, { range: at(0, 0), newText: '// two\n' },
    ])).toBe('// one\n// two\nlet total = 1;\nprint(total);\n');
  });
  it('refuses overlapping and out-of-range edits instead of damaging the file', () => {
    expect(() => applyTextEdits('abcdef', [{ range: at(0, 0, 0, 4), newText: '' }, { range: at(0, 2, 0, 5), newText: '' }])).toThrow('overlapping');
    expect(() => applyTextEdits('abc', [{ range: at(0, 0, 4, 0), newText: '' }])).toThrow('does not match');
  });
  it('reads both workspace edit forms and refuses file operations', () => {
    const edits = [{ range: at(0, 0), newText: 'x\r\n' }];
    const expected = [{ uri: 'file:///a', edits: [{ range: at(0, 0), newText: 'x\n' }] }];
    expect(workspaceEdits({ changes: { 'file:///a': edits, 'file:///b': [] } })).toEqual(expected);
    expect(workspaceEdits({ documentChanges: [{ textDocument: { uri: 'file:///a', version: 1 }, edits }] })).toEqual(expected);
    expect(() => workspaceEdits({ documentChanges: [{ kind: 'delete', uri: 'file:///a' }] })).toThrow('does not apply yet');
    expect(() => workspaceEdits({ changes: { 'file:///a': [{ newText: 'x' }] } })).toThrow('malformed');
  });
  it('offers only code actions that can be applied in full, preferred first', () => {
    const edit = { changes: { 'file:///a': [{ range: at(0, 0), newText: 'x' }] } };
    expect(applicableCodeActions([
      { title: 'Extract', kind: 'refactor.extract', edit }, { title: 'Server side', command: { command: 'x' }, edit },
      { title: 'No edit' }, { title: 'Fix', kind: 'quickfix', edit }, { title: 'Best', isPreferred: true, edit },
    ]).map(a => a.title)).toEqual(['Best', 'Fix', 'Extract']);
  });
});

it('indexes positions in UTF-16 units and rejects columns past the line', () => {
  const index = new LineIndex('a😀b\nc');
  expect(index.offset({ line: 0, character: 3 })).toBe(3);
  expect(index.offset({ line: 1, character: 1 })).toBe(6);
  expect(index.offset({ line: 0, character: 5 })).toBeNull();
  expect(index.offset({ line: 2, character: 0 })).toBeNull();
});

it('reads inlay hints with text or parts', () => {
  expect(parseInlayHints([{ position: { line: 0, character: 5 }, label: ': int', kind: 1 }, { position: { line: 1, character: 2 }, label: [{ value: 'na' }, { value: 'me:' }], kind: 2, paddingRight: true }, { label: 'x' }])).toEqual([
    { position: { line: 0, character: 5 }, label: ': int', kind: 'type', before: false, after: false },
    { position: { line: 1, character: 2 }, label: 'name:', kind: 'parameter', before: false, after: true },
  ]);
});

it('keeps the widest fold for a line and drops single lines', () => {
  expect([...parseFolding([{ startLine: 1, endLine: 3 }, { startLine: 1, endLine: 8 }, { startLine: 4, endLine: 4 }])]).toEqual([[1, 8]]);
});

it('locates the active parameter inside the parameter list', () => {
  const help = (active: number) => parseSignature({ signatures: [{ label: 'fn a(a: int, b: int)', parameters: [{ label: 'a: int' }, { label: 'b: int', documentation: 'second' }] }], activeParameter: active });
  expect(help(0)?.active).toEqual([5, 11]);
  expect(help(1)).toMatchObject({ active: [13, 19], documentation: 'second' });
  expect(help(7)?.active).toBeNull();
  expect(parseSignature({ signatures: [] })).toBeNull();
});

describe('snippets', () => {
  const insert = (source: string) => {
    let state = EditorState.create();
    snippet(snippetTemplate(source))({ state, dispatch: tr => { state = tr.state; } }, null, 0, 0);
    return { text: state.doc.toString(), selected: state.sliceDoc(state.selection.main.from, state.selection.main.to), head: state.selection.main.head };
  };
  it('keeps literal braces and selects the first field', () => {
    expect(insert('fn ${1:name}($2) {\n\t$0\n}')).toMatchObject({ text: 'fn name() {\n  \n}', selected: 'name' });
  });
  it('puts the cursor at the final tab stop when it is the only one', () => {
    expect(insert('print($0);')).toEqual({ text: 'print();', selected: '', head: 6 });
  });
  it('handles choices, nested defaults, variables and escapes', () => {
    expect(insert('${1|int,string|} = ${2:f(${3:x})}').text).toBe('int = f(x)');
    expect(insert('\\$5 \\} ${TM_FILENAME:main} $').text).toBe('$5 } main $');
  });
});
