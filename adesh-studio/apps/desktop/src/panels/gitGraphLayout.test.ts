import { describe, expect, it } from 'vitest';
import { layoutCommitGraph, parseRefBadges } from './gitGraphLayout';

describe('gitGraphLayout', () => {
  it('assigns lanes and connects branch merges properly', () => {
    const { rows, maxLanes } = layoutCommitGraph([
      { hash: 'c4', short_hash: 'c4', author: 'A', date: '1m', subject: 'merge', parents: ['c3', 'c2'], refs: ['HEAD -> main', 'tag: v1.0.0'] },
      { hash: 'c3', short_hash: 'c3', author: 'A', date: '2m', subject: 'main work', parents: ['c1'], refs: [] },
      { hash: 'c2', short_hash: 'c2', author: 'B', date: '3m', subject: 'feat work', parents: ['c1'], refs: ['feat'] },
      { hash: 'c1', short_hash: 'c1', author: 'A', date: '4m', subject: 'init', parents: [], refs: [] },
    ]);
    expect(maxLanes).toBeGreaterThanOrEqual(2);
    expect(rows[0].isHead).toBe(true);
    expect(rows[0].isMerge).toBe(true);
    expect(rows[0].outgoing.length).toBe(2);
    expect(rows[0].parsedRefs).toEqual([
      { label: 'main', kind: 'head' },
      { label: 'v1.0.0', kind: 'tag' },
    ]);
    expect(rows[3].outgoing.length).toBe(0);
  });

  it('classifies ref badges cleanly', () => {
    expect(parseRefBadges(['HEAD -> main', 'origin/main', 'tag: v0.3.0', 'dev'])).toEqual([
      { label: 'main', kind: 'head' },
      { label: 'origin/main', kind: 'remote' },
      { label: 'v0.3.0', kind: 'tag' },
      { label: 'dev', kind: 'branch' },
    ]);
  });
});
