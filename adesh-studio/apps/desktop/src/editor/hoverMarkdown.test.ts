import { describe, expect, it } from 'vitest';
import { parseHoverMarkdown, parseInline, tokenizeCode } from './hoverMarkdown';

describe('hoverMarkdown', () => {
  it('parses the real Adesh print() hover markdown into heading, paragraph, list, table, and code blocks', () => {
    const md = [
      '**fn print(...args, options?)**',
      '',
      'Print any number of values to stdout.',
      '',
      '**Parameters**',
      '- `...args` — values to print.',
      '- `options?` — optional trailing object literal.',
      '',
      '**Options**',
      '| Option | Type | Default | Description |',
      '| :--- | :--- | :--- | :--- |',
      '| `sep` | `string` | `" "` | Separator between values. |',
      '| `bold` | `bool` | `false` | Render text bold. |',
      '',
      '**Examples**',
      '```adesh',
      'print("Hello", "World"); // Hello World',
      '```',
      '',
      '**Related**',
      '- `println(...)` — same as `print`.',
    ].join('\n');

    const blocks = parseHoverMarkdown(md);
    expect(blocks.map(b => b.kind)).toEqual([
      'heading',
      'paragraph',
      'heading',
      'list',
      'heading',
      'table',
      'heading',
      'code',
      'heading',
      'list',
    ]);

    const table = blocks[5];
    expect(table.kind).toBe('table');
    if (table.kind === 'table') {
      expect(table.headers.length).toBe(4);
      expect(table.rows.length).toBe(2);
      expect(table.aligns).toEqual(['left', 'left', 'left', 'left']);
    }

    const code = blocks[7];
    expect(code.kind).toBe('code');
    if (code.kind === 'code') {
      expect(code.lang).toBe('adesh');
      const tokens = tokenizeCode(code.code);
      expect(tokens.some(t => t.kind === 'fn' && t.text === 'print')).toBe(true);
      expect(tokens.some(t => t.kind === 'string' && t.text === '"Hello"')).toBe(true);
      expect(tokens.some(t => t.kind === 'comment' && t.text.includes('Hello World'))).toBe(true);
    }
  });

  it('parses bold, italic, and inline code without evaluating HTML', () => {
    const nodes = parseInline('Use **bold**, *italic*, and `<script>alert(1)</script>`.');
    expect(nodes).toEqual([
      { kind: 'text', text: 'Use ' },
      { kind: 'strong', children: [{ kind: 'text', text: 'bold' }] },
      { kind: 'text', text: ', ' },
      { kind: 'em', children: [{ kind: 'text', text: 'italic' }] },
      { kind: 'text', text: ', and ' },
      { kind: 'code', text: '<script>alert(1)</script>' },
      { kind: 'text', text: '.' },
    ]);
  });

  it('highlights keywords, booleans, types, numbers, and functions in code blocks', () => {
    const tokens = tokenizeCode('fn greet(name: String) { return true && 42; }');
    expect(tokens.some(t => t.kind === 'keyword' && t.text === 'fn')).toBe(true);
    expect(tokens.some(t => t.kind === 'fn' && t.text === 'greet')).toBe(true);
    expect(tokens.some(t => t.kind === 'type' && t.text === 'String')).toBe(true);
    expect(tokens.some(t => t.kind === 'keyword' && t.text === 'return')).toBe(true);
    expect(tokens.some(t => t.kind === 'bool' && t.text === 'true')).toBe(true);
    expect(tokens.some(t => t.kind === 'number' && t.text === '42')).toBe(true);
  });
});
