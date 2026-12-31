import { describe, expect, it } from 'vitest';
import { deduplicateLines, joinLines, sortLines, trimTrailingWhitespace } from './textTransforms';

describe('textTransforms', () => {
  it('sorts lines ascending and descending', () => {
    expect(sortLines('c\na\nb', 'asc')).toBe('a\nb\nc');
    expect(sortLines('a\nc\nb', 'desc')).toBe('c\nb\na');
  });

  it('trims trailing spaces and tabs without removing leading indentation', () => {
    expect(trimTrailingWhitespace('  let x = 1;   \n\tlet y = 2;\t \nplain')).toBe('  let x = 1;\n\tlet y = 2;\nplain');
  });

  it('deduplicates lines preserving first occurrence order', () => {
    expect(deduplicateLines('b\na\nb\nc\na')).toBe('b\na\nc');
  });

  it('joins non-empty lines with a single space', () => {
    expect(joinLines('  alpha  \n\n  beta\n gamma ')).toBe('alpha beta gamma');
  });
});
