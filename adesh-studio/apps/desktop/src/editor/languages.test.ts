import { classHighlighter, highlightTree } from '@lezer/highlight';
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

describe('Adesh highlighting', () => {
  /** `text:class` for every highlighted piece. */
  function highlight(doc: string): string[] {
    const state = EditorState.create({ doc, extensions: languageSupport('a.adesh') });
    const found: string[] = [];
    highlightTree(ensureSyntaxTree(state, doc.length, 5000)!, classHighlighter, (from, to, classes) => {
      found.push(`${doc.slice(from, to)}:${classes.split(' ')[0]!.replace('tok-', '')}`);
    });
    return found;
  }

  it('follows the words and literals of the compiler', () => {
    expect(highlight('let x = 0xFFu8; # note')).toEqual(expect.arrayContaining(['let:keyword', '0xFFu8:number', '# note:comment']));
    expect(highlight('r"\\d" \'c\' true')).toEqual(expect.arrayContaining(['r"\\d":string', "'c':string", 'true:bool']));
    expect(highlight('mut yield is switch').filter(part => part.endsWith(':keyword'))).toEqual([]);
  });

  it('does not colour a member named like a keyword', () => {
    expect(highlight('value.type')).toContain('type:propertyName');
  });

  it('colours the code inside a template and continues the text after it', () => {
    const parts = highlight('`a ${ { b: 1 }.b + 2 } c` + null\n`two\nlines` let');
    expect(parts).toEqual(expect.arrayContaining(['`a :string', '1:number', '2:number', ' c`:string', 'lines`:string', 'let:keyword']));
  });

  it('separates a range from a number', () => {
    expect(highlight('0..10')).toEqual(['0:number', '..:operator', '10:number']);
  });
});
