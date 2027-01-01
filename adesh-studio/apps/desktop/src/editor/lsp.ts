/** Decoding of Language Server Protocol results. Pure functions: no editor, no IPC. */

export interface LspPosition { readonly line: number; readonly character: number }
export interface LspRange { readonly start: LspPosition; readonly end: LspPosition }
export interface LspTextEdit { readonly range: LspRange; readonly newText: string }
export interface FileEdits { readonly uri: string; readonly edits: readonly LspTextEdit[] }

type Json = Record<string, unknown>;
const isObject = (value: unknown): value is Json => !!value && typeof value === 'object' && !Array.isArray(value);
const isIndex = (value: unknown): value is number => Number.isInteger(value) && (value as number) >= 0;

function position(raw: unknown): LspPosition | null {
  return isObject(raw) && isIndex(raw.line) && isIndex(raw.character) ? { line: raw.line, character: raw.character } : null;
}

export function range(raw: unknown): LspRange | null {
  if (!isObject(raw)) return null;
  const start = position(raw.start), end = position(raw.end);
  if (!start || !end || end.line < start.line || (end.line === start.line && end.character < start.character)) return null;
  return { start, end };
}

/** Start offset of every line, for repeated position lookups in one text. */
export class LineIndex {
  private readonly starts: number[] = [0];
  constructor(private readonly text: string) {
    for (let at = text.indexOf('\n'); at >= 0; at = text.indexOf('\n', at + 1)) this.starts.push(at + 1);
  }
  offset(at: LspPosition): number | null {
    const start = this.starts[at.line];
    if (start === undefined) return null;
    const end = at.line + 1 < this.starts.length ? this.starts[at.line + 1] - 1 : this.text.length;
    return start + at.character <= end ? start + at.character : null;
  }
}

// --- Semantic tokens ------------------------------------------------------

export interface SemanticToken { readonly line: number; readonly character: number; readonly length: number; readonly type: string; readonly modifiers: readonly string[] }

export function decodeSemanticTokens(raw: unknown, capabilities: unknown): SemanticToken[] {
  const data = isObject(raw) ? raw.data : null;
  const provider = isObject(capabilities) ? capabilities.semanticTokensProvider : null;
  const legend = isObject(provider) ? provider.legend : null;
  if (!Array.isArray(data) || !isObject(legend) || !Array.isArray(legend.tokenTypes)) return [];
  const types = legend.tokenTypes as unknown[];
  const names = Array.isArray(legend.tokenModifiers) ? legend.tokenModifiers as unknown[] : [];
  const out: SemanticToken[] = [];
  let line = 0, character = 0;
  for (let i = 0; i + 4 < data.length; i += 5) {
    const [deltaLine, deltaStart, length, type, bits] = data.slice(i, i + 5) as number[];
    // A bad delta shifts every token after it, so nothing after it can be trusted.
    if (![deltaLine, deltaStart, length, type, bits].every(isIndex)) break;
    character = deltaLine ? deltaStart : character + deltaStart;
    line += deltaLine;
    const name = types[type];
    if (typeof name !== 'string' || !length) continue;
    out.push({ line, character, length, type: name, modifiers: names.filter((n, bit): n is string => typeof n === 'string' && Math.floor(bits / 2 ** bit) % 2 === 1) });
  }
  return out;
}

// --- Inlay hints, highlights, folding -------------------------------------

export interface InlayHint { readonly position: LspPosition; readonly label: string; readonly kind: 'type' | 'parameter' | 'other'; readonly before: boolean; readonly after: boolean }

export function parseInlayHints(raw: unknown): InlayHint[] {
  if (!Array.isArray(raw)) return [];
  const out: InlayHint[] = [];
  for (const item of raw.slice(0, 5000)) {
    if (!isObject(item)) continue;
    const at = position(item.position);
    const label = typeof item.label === 'string' ? item.label
      : Array.isArray(item.label) ? item.label.map(part => isObject(part) && typeof part.value === 'string' ? part.value : '').join('') : '';
    if (!at || !label.trim()) continue;
    out.push({ position: at, label: label.slice(0, 120), kind: item.kind === 1 ? 'type' : item.kind === 2 ? 'parameter' : 'other', before: item.paddingLeft === true, after: item.paddingRight === true });
  }
  return out;
}

export function parseHighlights(raw: unknown): { range: LspRange; write: boolean }[] {
  if (!Array.isArray(raw)) return [];
  return raw.slice(0, 2000).flatMap(item => {
    const at = isObject(item) ? range(item.range) : null;
    return at ? [{ range: at, write: (item as Json).kind === 3 }] : [];
  });
}

/** Foldable line ranges keyed by first line; the widest range wins on a tie. */
export function parseFolding(raw: unknown): Map<number, number> {
  const out = new Map<number, number>();
  if (!Array.isArray(raw)) return out;
  for (const item of raw.slice(0, 20_000)) {
    if (!isObject(item) || !isIndex(item.startLine) || !isIndex(item.endLine) || item.endLine <= item.startLine) continue;
    out.set(item.startLine, Math.max(out.get(item.startLine) ?? 0, item.endLine));
  }
  return out;
}

// --- Signature help -------------------------------------------------------

export interface SignatureInfo { readonly label: string; readonly active: readonly [number, number] | null; readonly documentation: string; readonly index: number; readonly count: number }

function markup(raw: unknown): string {
  return typeof raw === 'string' ? raw : isObject(raw) && typeof raw.value === 'string' ? raw.value : '';
}

export function parseSignature(raw: unknown): SignatureInfo | null {
  if (!isObject(raw) || !Array.isArray(raw.signatures) || !raw.signatures.length) return null;
  const index = isIndex(raw.activeSignature) && raw.activeSignature < raw.signatures.length ? raw.activeSignature : 0;
  const signature = raw.signatures[index];
  if (!isObject(signature) || typeof signature.label !== 'string') return null;
  const parameters = Array.isArray(signature.parameters) ? signature.parameters : [];
  const at = isIndex(signature.activeParameter) ? signature.activeParameter : isIndex(raw.activeParameter) ? raw.activeParameter : 0;
  const parameter = parameters[at];
  let active: [number, number] | null = null;
  if (isObject(parameter)) {
    if (Array.isArray(parameter.label) && isIndex(parameter.label[0]) && isIndex(parameter.label[1])) active = [parameter.label[0], parameter.label[1]];
    else if (typeof parameter.label === 'string') {
      // Search after the opening parenthesis so a parameter named like the function is not matched there.
      const from = signature.label.indexOf(parameter.label, signature.label.indexOf('(') + 1);
      if (from >= 0) active = [from, from + parameter.label.length];
    }
  }
  return { label: signature.label, active, documentation: markup(isObject(parameter) && markup(parameter.documentation) ? parameter.documentation : signature.documentation), index, count: raw.signatures.length };
}

// --- Edits ----------------------------------------------------------------

function textEdits(raw: unknown): LspTextEdit[] {
  if (!Array.isArray(raw)) throw new Error('The language server returned a malformed edit.');
  return raw.map(item => {
    const at = isObject(item) ? range(item.range) : null;
    if (!at || typeof (item as Json).newText !== 'string') throw new Error('The language server returned a malformed edit.');
    return { range: at, newText: ((item as Json).newText as string).replaceAll('\r\n', '\n') };
  });
}

/**
 * Edits per file. Throws on anything that cannot be applied in full, because a
 * partly applied rename is worse than none.
 */
export function workspaceEdits(raw: unknown): FileEdits[] {
  if (!isObject(raw)) return [];
  const files: FileEdits[] = [];
  const add = (uri: unknown, edits: unknown) => {
    if (typeof uri !== 'string') throw new Error('The language server returned a malformed edit.');
    const parsed = textEdits(edits);
    if (parsed.length) files.push({ uri, edits: parsed });
  };
  if (Array.isArray(raw.documentChanges)) {
    for (const change of raw.documentChanges) {
      if (!isObject(change) || 'kind' in change) throw new Error('This edit creates, renames or deletes files, which Studio does not apply yet.');
      add(isObject(change.textDocument) ? change.textDocument.uri : null, change.edits);
    }
  } else if (isObject(raw.changes)) {
    for (const [uri, edits] of Object.entries(raw.changes)) add(uri, edits);
  }
  return files;
}

export function applyTextEdits(text: string, edits: readonly LspTextEdit[]): string {
  const index = new LineIndex(text);
  const resolved = edits.map((edit, order) => {
    const from = index.offset(edit.range.start), to = index.offset(edit.range.end);
    if (from === null || to === null) throw new Error('The edit does not match the current text. Try again.');
    return { from, to, order, text: edit.newText };
  }).sort((a, b) => a.from - b.from || a.to - b.to || a.order - b.order);
  let out = '', at = 0;
  for (const edit of resolved) {
    if (edit.from < at) throw new Error('The language server returned overlapping edits.');
    out += text.slice(at, edit.from) + edit.text;
    at = edit.to;
  }
  return out + text.slice(at);
}

export interface CodeAction { readonly title: string; readonly kind: string; readonly preferred: boolean; readonly edits: readonly FileEdits[] }

/** Only actions Studio can apply completely: those that carry their edit and need no server command. */
export function applicableCodeActions(raw: unknown): CodeAction[] {
  if (!Array.isArray(raw)) return [];
  const out: CodeAction[] = [];
  for (const item of raw.slice(0, 100)) {
    if (!isObject(item) || typeof item.title !== 'string' || !item.title.trim() || item.command || item.disabled) continue;
    try {
      const edits = workspaceEdits(item.edit);
      if (edits.length) out.push({ title: item.title.trim(), kind: typeof item.kind === 'string' ? item.kind : '', preferred: item.isPreferred === true, edits });
    } catch { /* not applicable in full */ }
  }
  const rank = (a: CodeAction) => (a.preferred ? 0 : a.kind.startsWith('quickfix') ? 1 : a.kind.startsWith('refactor') ? 2 : 3);
  return out.map((action, i) => ({ action, i })).sort((a, b) => rank(a.action) - rank(b.action) || a.i - b.i).map(x => x.action);
}

// --- Completion -----------------------------------------------------------

const completionKinds: Record<number, string> = {
  2: 'method', 3: 'function', 4: 'method', 5: 'property', 6: 'variable', 7: 'class', 8: 'interface', 9: 'namespace',
  10: 'property', 13: 'enum', 14: 'keyword', 15: 'snippet', 20: 'constant', 21: 'constant', 22: 'class', 25: 'type',
};
export const completionType = (kind: unknown): string | undefined => completionKinds[kind as number];

/** Converts an LSP snippet to the template syntax of CodeMirror's `snippet`. */
export function snippetTemplate(source: string): string {
  const literal = (text: string) => text.replace(/[{}]/g, '\\$&');
  function parse(at: number, nested: boolean): [string, number] {
    let out = '';
    while (at < source.length) {
      const c = source[at];
      if (c === '\\' && at + 1 < source.length) { out += literal(source[at + 1]); at += 2; continue; }
      if (c === '}' && nested) return [out, at + 1];
      if (c !== '$') { out += literal(c); at += 1; continue; }
      const simple = /^\$(\d+)/.exec(source.slice(at));
      // `$0` is where the cursor ends up; CodeMirror orders unnumbered fields last.
      if (simple) { out += nested ? '' : simple[1] === '0' ? '${}' : `\${${simple[1]}}`; at += simple[0].length; continue; }
      const choice = /^\$\{(\d+)\|((?:\\.|[^|\\])*)\|\}/.exec(source.slice(at));
      if (choice) {
        const first = literal(choice[2].split(/(?<!\\),/)[0].replace(/\\(.)/g, '$1'));
        out += nested ? first : `\${${choice[1]}:${first}}`; at += choice[0].length; continue;
      }
      const open = /^\$\{(\d+|[A-Za-z_]\w*)(:|\})/.exec(source.slice(at));
      if (!open) { out += '$'; at += 1; continue; }
      let inner = '';
      at += open[0].length;
      if (open[2] === ':') [inner, at] = parse(at, true);
      // Variables have no value here, and CodeMirror has no nested fields: keep the default text.
      const variable = !/^\d/.test(open[1]);
      out += nested || variable ? inner : open[1] === '0' ? inner || '${}' : inner ? `\${${open[1]}:${inner}}` : `\${${open[1]}}`;
    }
    return [out, at];
  }
  return parse(0, false)[0];
}
