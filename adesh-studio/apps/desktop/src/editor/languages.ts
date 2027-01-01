import type { Extension } from '@codemirror/state';
import { StreamLanguage, HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags } from '@lezer/highlight';
import { javascript } from '@codemirror/lang-javascript';
import { python } from '@codemirror/lang-python';
import { rust } from '@codemirror/lang-rust';
import { json } from '@codemirror/lang-json';
import { markdown } from '@codemirror/lang-markdown';
import { html } from '@codemirror/lang-html';
import { css } from '@codemirror/lang-css';
import { cpp } from '@codemirror/lang-cpp';
import { xml } from '@codemirror/lang-xml';
import { yaml } from '@codemirror/lang-yaml';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { powerShell } from '@codemirror/legacy-modes/mode/powershell';
import { toml } from '@codemirror/legacy-modes/mode/toml';
import { sql } from '@codemirror/legacy-modes/mode/sql';

const keywords = new Set('let const var fn fun func function class struct enum interface implements extend extern module use import from export as pub private public if else match case switch for while loop in break continue return throw try catch finally defer async await new self this static share strong weak unsafe region where yield spawn is and or not type void print'.split(' '));
const types = new Set('int float string bool void char byte double any Int Int8 Int16 Int32 Int64 UInt UInt8 UInt16 UInt32 UInt64 Float Float32 Float64 Double String Bool Char Byte Void Any Self Option Result Vec Map Set Promise Channel'.split(' '));
const adesh = StreamLanguage.define({
  startState: () => ({ comment: false }),
  token(stream, state) {
    if (state.comment) {
      if (stream.skipTo('*/')) { stream.match('*/'); state.comment = false; }
      else stream.skipToEnd();
      return 'comment';
    }
    if (stream.eatSpace()) return null;
    if (stream.match('//')) { stream.skipToEnd(); return 'comment'; }
    if (stream.match('/*')) { state.comment = true; return 'comment'; }
    if (stream.match(/"(?:[^"\\]|\\.)*"?|'(?:[^'\\]|\\.)*'?|`(?:[^`\\]|\\.)*`?/)) return 'string';
    if (stream.match(/@[\w]+/)) return 'meta';
    if (stream.match(/\b(?:0[xX][\da-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)\b/)) return 'number';
    if (stream.match('...')) return 'operator';
    if (stream.match(/[A-Za-z_]\w*/)) {
      const word = stream.current();
      if (/^(true|false|null|none|Some|None|Ok|Err)$/.test(word)) return 'atom';
      if (types.has(word)) return 'typeName';
      return keywords.has(word) ? 'keyword' : stream.match(/^\s*\(/, false) ? 'function(variableName)' : 'variableName';
    }
    if (stream.match(/[+\-*/%=!<>|&?:]+/)) return 'operator';
    stream.next();
    return null;
  },
  languageData: { commentTokens: { line: '//', block: { open: '/*', close: '*/' } } },
});

const adlSections = new Set('project package compiler workspace dependencies scripts import true false null'.split(' '));
/** ADL manifests: `section { key = value }`. */
const adl = StreamLanguage.define({
  token(stream) {
    if (stream.eatSpace()) return null;
    if (stream.match('//') || stream.match('#')) { stream.skipToEnd(); return 'comment'; }
    if (stream.match(/"(?:[^"\\]|\\.)*"?/)) return 'string';
    if (stream.match(/[\^~]?\d[\w.+-]*/)) return 'number';
    if (stream.match(/[A-Za-z_][\w-]*(?=\s*=)/)) return 'propertyName';
    if (stream.match(/[A-Za-z_][\w-]*/)) {
      const word = stream.current();
      return adlSections.has(word) || stream.match(/^[^={}]*\{/, false) ? 'keyword' : 'variableName';
    }
    stream.next();
    return 'punctuation';
  },
  languageData: { commentTokens: { line: '//' } },
});

export type LanguageId = 'adesh' | 'adl' | 'javascript' | 'typescript' | 'jsx' | 'tsx' | 'python' | 'rust' | 'json' | 'markdown' | 'html' | 'css' | 'cpp' | 'xml' | 'yaml' | 'shell' | 'powershell' | 'toml' | 'sql' | 'text';
const extensions: Record<string, LanguageId> = {
  adesh: 'adesh', adl: 'adl', js: 'javascript', mjs: 'javascript', cjs: 'javascript', ts: 'typescript', jsx: 'jsx', tsx: 'tsx',
  py: 'python', rs: 'rust', json: 'json', md: 'markdown', markdown: 'markdown', html: 'html', htm: 'html',
  css: 'css', c: 'cpp', h: 'cpp', cc: 'cpp', cpp: 'cpp', hpp: 'cpp', xml: 'xml', svg: 'xml',
  yaml: 'yaml', yml: 'yaml', sh: 'shell', bash: 'shell', zsh: 'shell', ps1: 'powershell', psm1: 'powershell',
  toml: 'toml', sql: 'sql',
};
export function languageId(path: string): LanguageId {
  const name = path.replace(/\\/g, '/').split('/').at(-1)!.toLowerCase();
  if (name === '.bashrc' || name === '.zshrc') return 'shell';
  return extensions[name.split('.').at(-1)!] ?? 'text';
}
/** Files ALS analyses. Keep in step with `has_language_server` in the desktop host. */
export function hasLanguageServer(path: string): boolean {
  const id = languageId(path);
  return id === 'adesh' || id === 'adl';
}
export function languageLabel(path: string): string {
  const names: Record<LanguageId, string> = { adesh: 'Adesh', adl: 'ADL manifest', javascript: 'JavaScript', typescript: 'TypeScript', jsx: 'JavaScript JSX', tsx: 'TypeScript JSX', python: 'Python', rust: 'Rust', json: 'JSON', markdown: 'Markdown', html: 'HTML', css: 'CSS', cpp: 'C / C++', xml: 'XML', yaml: 'YAML', shell: 'Shell', powershell: 'PowerShell', toml: 'TOML', sql: 'SQL', text: 'Plain text' };
  return names[languageId(path)];
}
export function languageSupport(path: string): Extension {
  switch (languageId(path)) {
    case 'adesh': return adesh;
    case 'adl': return adl;
    case 'javascript': return javascript();
    case 'typescript': return javascript({ typescript: true });
    case 'jsx': return javascript({ jsx: true });
    case 'tsx': return javascript({ jsx: true, typescript: true });
    case 'python': return python();
    case 'rust': return rust();
    case 'json': return json();
    case 'markdown': return markdown();
    case 'html': return html();
    case 'css': return css();
    case 'cpp': return cpp();
    case 'xml': return xml();
    case 'yaml': return yaml();
    case 'shell': return StreamLanguage.define(shell);
    case 'powershell': return StreamLanguage.define(powerShell);
    case 'toml': return StreamLanguage.define(toml);
    case 'sql': return StreamLanguage.define(sql({}));
    default: return [];
  }
}
export function studioHighlighting(_theme?: boolean | string): Extension {
  return syntaxHighlighting(HighlightStyle.define([
    { tag: tags.keyword, color: 'var(--syntax-keyword)', fontWeight: '500' },
    { tag: [tags.string, tags.special(tags.string)], color: 'var(--syntax-string)' },
    { tag: [tags.number, tags.bool, tags.null], color: 'var(--syntax-number)' },
    { tag: tags.comment, color: 'var(--syntax-comment)', fontStyle: 'italic' },
    { tag: [tags.function(tags.variableName), tags.function(tags.propertyName)], color: 'var(--syntax-fn)' },
    { tag: [tags.typeName, tags.className], color: 'var(--syntax-type)' },
    { tag: [tags.propertyName, tags.attributeName], color: 'var(--syntax-prop)' },
    { tag: [tags.operator, tags.punctuation], color: 'var(--syntax-punct)' },
    { tag: [tags.meta, tags.annotation], color: 'var(--syntax-meta)' },
    { tag: tags.heading, color: 'var(--syntax-keyword)', fontWeight: 'bold' },
    { tag: tags.link, color: 'var(--syntax-fn)', textDecoration: 'underline' },
    { tag: tags.strong, fontWeight: 'bold' },
    { tag: tags.emphasis, fontStyle: 'italic' },
  ]));
}
