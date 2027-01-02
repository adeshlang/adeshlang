import { describe, expect, it } from 'vitest';
import {
  buildAreaPath,
  buildCategorySlices,
  buildHeaderSegments,
  computeLineHeat,
  computeLineMemoryDeltas,
  cumulativeOutputAt,
  estimateComplexity,
  filterSteps,
  findNextMemoryStepIndex,
  formatBytes,
  formatDeltaBytes,
  formatHexOffset,
  formatUs,
} from './traceHelpers';
import type { TraceStep } from '../ipc/generated/TraceStep';

const mkStep = (overrides: Partial<TraceStep> = {}): TraceStep => ({
  index: 0,
  event: 'line',
  file: 'main.adesh',
  line: 1,
  col: 1,
  statement_kind: 'expr',
  source_line: 'let x = 1',
  function: 'main',
  depth: 1,
  stack: [{ name: 'main', file: 'main.adesh', line: 1 }],
  elapsed_us: 10,
  delta_us: 10,
  variables: [],
  changes: [],
  output: '',
  error: null,
  memory: {
    total_variable_bytes: 8,
    heap_memory: 0,
    stack_memory: 128,
    array_memory: 0,
    string_memory: 0,
    object_memory: 0,
    active_shared: 0,
    active_unique: 0,
    active_weak: 0,
    scope_count: 1,
    total_allocs: 0,
    delta_bytes: 8,
    delta_allocs: 0,
  },
  ...overrides,
});

describe('traceHelpers', () => {
  it('formats bytes, deltas, durations, and hex offsets', () => {
    expect(formatBytes(48)).toBe('48 B');
    expect(formatBytes(2048)).toBe('2.00 KiB');
    expect(formatDeltaBytes(16)).toBe('+16 B');
    expect(formatDeltaBytes(-8)).toBe('-8 B');
    expect(formatDeltaBytes(0)).toBe('0 B');
    expect(formatUs(250)).toBe('250 µs');
    expect(formatUs(1500)).toBe('1.50 ms');
    expect(formatHexOffset(0)).toBe('0x00');
    expect(formatHexOffset(48)).toBe('0x30');
  });

  it('filters steps by event, function, changed-only, errors, and query', () => {
    const steps = [
      mkStep({ index: 0, event: 'assign', line: 2, source_line: 'let alpha = 5', changes: [{ kind: 'added', name: 'alpha', scope: 'local', type_name: 'i64', old_value: null, new_value: '5', delta_bytes: 8 }] }),
      mkStep({ index: 1, event: 'branch', line: 3, function: 'helper', source_line: 'if alpha > 0' }),
      mkStep({ index: 2, event: 'error', line: 4, error: 'boom', source_line: 'throw err' }),
    ];
    expect(filterSteps(steps, { query: '', event: 'all', fn: 'all', changedOnly: true, errorsOnly: false }).map(s => s.index)).toEqual([0]);
    expect(filterSteps(steps, { query: '', event: 'all', fn: 'all', changedOnly: false, errorsOnly: true }).map(s => s.index)).toEqual([2]);
    expect(filterSteps(steps, { query: 'alpha', event: 'branch', fn: 'helper', changedOnly: false, errorsOnly: false }).map(s => s.index)).toEqual([1]);
  });

  it('computes line heat and cumulative output', () => {
    const steps = [
      mkStep({ line: 5, delta_us: 10, output: 'hi ' }),
      mkStep({ line: 5, delta_us: 25, output: 'there' }),
      mkStep({ line: 7, delta_us: 5, event: 'error', error: 'bad' }),
    ];
    expect(computeLineHeat(steps)).toEqual([
      { line: 5, count: 2, totalUs: 35, hasError: false },
      { line: 7, count: 1, totalUs: 5, hasError: true },
    ]);
    expect(cumulativeOutputAt(steps, 0)).toBe('hi ');
    expect(cumulativeOutputAt(steps, 1)).toBe('hi there');
  });

  it('builds valid SVG area paths, category slices, and header segments', () => {
    const chart = buildAreaPath([10, 50, 25], 200, 80, 10);
    expect(chart.points.length).toBe(3);
    expect(chart.maxValue).toBe(50);
    expect(chart.linePath.startsWith('M')).toBe(true);
    expect(chart.areaPath.endsWith('Z')).toBe(true);

    const slices = buildCategorySlices({
      compiler_memory: 0, runtime_memory: 100, heap_memory: 100, stack_memory: 128,
      static_data: 0, object_memory: 0, array_memory: 72, string_memory: 28,
      function_metadata: 0, type_metadata: 0, symbol_metadata: 0,
    });
    expect(slices[0].key).toBe('stack');
    expect(Math.round(slices.reduce((a, s) => a + s.pct, 0))).toBe(100);

    const segs = buildHeaderSegments([
      { name: 'ref_count', offset: 0, size: 8, category: 'atomic' },
      { name: 'drop_fn', offset: 8, size: 8, category: 'pointer' },
    ], 16);
    expect(segs.length).toBe(2);
    expect(segs[0].color).toBe('#f5a85d');
  });

  it('estimates time/space complexity and finds next memory step', () => {
    const steps = [
      mkStep({ index: 0, event: 'assign', line: 1, memory: { ...mkStep().memory, delta_bytes: 0 } }),
      mkStep({ index: 1, event: 'loop', line: 3, memory: { ...mkStep().memory, delta_bytes: 20 } }),
      mkStep({ index: 2, event: 'loop', line: 3, memory: { ...mkStep().memory, delta_bytes: 0 } }),
      mkStep({ index: 3, event: 'loop', line: 3, memory: { ...mkStep().memory, delta_bytes: -8 } }),
    ];
    const cx = estimateComplexity(steps, 2, 120, 48, 72);
    expect(cx.time).toBe('O(n)');
    expect(cx.maxLineHits).toBe(3);
    expect(cx.headerOverheadPct).toBeCloseTo(40, 0);
    expect(findNextMemoryStepIndex(steps, 0)).toBe(1);
    expect(findNextMemoryStepIndex(steps, 1)).toBe(3);
    expect(computeLineMemoryDeltas(steps).get(3)).toBe(12);
  });
});
