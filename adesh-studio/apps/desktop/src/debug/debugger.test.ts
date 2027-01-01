import { describe as group, expect, it, vi } from 'vitest';
import { describe, expressionAt } from '../editor/debugging';
import type { Action } from '../ipc/generated/Action';
import type { Value } from '../ipc/generated/Value';
import { EMPTY_SETUP, loadSetup, movedLine, saveSetup, toggled, withPoints, type Breakpoint } from './breakpoints';
import { Debugger } from './debugger';

const memory = () => { const map = new Map<string, string>(); return { getItem: (key: string) => map.get(key) ?? null, setItem: (key: string, value: string) => { map.set(key, value); } }; };
const settle = () => new Promise(resolve => setTimeout(resolve));
const point = (line: number, more: Partial<Breakpoint> = {}): Breakpoint => ({ line, condition: null, hit_count: null, log_message: null, enabled: true, placed: null, ...more });

group('breakpoints', () => {
  it('stay at their code when lines are added, removed and changed', () => {
    const text = ['a', 'b', 'c', 'd'];
    expect(movedLine(text, ['new', ...text], 1)).toBe(2);
    expect(movedLine(text, ['a', 'b', 'x', 'c', 'd'], 2)).toBe(2);
    expect(movedLine(text, ['a', 'b', 'x', 'c', 'd'], 3)).toBe(4);
    expect(movedLine(text, ['a', 'changed', 'c', 'd'], 2)).toBe(2);
    expect(movedLine(text, ['a', 'd'], 4)).toBe(2);
    expect(movedLine(text, ['a', 'd'], 3)).toBe(1);
    expect(movedLine(text, [''], 4)).toBe(1);
    expect(movedLine(['a', 'a'], ['a', 'a', 'a'], 2)).toBe(2);
  });

  it('are kept per workspace, without where the last program had them', () => {
    const store = memory();
    const breakpoints = withPoints({}, 'a.adesh', [point(4, { condition: 'x > 1', placed: { line: 5, verified: true, message: null } }), point(2, { enabled: false })]);
    saveSetup('/one', { breakpoints, watches: ['x'], errors: 'all' }, store);
    expect(loadSetup('/two', store)).toEqual(EMPTY_SETUP);
    expect(loadSetup('/one', store)).toEqual({ breakpoints: { 'a.adesh': [point(2, { enabled: false }), point(4, { condition: 'x > 1' })] }, watches: ['x'], errors: 'all' });
    store.setItem('studio.debugger', '[["/one", {"breakpoints": {"a": [{"line": -1}, null], "b": 3}}]]');
    expect(loadSetup('/one', store)).toEqual(EMPTY_SETUP);
  });

  it('say what they do and why they cannot stop', () => {
    expect(describe(point(1))).toEqual({ look: 'plain', title: 'Breakpoint' });
    expect(describe(point(1, { condition: 'x', hit_count: '5', enabled: false }))).toEqual({ look: 'condition disabled', title: 'Disabled breakpoint, if x, hits: 5' });
    expect(describe(point(1, { placed: { line: 0, verified: false, message: 'No code follows.' } }))).toEqual({ look: 'plain refused', title: 'Breakpoint. No code follows.' });
    expect(describe(point(1, { log_message: '{x}', placed: { line: 3, verified: true, message: null } })).title).toBe('Log point, logs: {x}. Stops at line 3.');
  });
});

it('finds the expression under the pointer', () => {
  const text = 'let n = user.address.city + größe';
  expect(expressionAt(text, 9)?.expression).toBe('user');
  expect(expressionAt(text, 15)?.expression).toBe('user.address');
  expect(expressionAt(text, 30)?.expression).toBe('größe');
  expect(expressionAt(text, 26)).toBeNull();
});

/** A debugger that is stopped twice: `answer` gives what the program says. */
function program(answer: (action: Action) => Value | Promise<Value> | null = () => null) {
  const sent: Action[] = [];
  const report = vi.fn();
  const dbg = new Debugger(async action => {
    sent.push(action);
    return await answer(action) ?? (action.kind === 'debug_start' ? { kind: 'job', job_id: 'j' }
      : action.kind === 'debug_frames' ? { kind: 'debug_frames', frames: [{ id: 1, name: 'print', path: null, file: '', line: 0 }, { id: 2, name: 'main', path: 'a.adesh', file: 'a.adesh', line: 3 }] }
      : action.kind === 'debug_scopes' ? { kind: 'debug_scopes', scopes: [{ name: 'Local', reference: 7 }] }
      : action.kind === 'debug_evaluate' ? { kind: 'debug_variable', variable: { name: action.expression, value: '5', type_name: 'int', reference: 0, count: 0, expression: null } }
      : { kind: 'done' });
  }, report);
  const stop = () => dbg.handle({ kind: 'debug_stopped', job_id: 'j', reason: 'breakpoint', text: null });
  return { dbg, sent, report, stop };
}

group('debugger', () => {
  it('starts with the enabled breakpoints and shows the first call in the workspace', async () => {
    const { dbg, sent, stop } = program();
    await dbg.toggle('a.adesh', 3);
    await dbg.toggle('a.adesh', 5);
    await dbg.update('a.adesh', 5, { enabled: false });
    await dbg.addWatch('n');
    expect(sent).toEqual([]);
    await dbg.start('d', 1, ['x'], false);
    expect(sent[0]).toMatchObject({ kind: 'debug_start', options: { args: ['x'], errors: 'uncaught', files: [{ path: 'a.adesh', points: [{ line: 3 }] }] } });
    dbg.handle({ kind: 'debug_placed', job_id: 'j', path: 'a.adesh', wanted: 3, line: 4, verified: true, message: null });
    stop();
    await settle();
    expect(dbg.view).toMatchObject({ phase: 'stopped', frameId: 2, scopes: [{ name: 'Local' }], watches: [{ expression: 'n', value: { value: '5' } }] });
    expect(dbg.view.breakpoints['a.adesh'][0].placed?.line).toBe(4);
    await dbg.toggle('a.adesh', 3);
    expect(sent.at(-1)).toEqual({ kind: 'debug_breakpoints', file: { path: 'a.adesh', points: [] } });
    dbg.handle({ kind: 'job_finished', job_id: 'j', exit_code: 0, cancelled: false, timed_out: false, wall_duration_ms: 1 });
    expect(dbg.view).toMatchObject({ phase: 'off', frames: [], watches: [{ value: null }] });
  });

  it('keeps a stop that comes before the reply to the start', async () => {
    let early = () => {};
    const made = program(action => { if (action.kind === 'debug_start') early(); return null; });
    early = made.stop;
    await made.dbg.start('d', 1, [], true);
    await settle();
    expect(made.dbg.view).toMatchObject({ phase: 'stopped', frameId: 2 });
  });

  it('ignores answers about an earlier stop', async () => {
    let release = (_: Value) => {};
    let held = true;
    const made = program(action => action.kind === 'debug_frames' && held ? new Promise<Value>(resolve => { held = false; release = resolve; }) : null);
    await made.dbg.start('d', 1, [], false);
    made.stop();
    await made.dbg.control('step_over');
    expect(made.dbg.view.phase).toBe('running');
    release({ kind: 'debug_frames', frames: [{ id: 9, name: 'old', path: 'a.adesh', file: '', line: 1 }] });
    await settle();
    expect(made.dbg.view.frames).toEqual([]);
    made.stop();
    await settle();
    expect(made.dbg.view.frames[1].name).toBe('main');
    expect(made.report).not.toHaveBeenCalled();
  });

  it('is off again when the program cannot start', async () => {
    const { dbg } = program(action => { if (action.kind === 'debug_start') throw new Error('no adesh'); return null; });
    await expect(dbg.start('d', 1, [], false)).rejects.toThrow('no adesh');
    expect(dbg.view.phase).toBe('off');
  });

  it('follows renamed folders and warns about edits while a program runs', async () => {
    const { dbg } = program();
    await dbg.toggle('src/a.adesh', 2);
    dbg.moved('src', 'lib');
    expect(Object.keys(dbg.view.breakpoints)).toEqual(['lib/a.adesh']);
    await dbg.start('d', 1, [], false);
    dbg.edited('lib/a.adesh', 'a\nb', 'a\n\nb');
    expect(dbg.view).toMatchObject({ stale: true, breakpoints: { 'lib/a.adesh': [{ line: 3 }] } });
    dbg.moved('lib', null);
    expect(dbg.view.breakpoints).toEqual({});
  });
});
