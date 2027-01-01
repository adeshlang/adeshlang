import type { CfgFunction } from '../ipc/generated/CfgFunction';
import { statementText } from './hirText';

export const CHAR_WIDTH = 6.7;
export const LINE_HEIGHT = 16;
export const HEADER_HEIGHT = 20;
const MIN_WIDTH = 96, MAX_CHARS = 46, MAX_LINES = 8;
const GAP_X = 34, GAP_Y = 42, MARGIN = 26;

export interface CfgNode {
  readonly id: number; readonly title: string; readonly kind: string;
  readonly lines: readonly { readonly text: string; readonly raw: string }[];
  /** Statements beyond the ones drawn. */
  readonly more: number;
  readonly x: number; readonly y: number; readonly width: number; readonly height: number;
}
export interface CfgEdge { readonly from: number; readonly to: number; readonly label: string; readonly back: boolean; readonly path: string }
export interface CfgLayout {
  readonly nodes: readonly CfgNode[]; readonly edges: readonly CfgEdge[];
  readonly width: number; readonly height: number;
  /** Blocks without statements that no path reaches; the compiler makes them after a return. */
  readonly hidden: number;
}

const clip = (text: string) => text.length > MAX_CHARS ? `${text.slice(0, MAX_CHARS - 1)}…` : text;

/** Layers a control-flow graph from its entry. Edges that close a loop are drawn on the right. */
export function layoutCfg(fn: CfgFunction): CfgLayout {
  const byId = new Map(fn.blocks.map(b => [b.id, b]));
  const successors = (id: number) => (byId.get(id)?.successors ?? []).filter(s => byId.has(s));

  // Depth-first search finds the loops: an edge to a block still on the stack.
  const state = new Map<number, 'open' | 'done'>(), order: number[] = [], back = new Set<string>();
  const visit = (root: number) => {
    const stack: { id: number; next: number }[] = [{ id: root, next: 0 }];
    state.set(root, 'open');
    while (stack.length) {
      const top = stack[stack.length - 1], next = successors(top.id)[top.next++];
      if (next === undefined) { state.set(top.id, 'done'); order.push(top.id); stack.pop(); }
      else if (!state.has(next)) { state.set(next, 'open'); stack.push({ id: next, next: 0 }); }
      else if (state.get(next) === 'open') back.add(`${top.id}>${next}`);
    }
  };
  if (byId.has(fn.entry)) visit(fn.entry);
  const reached = new Set(state.keys());
  const empty = fn.blocks.filter(b => !reached.has(b.id) && b.statement_count === 0);
  const dropped = new Set(empty.map(b => b.id));
  for (const block of fn.blocks) if (!state.has(block.id) && !dropped.has(block.id)) { const before = order.length; visit(block.id); order.push(...order.splice(0, before)); }
  const shown = order.filter(id => !dropped.has(id)).reverse();

  const layer = new Map<number, number>();
  for (const id of shown) {
    const level = layer.get(id) ?? 0;
    layer.set(id, level);
    for (const next of successors(id)) if (!back.has(`${id}>${next}`) && !dropped.has(next)) layer.set(next, Math.max(layer.get(next) ?? 0, level + 1));
  }
  const rows: number[][] = [];
  for (const id of shown) (rows[layer.get(id)!] ??= []).push(id);

  const size = new Map(shown.map(id => {
    const block = byId.get(id)!;
    const lines = block.statements.slice(0, MAX_LINES).map(raw => ({ text: clip(statementText(raw)), raw }));
    const more = Math.max(0, block.statement_count - lines.length);
    const title = block.label || block.kind;
    const chars = Math.max(title.length + 6, ...lines.map(l => l.text.length));
    return [id, { title, lines, more, width: Math.max(MIN_WIDTH, Math.ceil(chars * CHAR_WIDTH) + 20), height: HEADER_HEIGHT + (lines.length + (more ? 1 : 0)) * LINE_HEIGHT + (lines.length ? 8 : 2) }];
  }));

  // Order each row by the centre of the blocks above it; ties keep the compiler's order.
  const centre = new Map<number, number>(), nodes: CfgNode[] = [];
  const predecessors = (id: number) => byId.get(id)!.predecessors.filter(p => centre.has(p));
  let y = MARGIN, left = 0, right = 0;
  for (const row of rows.filter(Boolean)) {
    const wanted = new Map(row.map((id, i) => {
      const above = predecessors(id);
      const branch = above.length === 1 ? successors(above[0]).indexOf(id) * 0.01 : 0;
      return [id, above.length ? above.reduce((sum, p) => sum + centre.get(p)!, 0) / above.length + branch : i];
    }));
    row.sort((a, b) => wanted.get(a)! - wanted.get(b)!);
    const total = row.reduce((sum, id) => sum + size.get(id)!.width, 0) + GAP_X * (row.length - 1);
    let x = row.reduce((sum, id) => sum + wanted.get(id)!, 0) / row.length - total / 2, tallest = 0;
    if (y === MARGIN) x = -total / 2;
    for (const id of row) {
      const { title, lines, more, width, height } = size.get(id)!;
      nodes.push({ id, title, lines, more, kind: byId.get(id)!.kind, x, y, width, height });
      centre.set(id, x + width / 2);
      left = Math.min(left, x); right = Math.max(right, x + width);
      x += width + GAP_X; tallest = Math.max(tallest, height);
    }
    y += tallest + GAP_Y;
  }
  const shift = MARGIN - left;
  const placed = new Map(nodes.map(n => [n.id, { ...n, x: n.x + shift }]));
  let outer = right + shift;

  const edges: CfgEdge[] = [];
  for (const from of placed.values()) {
    const targets = successors(from.id).filter(id => placed.has(id));
    targets.forEach((id, i) => {
      const to = placed.get(id)!, isBack = back.has(`${from.id}>${id}`);
      const x1 = from.x + from.width * (i + 1) / (targets.length + 1), y1 = from.y + from.height, x2 = to.x + to.width / 2, y2 = to.y;
      let path: string;
      // A forward edge over several rows also goes around, or it would cross the blocks between.
      const between = [...placed.values()].filter(n => n.y > from.y && n.y < to.y);
      if (isBack || between.some(n => Math.min(x1, x2) < n.x + n.width && Math.max(x1, x2) > n.x)) {
        const span = [from, to, ...[...placed.values()].filter(n => n.y > Math.min(from.y, to.y) && n.y < Math.max(from.y, to.y))];
        const lane = Math.max(...span.map(n => n.x + n.width)) + 14 + edges.filter(e => e.back).length * 8;
        outer = Math.max(outer, lane);
        const sy = from.y + from.height / 2, ty = to.y + (isBack ? HEADER_HEIGHT / 2 : to.height / 2);
        path = `M${from.x + from.width},${sy} H${lane - 8} Q${lane},${sy} ${lane},${sy + Math.sign(ty - sy) * 8} V${ty - Math.sign(ty - sy) * 8} Q${lane},${ty} ${lane - 8},${ty} H${to.x + to.width}`;
      } else path = `M${x1},${y1} C${x1},${y1 + GAP_Y / 2} ${x2},${y2 - GAP_Y / 2} ${x2},${y2}`;
      // The builder lists the taken branch first.
      const branches = from.kind === 'conditional' && targets.length === 2;
      edges.push({ from: from.id, to: id, label: branches ? (i === 0 ? 'true' : 'false') : '', back: isBack, path });
    });
  }
  return { nodes: [...placed.values()], edges, width: outer + MARGIN, height: y - GAP_Y + MARGIN, hidden: empty.length };
}
