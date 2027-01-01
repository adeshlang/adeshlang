import { expect, it } from 'vitest';
import { NavigationHistory } from './navigation';
import { loadSession, saveSession } from './session';

const at = (documentId: string, line: number) => ({ documentId, line, character: 0 });

it('goes back and forward through jumps', () => {
  const history = new NavigationHistory();
  history.leave(at('a', 1)); history.leave(at('b', 50));
  expect(history.goBack(at('c', 9))).toEqual(at('b', 50));
  expect(history.goBack(at('b', 50))).toEqual(at('a', 1));
  expect(history.goBack(at('a', 1))).toBeNull();
  expect(history.goForward(at('a', 1))).toEqual(at('b', 50));
  history.leave(at('b', 50));
  expect(history.goForward(at('d', 0))).toBeNull();
});

it('merges nearby stops and forgets closed files', () => {
  const history = new NavigationHistory();
  history.leave(at('a', 1)); history.leave(at('a', 3)); history.leave(at('b', 1));
  history.keep(['a']);
  expect(history.goBack(at('c', 1))).toEqual(at('a', 3));
  expect(history.goBack(at('a', 3))).toBeNull();
});

it('keeps one session per workspace and ignores damaged storage', () => {
  const values = new Map<string, string>();
  const store = { getItem: (k: string) => values.get(k) ?? null, setItem: (k: string, v: string) => { values.set(k, v); } };
  saveSession('/a', { paths: ['x.adesh'], active: 'x.adesh' }, store);
  saveSession('/b', { paths: [], active: null }, store);
  saveSession('/a', { paths: ['y.adesh', 'x.adesh'], active: 'y.adesh' }, store);
  expect(loadSession('/a', store)).toEqual({ paths: ['y.adesh', 'x.adesh'], active: 'y.adesh' });
  expect(loadSession('/c', store)).toBeNull();
  values.set('studio.sessions', '[["/a",{"paths":[1]}],"x",null]');
  expect(loadSession('/a', store)).toBeNull();
  values.set('studio.sessions', '{');
  expect(loadSession('/a', store)).toBeNull();
});
