import { describe, expect, it } from 'vitest';
import { parseCodeActions, summarizeWorkspaceEdit } from './workspaceEditPreview';

describe('workspaceEditPreview', () => {
  it('summarizes changes and documentChanges safely without mutating disk', () => {
    const byChanges = summarizeWorkspaceEdit({
      changes: {
        'file:///project/main.adesh': [{}, {}],
        'file:///project/lib.adesh': [{}],
      },
    });
    expect(byChanges.totalEdits).toBe(3);
    expect(byChanges.files).toHaveLength(2);

    const byDocChanges = summarizeWorkspaceEdit({
      documentChanges: [
        { textDocument: { uri: 'file:///project/a.adesh', version: 1 }, edits: [{}, {}] },
      ],
    });
    expect(byDocChanges.totalEdits).toBe(2);
    expect(byDocChanges.files[0].uri).toBe('file:///project/a.adesh');

    expect(summarizeWorkspaceEdit(null)).toEqual({ totalEdits: 0, files: [] });
  });

  it('extracts reviewable code action titles and ignores malformed items', () => {
    const actions = parseCodeActions([
      { title: 'Extract variable', kind: 'refactor.extract' },
      { title: '   ' },
      null,
      { title: 'Remove unused import' },
    ]);
    expect(actions).toEqual([
      { title: 'Extract variable', kind: 'refactor.extract' },
      { title: 'Remove unused import', kind: null },
    ]);
    expect(parseCodeActions({})).toEqual([]);
  });
});
