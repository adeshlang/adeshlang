import type { MemoryCategories } from '../ipc/generated/MemoryCategories';
import type { TraceStep } from '../ipc/generated/TraceStep';

export function formatBytes(bytes: number): string {
  const abs = Math.abs(bytes);
  const sign = bytes < 0 ? '-' : '';
  if (abs < 1024) return `${sign}${abs} B`;
  if (abs < 1024 * 1024) return `${sign}${(abs / 1024).toFixed(abs >= 10240 ? 1 : 2)} KiB`;
  return `${sign}${(abs / (1024 * 1024)).toFixed(2)} MiB`;
}

export function formatDeltaBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  return bytes > 0 ? `+${formatBytes(bytes)}` : formatBytes(bytes);
}

export function formatUs(us: number): string {
  if (us < 1000) return `${us} µs`;
  if (us < 1_000_000) return `${(us / 1000).toFixed(us >= 10_000 ? 1 : 2)} ms`;
  return `${(us / 1_000_000).toFixed(2)} s`;
}

export function formatHexOffset(offset: number): string {
  return `0x${offset.toString(16).toUpperCase().padStart(2, '0')}`;
}

export function eventLabel(event: string): string {
  switch (event) {
    case 'assign': return 'SET';
    case 'branch': return 'BR';
    case 'loop': return 'LOOP';
    case 'call': return 'CALL';
    case 'return': return 'RET';
    case 'alloc': return 'MEM';
    case 'error': return 'ERR';
    default: return 'STEP';
  }
}

export function categoryColor(category: string): string {
  switch (category) {
    case 'atomic': return '#f5a85d';
    case 'pointer': return '#79d8ff';
    case 'size': return '#7ee787';
    case 'meta': return '#d2a8ff';
    case 'tag': return '#f2cc60';
    case 'payload': return '#a8c7ff';
    default: return '#8a949d';
  }
}

export interface StepFilter {
  query: string;
  event: string;
  fn: string;
  changedOnly: boolean;
  errorsOnly: boolean;
}

export function filterSteps(steps: readonly TraceStep[], filter: StepFilter): TraceStep[] {
  const q = filter.query.trim().toLowerCase();
  return steps.filter(step => {
    if (filter.errorsOnly && step.event !== 'error' && !step.error) return false;
    if (filter.changedOnly && step.changes.length === 0) return false;
    if (filter.event !== 'all' && step.event !== filter.event) return false;
    if (filter.fn !== 'all' && step.function !== filter.fn) return false;
    if (!q) return true;
    return (
      step.source_line.toLowerCase().includes(q)
      || step.function.toLowerCase().includes(q)
      || String(step.line).includes(q)
      || step.changes.some(c => c.name.toLowerCase().includes(q))
      || step.variables.some(v => v.name.toLowerCase().includes(q))
    );
  });
}

export interface LineHeat {
  line: number;
  count: number;
  totalUs: number;
  hasError: boolean;
}

export function computeLineHeat(steps: readonly TraceStep[]): LineHeat[] {
  const map = new Map<number, LineHeat>();
  for (const step of steps) {
    if (!step.line) continue;
    const prev = map.get(step.line);
    if (prev) {
      prev.count += 1;
      prev.totalUs += step.delta_us;
      prev.hasError = prev.hasError || step.event === 'error' || !!step.error;
    } else {
      map.set(step.line, {
        line: step.line,
        count: 1,
        totalUs: step.delta_us,
        hasError: step.event === 'error' || !!step.error,
      });
    }
  }
  return [...map.values()].sort((a, b) => a.line - b.line);
}

export interface ChartSeriesPoint {
  stepIndex: number;
  x: number;
  y: number;
  value: number;
}

export function buildAreaPath(
  values: readonly number[],
  width: number,
  height: number,
  pad = 10,
): { linePath: string; areaPath: string; maxValue: number; points: ChartSeriesPoint[] } {
  const safeW = Math.max(10, width - pad * 2);
  const safeH = Math.max(10, height - pad * 2);
  const maxValue = Math.max(1, ...values);
  if (values.length === 0) {
    return { linePath: '', areaPath: '', maxValue: 0, points: [] };
  }
  const points: ChartSeriesPoint[] = values.map((v, i) => {
    const x = values.length === 1 ? pad + safeW / 2 : pad + (i / (values.length - 1)) * safeW;
    const y = pad + safeH - (v / maxValue) * safeH;
    return { stepIndex: i, x, y, value: v };
  });
  const linePath = points.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  const baseY = (pad + safeH).toFixed(1);
  const areaPath = `${linePath} L${points[points.length - 1].x.toFixed(1)},${baseY} L${points[0].x.toFixed(1)},${baseY} Z`;
  return { linePath, areaPath, maxValue, points };
}

export interface CategorySlice {
  key: string;
  label: string;
  bytes: number;
  pct: number;
  color: string;
}

export function buildCategorySlices(cat: MemoryCategories): CategorySlice[] {
  const entries: [string, string, number, string][] = [
    ['array', 'Arrays', cat.array_memory, '#79d8ff'],
    ['string', 'Strings', cat.string_memory, '#9ee8a1'],
    ['object', 'Objects / Instances', cat.object_memory, '#f5a85d'],
    ['stack', 'Stack Frames', cat.stack_memory, '#d2a8ff'],
    ['static', 'Static Data', cat.static_data, '#f2cc60'],
    ['fn_meta', 'Function Metadata', cat.function_metadata, '#f49bc6'],
    ['type_meta', 'Type Metadata', cat.type_metadata, '#a8c7ff'],
    ['sym_meta', 'Symbol Metadata', cat.symbol_metadata, '#8a949d'],
  ];
  const nonZero = entries.filter(([, , b]) => b > 0);
  const total = Math.max(1, nonZero.reduce((sum, [, , b]) => sum + b, 0));
  return nonZero
    .sort((a, b) => b[2] - a[2])
    .map(([key, label, bytes, color]) => ({
      key,
      label,
      bytes,
      pct: (bytes / total) * 100,
      color,
    }));
}

export function buildHeaderSegments(
  fields: readonly { name: string; offset: number; size: number; category: string }[],
  totalBytes: number,
): { name: string; offset: number; size: number; category: string; widthPct: number; color: string }[] {
  const sum = fields.reduce((acc, f) => acc + Math.max(1, f.size), 0);
  const denom = Math.max(1, totalBytes, sum);
  return fields.map(f => ({
    ...f,
    widthPct: Math.max(6, (Math.max(1, f.size) / denom) * 100),
    color: categoryColor(f.category),
  }));
}

export function cumulativeOutputAt(steps: readonly TraceStep[], stepIndex: number): string {
  const end = Math.min(steps.length - 1, Math.max(-1, stepIndex));
  let out = '';
  for (let i = 0; i <= end; i += 1) {
    out += steps[i].output;
  }
  return out;
}

export interface ComplexityEstimate {
  time: string;
  timeBasis: string;
  space: string;
  spaceBasis: string;
  maxLineHits: number;
  loopSteps: number;
  branchSteps: number;
  callSteps: number;
  peakBytes: number;
  headerOverheadPct: number;
}

export function estimateComplexity(
  steps: readonly TraceStep[],
  peakDepth: number,
  peakBytes: number,
  headerBytesTotal: number,
  payloadBytesTotal: number,
): ComplexityEstimate {
  let maxLineHits = 0;
  let loopSteps = 0;
  let branchSteps = 0;
  let callSteps = 0;
  const lineHits = new Map<number, number>();
  const fnCalls = new Map<string, number>();

  for (const s of steps) {
    if (s.line > 0) {
      const next = (lineHits.get(s.line) ?? 0) + 1;
      lineHits.set(s.line, next);
      if (next > maxLineHits) maxLineHits = next;
    }
    if (s.event === 'loop') loopSteps += 1;
    if (s.event === 'branch') branchSteps += 1;
    if (s.event === 'call') {
      callSteps += 1;
      fnCalls.set(s.function, (fnCalls.get(s.function) ?? 0) + 1);
    }
  }

  const maxFnCalls = Math.max(0, ...fnCalls.values());
  const distinctLines = Math.max(1, lineHits.size);
  const ratio = steps.length / distinctLines;

  let time = 'O(1)';
  let timeBasis = `Linear straight-line flow (${steps.length} steps across ${distinctLines} lines).`;
  if (peakDepth >= 8 && maxFnCalls >= 8) {
    time = 'O(2ⁿ) / O(n²)';
    timeBasis = `Recursive fan-out suspected: peak depth ${peakDepth}, max calls ${maxFnCalls}×.`;
  } else if (loopSteps >= 2 && maxLineHits >= 6 && ratio >= 4) {
    time = 'O(n²)';
    timeBasis = `Repeated loop body (${maxLineHits}× hottest line, ${loopSteps} loop checks).`;
  } else if (loopSteps > 0 || maxLineHits >= 3) {
    time = 'O(n)';
    timeBasis = `Single iteration pattern (${maxLineHits}× hottest line, ${loopSteps} loop checks).`;
  } else if (callSteps > 0 && peakDepth >= 3) {
    time = 'O(depth)';
    timeBasis = `Call chain of depth ${peakDepth} with ${callSteps} calls.`;
  }

  let space = 'O(1)';
  let spaceBasis = `Bounded footprint (peak ${formatBytes(peakBytes)}, depth ${peakDepth}).`;
  if (peakDepth >= 6) {
    space = 'O(n) stack';
    spaceBasis = `Call stack grew to ${peakDepth} frames (~${formatBytes(peakDepth * 128)}).`;
  } else if (payloadBytesTotal >= 64 || peakBytes >= 256) {
    space = 'O(n) heap';
    spaceBasis = `Dynamic structures reached ${formatBytes(peakBytes)} peak variables.`;
  }

  const totalStruct = headerBytesTotal + payloadBytesTotal;
  const headerOverheadPct = totalStruct > 0 ? (headerBytesTotal / totalStruct) * 100 : 0;

  return {
    time,
    timeBasis,
    space,
    spaceBasis,
    maxLineHits,
    loopSteps,
    branchSteps,
    callSteps,
    peakBytes,
    headerOverheadPct,
  };
}

export function findNextMemoryStepIndex(steps: readonly TraceStep[], fromIndex: number): number {
  for (let i = Math.max(0, fromIndex + 1); i < steps.length; i += 1) {
    if (steps[i].memory.delta_bytes !== 0 || steps[i].memory.delta_allocs !== 0 || steps[i].event === 'alloc') {
      return i;
    }
  }
  return -1;
}

export function computeLineMemoryDeltas(steps: readonly TraceStep[]): Map<number, number> {
  const map = new Map<number, number>();
  for (const s of steps) {
    if (!s.line || s.memory.delta_bytes === 0) continue;
    map.set(s.line, (map.get(s.line) ?? 0) + s.memory.delta_bytes);
  }
  return map;
}

