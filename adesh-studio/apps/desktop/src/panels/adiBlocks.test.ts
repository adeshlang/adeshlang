import { describe, expect, it } from 'vitest';
import { parseAdiSegments } from './adiBlocks';

describe('parseAdiSegments', () => {
  it('separates prose and fenced code blocks cleanly', () => {
    const raw = 'Here is a fix:\n\n```adesh\nfn main(): Int {\n  return 0;\n}\n```\n\nDone.';
    const result = parseAdiSegments(raw);
    expect(result).toEqual([
      { kind: 'text', content: 'Here is a fix:' },
      { kind: 'code', lang: 'adesh', content: 'fn main(): Int {\n  return 0;\n}' },
      { kind: 'text', content: 'Done.' },
    ]);
  });

  it('returns plain text when no fences are present', () => {
    expect(parseAdiSegments('all good')).toEqual([{ kind: 'text', content: 'all good' }]);
  });
});
