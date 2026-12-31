import { describe, expect, it } from 'vitest';
import { displayPath, fileBadge, outline, parseProgramArgs } from './workbench';

describe('workbench helpers', () => {
  it('only removes Windows extended path prefixes for display', () => {
    expect(displayPath('\\\\?\\C:\\Project')).toBe('C:\\Project');
    expect(displayPath('\\\\?\\UNC\\server\\share')).toBe('\\\\server\\share');
    expect(displayPath('/home/project')).toBe('/home/project');
  });
  it('builds a nested lexical outline across languages', () => {
    const source = 'class Shape {\n    fn area() {}\n}\npub fn main() {\n  let x = 1;\n}\nexport async function load() {}\ndef helper():\n    pass\n';
    expect(outline(source, 'a.adesh').map(s => [s.name, s.kind, s.line, s.depth])).toEqual([
      ['Shape', 'type', 0, 0], ['area', 'function', 1, 1], ['main', 'function', 3, 0], ['load', 'function', 6, 0], ['helper', 'function', 7, 0],
    ]);
  });
  it('outlines markdown headings outside fences', () => {
    expect(outline('# Title\n```\n# not\n```\n## Part', 'README.md').map(s => [s.name, s.depth])).toEqual([['Title', 0], ['Part', 1]]);
  });
  it('gives every file a badge', () => {
    expect(fileBadge('main.adesh').text).toBe('A');
    expect(fileBadge('LICENSE').text).toBe('≡');
  });
  it('parses quoted program arguments', () => {
    expect(parseProgramArgs('--port 8080 "hello world" \'single arg\'')).toEqual(['--port', '8080', 'hello world', 'single arg']);
    expect(parseProgramArgs('  ')).toEqual([]);
  });
});
