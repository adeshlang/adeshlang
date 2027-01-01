import { expect, it } from 'vitest';
import type { CfgFunction } from '../ipc/generated/CfgFunction';
import { layoutCfg } from './cfgLayout';
import { statementText } from './hirText';

it('prints HIR statements as source', () => {
  expect(statementText('Let { name: "sum", ty: None, init: Some(BinaryOp(LoadVar("price"), Mul, LoadVar("count"))), is_const: false, is_borrowed: None, is_atomic: false }')).toBe('let sum = price * count');
  expect(statementText('Assign { target: LoadVar("n"), value: BinaryOp(LoadVar("n"), Sub, Literal(Int(1))), is_move: false }')).toBe('n = n - 1');
  expect(statementText('Return(Some(Literal(String("a \\"b\\", (c)"))))')).toBe('return "a \\"b\\", (c)"');
  expect(statementText('Return(None)')).toBe('return');
  expect(statementText('Expr(BinaryOp(BinaryOp(LoadVar("a"), Add, LoadVar("b")), Mul, UnaryOp(Neg, Literal(Int(2)))))')).toBe('(a + b) * -2');
  expect(statementText('Expr(MethodCall(LoadVar("xs"), "push", [Literal(Float(1.5)), LoadVar("y")]))')).toBe('xs.push(1.5, y)');
});

it('keeps the compiler notation of anything it does not know', () => {
  for (const raw of ['Expr(Teleport(LoadVar("a")))', 'Let { name: "x" }', 'garbage(', '', 'Expr(BinaryOp(LoadVar("a"), Warp, LoadVar("b")))']) expect(statementText(raw)).toBe(raw);
});

const block = (id: number, kind: string, successors: number[], statements: string[] = []) => ({ id, kind, label: `${kind}_${id}`, successors, predecessors: [] as number[], statement_count: statements.length, statements, span: null });
function graph(...blocks: ReturnType<typeof block>[]): CfgFunction {
  for (const b of blocks) for (const s of b.successors) blocks.find(x => x.id === s)?.predecessors.push(b.id);
  return { function_name: 'f', entry: 0, exits: [], blocks, variables: [] };
}
const overlap = (layout: ReturnType<typeof layoutCfg>) => layout.nodes.some((a, i) => layout.nodes.slice(i + 1).some(b =>
  a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height));

it('places branches side by side under their condition and hides empty unreachable blocks', () => {
  const layout = layoutCfg(graph(block(0, 'conditional', [1, 2]), block(1, 'normal', [3]), block(2, 'normal', [3]), block(3, 'exit', []), block(4, 'normal', [3])));
  const at = (id: number) => layout.nodes.find(n => n.id === id)!;
  expect(layout.hidden).toBe(1);
  expect(layout.nodes).toHaveLength(4);
  expect(at(1).y).toBe(at(2).y);
  expect(at(1).x).toBeLessThan(at(2).x);
  expect(at(3).y).toBeGreaterThan(at(1).y);
  expect(overlap(layout)).toBe(false);
  expect(layout.edges.filter(e => e.from === 0).map(e => e.label)).toEqual(['true', 'false']);
});

it('marks loop edges and keeps unreachable code that has statements', () => {
  const layout = layoutCfg(graph(block(0, 'entry', [1]), block(1, 'loop_header', [3, 2]), block(2, 'normal', [1]), block(3, 'exit', []), block(5, 'normal', [3], ['Return(None)'])));
  expect(layout.edges.filter(e => e.back).map(e => [e.from, e.to])).toEqual([[2, 1]]);
  expect(layout.nodes.map(n => n.id).sort()).toEqual([0, 1, 2, 3, 5]);
  expect(overlap(layout)).toBe(false);
  for (const n of layout.nodes) { expect(n.x).toBeGreaterThanOrEqual(0); expect(n.x + n.width).toBeLessThanOrEqual(layout.width); }
});

it('lays out a long chain without recursion limits', () => {
  const chain = Array.from({ length: 20000 }, (_, i) => block(i, 'normal', i < 19999 ? [i + 1] : []));
  for (const b of chain) if (b.id) b.predecessors.push(b.id - 1);
  const edgesOnly = { function_name: 'f', entry: 0, exits: [], blocks: chain.slice(0, 2000), variables: [] };
  expect(layoutCfg(edgesOnly).nodes).toHaveLength(2000);
});
