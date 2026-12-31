import { languageId } from './editor/languages';

const badges: Record<string, { text: string; color: string }> = {
  adesh: { text: 'A', color: '#e39b58' }, javascript: { text: 'JS', color: '#d8c35a' }, typescript: { text: 'TS', color: '#5f9ed8' },
  jsx: { text: 'JX', color: '#d8c35a' }, tsx: { text: 'TX', color: '#5f9ed8' }, python: { text: 'PY', color: '#6f9fd0' },
  rust: { text: 'RS', color: '#d58b6a' }, json: { text: '{}', color: '#c9b16a' }, markdown: { text: 'MD', color: '#8ab0c4' },
  html: { text: '<>', color: '#e0805f' }, css: { text: '#', color: '#9a86d6' }, cpp: { text: 'C', color: '#6c9fc9' },
  xml: { text: '<>', color: '#b08d5f' }, yaml: { text: 'YM', color: '#c27d8f' }, shell: { text: '$', color: '#93b882' },
  powershell: { text: 'PS', color: '#6f8fd0' }, toml: { text: 'TL', color: '#b7956a' }, sql: { text: 'DB', color: '#c9a35f' },
  text: { text: '≡', color: '#8a9499' },
};
export function fileBadge(path: string) { return badges[languageId(path)]; }

export function displayPath(path: string): string {
  if (path.startsWith('\\\\?\\UNC\\')) return `\\\\${path.slice(8)}`;
  return path.startsWith('\\\\?\\') ? path.slice(4) : path;
}

export interface OutlineSymbol { name: string; kind: 'function' | 'type' | 'heading' | 'value'; line: number; depth: number }
const declaration = /^(\s*)(?:export\s+|pub(?:\([^)]*\))?\s+|async\s+|static\s+|private\s+|public\s+)*(fn|func|fun|function|def|class|struct|enum|trait|interface|impl|type|const)\s+([A-Za-z_$][\w$]*)/;

/** Declaration list from line patterns; it does not parse the language. */
export function outline(text: string, path: string): OutlineSymbol[] {
  const symbols: OutlineSymbol[] = [];
  const lines = text.split('\n');
  const markdown = languageId(path) === 'markdown';
  let fence = false;
  for (let line = 0; line < lines.length && symbols.length < 2000; line++) {
    const source = lines[line];
    if (markdown) {
      if (source.startsWith('```')) fence = !fence;
      const heading = !fence && /^(#{1,6})\s+(.+)/.exec(source);
      if (heading) symbols.push({ name: heading[2].trim(), kind: 'heading', line, depth: heading[1].length - 1 });
      continue;
    }
    const match = declaration.exec(source);
    if (!match) continue;
    const keyword = match[2];
    const kind = /^(fn|func|fun|function|def)$/.test(keyword) ? 'function' : keyword === 'const' ? 'value' : 'type';
    if (kind === 'value' && match[1].length > 0) continue;
    symbols.push({ name: match[3], kind, line, depth: Math.min(6, Math.floor(match[1].replace(/\t/g, '    ').length / 4)) });
  }
  return symbols;
}

/** Split a command-line style argument string, honoring single and double quotes. */
export function parseProgramArgs(raw: string): string[] {
  const args: string[] = [];
  let current = '';
  let quote: '"' | "'" | null = null;
  let token = false;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (quote) {
      if (ch === quote) quote = null;
      else if (ch === '\\' && quote === '"' && i + 1 < raw.length) current += raw[++i];
      else current += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      token = true;
    } else if (/\s/.test(ch)) {
      if (token) { args.push(current); current = ''; token = false; }
    } else {
      current += ch;
      token = true;
    }
  }
  if (token) args.push(current);
  return args;
}
