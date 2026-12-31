import { describe, expect, it } from 'vitest';
import { EditorState } from '@codemirror/state';
import { ensureSyntaxTree } from '@codemirror/language';
import { languageId, languageLabel, languageSupport, studioHighlighting } from './languages';

describe('file language support', () => {
  it.each([
    ['src/MAIN.ADESH', 'adesh'], ['app.tsx', 'tsx'], ['a.py', 'python'], ['a.rs', 'rust'],
    ['package.json', 'json'], ['README.md', 'markdown'], ['index.html', 'html'],
    ['a.css', 'css'], ['a.cpp', 'cpp'], ['a.svg', 'xml'], ['ci.yml', 'yaml'],
    ['a.sh', 'shell'], ['a.ps1', 'powershell'], ['Cargo.toml', 'toml'], ['a.sql', 'sql'],
    ['LICENSE', 'text'], ['.bashrc', 'shell'],
  ])('detects %s', (path, id) => { expect(languageId(path)).toBe(id); });
  it.each(['a.adesh', 'a.js', 'a.tsx', 'a.py', 'a.rs', 'a.json', 'a.md', 'a.html', 'a.css', 'a.cpp', 'a.xml', 'a.yml', 'a.sh', 'a.ps1', 'a.toml', 'a.sql', 'a.txt'])('loads a valid extension for %s', path => {
    const state = EditorState.create({ doc: 'let value = 42;\n', extensions: [languageSupport(path), studioHighlighting(false), studioHighlighting(true)] });
    expect(state.doc.lines).toBe(2);
    expect(languageLabel(path).length).toBeGreaterThan(0);
  });
  it('parses JavaScript using its grammar rather than the Adesh lexer', () => {
    const state = EditorState.create({ doc: 'const f = (x) => x + 1;', extensions: [languageSupport('a.js')] });
    expect(ensureSyntaxTree(state, state.doc.length)?.toString()).toContain('ArrowFunction');
  });
});
