import { get, readonly, writable } from 'svelte/store';
import type { Action } from '../ipc/generated/Action';
import type { DebugCommand } from '../ipc/generated/DebugCommand';
import type { DebugErrors } from '../ipc/generated/DebugErrors';
import type { DebugFrame } from '../ipc/generated/DebugFrame';
import type { DebugScope } from '../ipc/generated/DebugScope';
import type { DebugVariable } from '../ipc/generated/DebugVariable';
import type { StudioEvent } from '../ipc/generated/StudioEvent';
import type { Value } from '../ipc/generated/Value';
import { EMPTY_SETUP, loadSetup, movedPoints, saveSetup, toFile, toggled, withPoints, type BreakpointChange, type Breakpoints } from './breakpoints';

export interface Watch { readonly expression: string; readonly value: DebugVariable | null; readonly error: string | null }

export interface DebugView {
  readonly phase: 'off' | 'starting' | 'running' | 'stopped';
  readonly jobId: string | null;
  /** Why it stopped: `breakpoint`, `step`, `pause`, `entry` or `exception`. */
  readonly reason: string;
  readonly text: string | null;
  /** Counts the stops. References to variables hold for one stop. */
  readonly stop: number;
  readonly frames: readonly DebugFrame[];
  readonly frameId: number | null;
  readonly scopes: readonly DebugScope[];
  /** A file was edited after the program started, so its lines may differ. */
  readonly stale: boolean;
  readonly breakpoints: Breakpoints;
  readonly watches: readonly Watch[];
  readonly errors: DebugErrors;
}

type Call = (action: Action) => Promise<Value>;
type DebugEvent = Extract<StudioEvent, { kind: 'debug_stopped' | 'debug_placed' | 'job_finished' }>;
const IDLE = { phase: 'off', jobId: null, reason: '', text: null, frames: [], frameId: null, scopes: [], stale: false } as const;
const PAUSED = { reason: '', text: null, frames: [], frameId: null, scopes: [] } as const;
const message = (error: unknown) => error instanceof Error ? error.message : 'The debugger did not answer.';

function expect<K extends Value['kind']>(value: Value, kind: K): Extract<Value, { kind: K }> {
  if (value.kind !== kind) throw new Error('Studio received an unexpected response.');
  return value as Extract<Value, { kind: K }>;
}

/** The debugger of the open workspace: its breakpoints, and the program that runs in it. */
export class Debugger {
  private readonly store = writable<DebugView>({ ...IDLE, stop: 0, breakpoints: {}, watches: [], errors: 'uncaught' });
  readonly state = readonly(this.store);
  private root: string | null = null;
  /** Events that came before the reply that names the program. */
  private early: DebugEvent[] = [];

  constructor(private call: Call, private report: (error: unknown) => void) {}

  get view() { return get(this.store); }
  private set(change: Partial<DebugView>) { this.store.update(view => ({ ...view, ...change })); }

  openWorkspace(root: string | null) {
    if (root === this.root) return;
    this.root = root;
    const setup = root ? loadSetup(root) : EMPTY_SETUP;
    this.set({ ...IDLE, breakpoints: setup.breakpoints, errors: setup.errors, watches: setup.watches.map(expression => ({ expression, value: null, error: null })) });
  }

  private save() {
    const { breakpoints, watches, errors } = this.view;
    if (this.root) saveSetup(this.root, { breakpoints, errors, watches: watches.map(watch => watch.expression) });
  }

  private get isLive() { return this.view.phase === 'running' || this.view.phase === 'stopped'; }

  private async change(breakpoints: Breakpoints, path: string) {
    this.set({ breakpoints });
    this.save();
    if (this.isLive) await this.call({ kind: 'debug_breakpoints', file: toFile(path, breakpoints[path] ?? []) });
  }

  toggle(path: string, line: number) { return this.change(toggled(this.view.breakpoints, path, line), path); }

  update(path: string, line: number, change: BreakpointChange) {
    const points = (this.view.breakpoints[path] ?? []).map(point => point.line === line ? { ...point, ...change, placed: null } : point);
    return this.change(withPoints(this.view.breakpoints, path, points), path);
  }

  async removeAll() {
    const paths = Object.keys(this.view.breakpoints);
    this.set({ breakpoints: {} });
    this.save();
    if (this.isLive) for (const path of paths) await this.call({ kind: 'debug_breakpoints', file: { path, points: [] } });
  }

  /** Keeps breakpoints at their code when the text of a file changes. */
  edited(path: string, before: string, after: string) {
    if (before === after) return;
    const { breakpoints, phase, stale } = this.view;
    if (phase !== 'off' && !stale && path.endsWith('.adesh')) this.set({ stale: true });
    const points = breakpoints[path];
    if (!points) return;
    this.set({ breakpoints: withPoints(breakpoints, path, movedPoints(points, before, after)) });
    this.save();
  }

  /** `to` is null for a deleted file or folder. */
  moved(from: string, to: string | null) {
    const entries = Object.entries(this.view.breakpoints).flatMap(([path, points]) => {
      if (path !== from && !path.startsWith(`${from}/`)) return [[path, points] as const];
      return to === null ? [] : [[to + path.slice(from.length), points] as const];
    });
    this.set({ breakpoints: Object.fromEntries(entries) });
    this.save();
  }

  async setErrors(errors: DebugErrors) {
    this.set({ errors });
    this.save();
    if (this.isLive) await this.call({ kind: 'debug_errors', errors });
  }

  async start(documentId: string, version: number, args: string[], stopOnEntry: boolean): Promise<string> {
    const { breakpoints, errors } = this.view;
    this.early = [];
    this.set({ ...IDLE, phase: 'starting' });
    try {
      const { job_id } = expect(await this.call({ kind: 'debug_start', document_id: documentId, version, options: { args, stop_on_entry: stopOnEntry, errors,
        files: Object.entries(breakpoints).map(([path, points]) => toFile(path, points)).filter(file => file.points.length > 0) } }), 'job');
      this.set({ phase: 'running', jobId: job_id });
      for (const event of this.early.splice(0)) this.handle(event);
      return job_id;
    } catch (error) { this.end(); throw error; }
  }

  handle(event: DebugEvent) {
    const view = this.view;
    if (view.phase === 'starting') { if (this.early.length < 10_000) this.early.push(event); return; }
    if (view.phase === 'off' || event.job_id !== view.jobId) return;
    if (event.kind === 'job_finished') this.end();
    else if (event.kind === 'debug_placed') {
      const { path, wanted, line, verified, message } = event;
      const points = view.breakpoints[path]?.map(point => point.line === wanted ? { ...point, placed: { line, verified, message } } : point);
      if (points) this.set({ breakpoints: withPoints(view.breakpoints, path, points) });
    } else {
      this.set({ ...PAUSED, phase: 'stopped', reason: event.reason, text: event.text, stop: view.stop + 1 });
      void this.look().catch(error => { if (this.view.phase === 'stopped') this.report(error); });
    }
  }

  private end() {
    const { breakpoints, watches } = this.view;
    this.set({ ...IDLE, watches: watches.map(({ expression }) => ({ expression, value: null, error: null })),
      breakpoints: Object.fromEntries(Object.entries(breakpoints).map(([path, points]) => [path, points.map(point => ({ ...point, placed: null }))])) });
  }

  private async look() {
    const { stop } = this.view;
    const { frames } = expect(await this.call({ kind: 'debug_frames' }), 'debug_frames');
    if (this.view.stop !== stop || this.view.phase !== 'stopped') return;
    this.set({ frames });
    const frame = frames.find(frame => frame.path) ?? frames[0];
    if (frame) await this.selectFrame(frame.id);
  }

  async selectFrame(frameId: number) {
    const { stop } = this.view;
    this.set({ frameId, scopes: [] });
    const { scopes } = expect(await this.call({ kind: 'debug_scopes', frame_id: frameId }), 'debug_scopes');
    if (this.view.stop !== stop || this.view.frameId !== frameId) return;
    this.set({ scopes });
    for (const { expression } of this.view.watches) await this.refresh(expression);
  }

  private async refresh(expression: string) {
    const { stop, frameId, phase } = this.view;
    if (phase !== 'stopped' || frameId === null) return;
    let result: Watch;
    try { result = { expression, value: await this.evaluate(expression), error: null }; }
    catch (error) { result = { expression, value: null, error: message(error) }; }
    const view = this.view;
    if (view.stop === stop && view.frameId === frameId) this.set({ watches: view.watches.map(watch => watch.expression === expression ? result : watch) });
  }

  async addWatch(expression: string) {
    const text = expression.trim();
    if (!text || this.view.watches.some(watch => watch.expression === text)) return;
    if (this.view.watches.length >= 50) throw new Error('Studio watches at most 50 expressions.');
    this.set({ watches: [...this.view.watches, { expression: text, value: null, error: null }] });
    this.save();
    await this.refresh(text);
  }

  removeWatch(expression: string) {
    this.set({ watches: this.view.watches.filter(watch => watch.expression !== expression) });
    this.save();
  }

  async control(command: DebugCommand) {
    const before = this.view;
    if (command === 'pause' ? before.phase !== 'running' : before.phase !== 'stopped') return;
    // The answer can come after the next stop.
    if (command !== 'pause') this.set({ ...PAUSED, phase: 'running' });
    try { await this.call({ kind: 'debug_control', command }); }
    catch (error) { if (this.isLive && this.view.stop === before.stop) this.set(before); throw error; }
  }

  async variables(reference: number, start = 0, count = 100): Promise<DebugVariable[]> {
    return expect(await this.call({ kind: 'debug_variables', reference, start, count }), 'debug_variables').variables;
  }

  async setVariable(reference: number, name: string, value: string): Promise<DebugVariable> {
    const { variable } = expect(await this.call({ kind: 'debug_set_variable', reference, name, value }), 'debug_variable');
    void (async () => { for (const { expression } of this.view.watches) await this.refresh(expression); })();
    return variable;
  }

  /** `hover` refuses an expression that could change the program. */
  async evaluate(expression: string, hover = false): Promise<DebugVariable> {
    const { frameId } = this.view;
    if (frameId === null) throw new Error('The program is not stopped.');
    return expect(await this.call({ kind: 'debug_evaluate', expression, frame_id: frameId, hover }), 'debug_variable').variable;
  }
}
