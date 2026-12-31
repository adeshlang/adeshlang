export interface EditFilePreview {
  readonly uri: string;
  readonly editCount: number;
}

export interface WorkspaceEditPreview {
  readonly totalEdits: number;
  readonly files: EditFilePreview[];
}

export interface CodeActionSummary {
  readonly title: string;
  readonly kind: string | null;
}

/**
 * Summarizes an LSP WorkspaceEdit (`changes` or `documentChanges`) for user review
 * before applying. Does not mutate any document or file on disk.
 */
export function summarizeWorkspaceEdit(raw: unknown): WorkspaceEditPreview {
  const files: EditFilePreview[] = [];
  if (!raw || typeof raw !== 'object') {
    return { totalEdits: 0, files };
  }
  const obj = raw as Record<string, unknown>;
  if (obj.changes && typeof obj.changes === 'object' && !Array.isArray(obj.changes)) {
    for (const [uri, edits] of Object.entries(obj.changes as Record<string, unknown>)) {
      if (Array.isArray(edits) && edits.length > 0) {
        files.push({ uri, editCount: edits.length });
      }
    }
  } else if (Array.isArray(obj.documentChanges)) {
    for (const change of obj.documentChanges) {
      if (!change || typeof change !== 'object') continue;
      const entry = change as Record<string, unknown>;
      const doc = entry.textDocument as Record<string, unknown> | undefined;
      const edits = entry.edits;
      if (doc && typeof doc.uri === 'string' && Array.isArray(edits) && edits.length > 0) {
        files.push({ uri: doc.uri, editCount: edits.length });
      }
    }
  }
  const totalEdits = files.reduce((sum, f) => sum + f.editCount, 0);
  return { totalEdits, files };
}

/**
 * Extracts reviewable titles and kinds from an LSP `textDocument/codeAction` response.
 */
export function parseCodeActions(raw: unknown): CodeActionSummary[] {
  if (!Array.isArray(raw)) return [];
  const out: CodeActionSummary[] = [];
  for (const item of raw.slice(0, 100)) {
    if (!item || typeof item !== 'object') continue;
    const obj = item as Record<string, unknown>;
    if (typeof obj.title === 'string' && obj.title.trim().length > 0) {
      out.push({
        title: obj.title.trim(),
        kind: typeof obj.kind === 'string' ? obj.kind : null,
      });
    }
  }
  return out;
}
