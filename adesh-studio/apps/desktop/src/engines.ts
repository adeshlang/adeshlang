import type { RunMode } from './ipc/generated/RunMode';

/** The engines that run a program directly. The interpreter is first because the language reference is tested against it. */
export const ENGINES: readonly { readonly mode: RunMode; readonly label: string }[] = [
  { mode: 'interpreter', label: 'Interpreter' },
  { mode: 'native_jit', label: 'Cranelift JIT' },
  { mode: 'adesh_jit', label: 'Adesh JIT' },
];

export interface EngineResult {
  readonly mode: RunMode;
  readonly label: string;
  readonly phase: 'waiting' | 'running' | 'done';
  readonly stdout: string;
  readonly stderr: string;
  readonly exitCode: number | null;
  readonly wallMs: number;
  /** Set when the run did not end on its own, so its output says nothing about the engine. */
  readonly interrupted: 'cancelled' | 'timed out' | 'output limit' | null;
}

export interface EngineComparison { readonly path: string; readonly results: readonly EngineResult[] }

export function waitingResults(): EngineResult[] {
  return ENGINES.map(engine => ({ ...engine, phase: 'waiting', stdout: '', stderr: '', exitCode: null, wallMs: 0, interrupted: null }));
}

export interface Verdict {
  readonly kind: 'pending' | 'agree' | 'differ' | 'incomplete';
  readonly summary: string;
  /** First stdout line, counted from 1, on which engines disagree. */
  readonly line: number | null;
  /** What each engine printed on that line; null means its output had ended. */
  readonly values: readonly (string | null)[];
}

/** Compares stdout and the exit code. Stderr is not compared: wording of diagnostics is not part of the language. */
export function verdict(results: readonly EngineResult[]): Verdict {
  const none = { line: null, values: [] };
  if (results.some(r => r.phase !== 'done')) return { kind: 'pending', summary: 'Running…', ...none };
  const interrupted = results.find(r => r.interrupted);
  if (interrupted) return { kind: 'incomplete', summary: `${interrupted.label}: ${interrupted.interrupted}. Engines cannot be compared.`, ...none };
  const outputs = results.map(r => r.stdout.split('\n'));
  const length = Math.max(...outputs.map(o => o.length));
  for (let i = 0; i < length; i++) {
    const values = outputs.map(o => o[i] ?? null);
    if (values.some(v => v !== values[0])) return { kind: 'differ', summary: `Output differs at line ${i + 1}`, line: i + 1, values };
  }
  const codes = new Set(results.map(r => r.exitCode));
  if (codes.size > 1) return { kind: 'differ', summary: 'Same output, different exit codes', ...none };
  return { kind: 'agree', summary: codes.has(0) ? 'All engines agree' : `All engines agree: exit code ${results[0].exitCode}`, ...none };
}
