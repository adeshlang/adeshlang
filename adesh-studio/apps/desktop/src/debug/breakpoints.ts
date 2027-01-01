import type { DebugErrors } from '../ipc/generated/DebugErrors';
import type { DebugFile } from '../ipc/generated/DebugFile';
import type { DebugPoint } from '../ipc/generated/DebugPoint';

/** Lines count from 1. */
export interface Breakpoint extends DebugPoint {
  readonly enabled: boolean;
  /** Where the running program has it, and why it does not stop there. */
  readonly placed: { readonly line: number; readonly verified: boolean; readonly message: string | null } | null;
}
export type Breakpoints = Readonly<Record<string, readonly Breakpoint[]>>;
export type BreakpointChange = Partial<Pick<Breakpoint, 'enabled' | 'condition' | 'hit_count' | 'log_message'>>;

/** What the debugger of a workspace keeps between sessions. */
export interface DebugSetup { readonly breakpoints: Breakpoints; readonly watches: readonly string[]; readonly errors: DebugErrors }
export const EMPTY_SETUP: DebugSetup = { breakpoints: {}, watches: [], errors: 'uncaught' };

export const isPlain = (point: Breakpoint) => !point.condition && !point.hit_count && !point.log_message;

/** The points of `path` replaced, sorted, one per line. */
export function withPoints(all: Breakpoints, path: string, points: readonly Breakpoint[]): Breakpoints {
  const { [path]: _, ...rest } = all;
  const byLine = new Map(points.map(point => [point.line, point]));
  return byLine.size ? { ...rest, [path]: [...byLine.values()].sort((a, b) => a.line - b.line) } : rest;
}

export function toggled(all: Breakpoints, path: string, line: number): Breakpoints {
  const points = all[path] ?? [];
  const without = points.filter(point => point.line !== line);
  return withPoints(all, path, without.length < points.length ? without
    : [...points, { line, condition: null, hit_count: null, log_message: null, enabled: true, placed: null }]);
}

export const toFile = (path: string, points: readonly Breakpoint[]): DebugFile => ({
  path, points: points.filter(point => point.enabled)
    .map(({ line, condition, hit_count, log_message }) => ({ line, condition, hit_count, log_message })),
});

/** Where line `line` of `before` is in `after`. A line in the changed part stays as near as it can. */
export function movedLine(before: readonly string[], after: readonly string[], line: number): number {
  let top = 0, bottom = 0;
  const shorter = Math.min(before.length, after.length);
  while (top < shorter && before[top] === after[top]) top++;
  while (bottom < shorter - top && before[before.length - 1 - bottom] === after[after.length - 1 - bottom]) bottom++;
  if (line <= top) return line;
  if (line > before.length - bottom) return line + after.length - before.length;
  return Math.max(1, Math.min(line, after.length - bottom));
}

export function movedPoints(points: readonly Breakpoint[], before: string, after: string): readonly Breakpoint[] {
  const old = before.split('\n'), now = after.split('\n');
  return points.map(point => ({ ...point, line: movedLine(old, now, point.line) }));
}

const KEY = 'studio.debugger', MAX_WORKSPACES = 20;
type Store = Pick<Storage, 'getItem' | 'setItem'>;
/** Keeps nothing where the webview has no storage. */
const browserStore = (): Store => globalThis.localStorage ?? { getItem: () => null, setItem: () => {} };

function read(store: Store): [string, DebugSetup][] {
  try {
    const value: unknown = JSON.parse(store.getItem(KEY) ?? '[]');
    return Array.isArray(value) ? value.filter((entry): entry is [string, DebugSetup] => Array.isArray(entry) && typeof entry[0] === 'string') : [];
  } catch { return []; }
}

export function loadSetup(root: string, store: Store = browserStore()): DebugSetup {
  const saved = read(store).find(([key]) => key === root)?.[1];
  if (!saved || typeof saved !== 'object') return EMPTY_SETUP;
  const words = (value: unknown) => typeof value === 'string' && value ? value : null;
  let breakpoints: Breakpoints = {};
  for (const [path, points] of Object.entries(saved.breakpoints ?? {})) {
    if (!Array.isArray(points)) continue;
    breakpoints = withPoints(breakpoints, path, points.filter(point => Number.isInteger(point?.line) && point.line > 0).map(point => ({
      line: point.line, condition: words(point.condition), hit_count: words(point.hit_count), log_message: words(point.log_message),
      enabled: point.enabled !== false, placed: null,
    })));
  }
  return {
    breakpoints,
    watches: Array.isArray(saved.watches) ? saved.watches.filter(item => typeof item === 'string').slice(0, 50) : [],
    errors: saved.errors === 'none' || saved.errors === 'all' ? saved.errors : 'uncaught',
  };
}

export function saveSetup(root: string, setup: DebugSetup, store: Store = browserStore()) {
  const rest = read(store).filter(([key]) => key !== root);
  const breakpoints = Object.fromEntries(Object.entries(setup.breakpoints).map(([path, points]) => [path, points.map(point => ({ ...point, placed: null }))]));
  const entry: [string, DebugSetup] = [root, { breakpoints, watches: setup.watches, errors: setup.errors }];
  try { store.setItem(KEY, JSON.stringify([entry, ...rest].slice(0, MAX_WORKSPACES))); } catch { /* storage is full or off: nothing is kept */ }
}
