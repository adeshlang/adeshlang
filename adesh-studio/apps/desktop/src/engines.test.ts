import { describe, expect, it } from 'vitest';
import { verdict, waitingResults, type EngineResult } from './engines';

const results = (...overrides: Partial<EngineResult>[]) => waitingResults().map((r, i) => ({ ...r, phase: 'done' as const, exitCode: 0, stdout: '1\n2\n', ...overrides[i] }));

describe('engine verdict', () => {
  it('agrees on equal output, whatever stderr says', () => {
    expect(verdict(results({ stderr: 'note' })).kind).toBe('agree');
    expect(verdict(results({ exitCode: 1 }, { exitCode: 1 }, { exitCode: 1 })).summary).toContain('exit code 1');
  });
  it('points at the first different line, including output that ends early', () => {
    expect(verdict(results({}, { stdout: '1\n3\n' }))).toMatchObject({ kind: 'differ', line: 2, values: ['2', '3', '2'] });
    expect(verdict(results({}, {}, { stdout: '1' }))).toMatchObject({ kind: 'differ', line: 2, values: ['2', '2', null] });
  });
  it('reports different exit codes', () => { expect(verdict(results({}, { exitCode: 101 }))).toMatchObject({ kind: 'differ', line: null }); });
  it('draws no conclusion from unfinished or interrupted runs', () => {
    expect(verdict(waitingResults()).kind).toBe('pending');
    expect(verdict(results({}, { stdout: '', interrupted: 'timed out' })).kind).toBe('incomplete');
  });
});
