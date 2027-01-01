/**
 * Prints HIR statements from a control-flow graph as source-like text.
 * The compiler writes them in Rust's debug notation. Anything this does not
 * know is shown in that notation, so nothing is hidden or guessed.
 */
type Node =
  | { kind: 'text'; value: string }
  | { kind: 'atom'; value: string }
  | { kind: 'call'; name: string; args: Node[] }
  | { kind: 'struct'; name: string; fields: Map<string, Node> }
  | { kind: 'list'; items: Node[] };

class Unknown extends Error {}

function parse(source: string): Node {
  let at = 0;
  const space = () => { while (source[at] === ' ' || source[at] === '\n') at++; };
  const eat = (c: string) => { space(); if (source[at] !== c) return false; at++; return true; };
  function list(end: string): Node[] {
    const items: Node[] = [];
    while (!eat(end)) {
      items.push(value());
      if (!eat(',')) { if (!eat(end)) throw new Unknown(); break; }
    }
    return items;
  }
  function value(): Node {
    space();
    if (source[at] === '"') {
      const match = /^"(?:[^"\\]|\\.)*"/.exec(source.slice(at));
      if (!match) throw new Unknown();
      at += match[0].length;
      return { kind: 'text', value: match[0] };
    }
    if (eat('[')) return { kind: 'list', items: list(']') };
    if (eat('(')) return { kind: 'list', items: list(')') };
    const word = /^[\w.+-]+/.exec(source.slice(at))?.[0];
    if (!word) throw new Unknown();
    at += word.length;
    if (source[at] === '(') { at++; return { kind: 'call', name: word, args: list(')') }; }
    if (source.startsWith(' {', at)) {
      at += 2;
      const fields = new Map<string, Node>();
      while (!eat('}')) {
        space();
        const name = /^\w+/.exec(source.slice(at))?.[0];
        if (!name) throw new Unknown();
        at += name.length;
        if (!eat(':')) throw new Unknown();
        fields.set(name, value());
        if (!eat(',')) { if (!eat('}')) throw new Unknown(); break; }
      }
      return { kind: 'struct', name: word, fields };
    }
    return { kind: 'atom', value: word };
  }
  const node = value();
  space();
  if (at !== source.length) throw new Unknown();
  return node;
}

const operators: Record<string, string> = {
  Add: '+', Sub: '-', Mul: '*', Div: '/', Mod: '%', Pow: '**', Lt: '<', Le: '<=', Gt: '>', Ge: '>=', Eq: '==', Ne: '!=',
  StrictEq: '===', StrictNe: '!==', And: '&&', Or: '||', NullCoalesce: '??', In: 'in', Instanceof: 'instanceof',
  BitAnd: '&', BitOr: '|', BitXor: '^', ShiftLeft: '<<', ShiftRight: '>>',
};

const name = (node: Node) => {
  if (node.kind !== 'text') throw new Unknown();
  return JSON.parse(node.value) as string;
};
const items = (node: Node) => { if (node.kind !== 'list') throw new Unknown(); return node.items; };

function expression(node: Node, nested = false): string {
  if (node.kind !== 'call') throw new Unknown();
  const [a, b, c] = node.args;
  switch (`${node.name}/${node.args.length}`) {
    case 'Literal/1': {
      if (a.kind === 'atom') return a.value.toLowerCase();
      if (a.kind !== 'call' || a.args.length !== 1) throw new Unknown();
      const inner = a.args[0];
      if (inner.kind !== 'text' && inner.kind !== 'atom') throw new Unknown();
      return inner.value;
    }
    case 'LoadVar/1': return name(a);
    case 'BinaryOp/3': {
      const operator = b.kind === 'atom' ? operators[b.value] : undefined;
      if (!operator) throw new Unknown();
      const text = `${expression(a, true)} ${operator} ${expression(c, true)}`;
      return nested ? `(${text})` : text;
    }
    case 'UnaryOp/2': {
      const operator = a.kind === 'atom' ? { Neg: '-', Not: '!', BitNot: '~', Typeof: 'typeof ' }[a.value] : undefined;
      if (!operator) throw new Unknown();
      return operator + expression(b, true);
    }
    case 'Call/3': return `${expression(a)}(${items(b).map(x => expression(x)).join(', ')})`;
    case 'MethodCall/3': return `${expression(a, true)}.${name(b)}(${items(c).map(x => expression(x)).join(', ')})`;
    case 'MemberAccess/2': return `${expression(a, true)}.${name(b)}`;
    case 'Index/2': return `${expression(a, true)}[${expression(b)}]`;
    case 'ArrayLiteral/1': return `[${items(a).map(x => expression(x)).join(', ')}]`;
    case 'StoreVar/2': return `${name(a)} = ${expression(b)}`;
    case 'Await/1': return `await ${expression(a, true)}`;
    case 'Move/1': return `move ${expression(a, true)}`;
    default: throw new Unknown();
  }
}

function statement(node: Node): string {
  if (node.kind === 'call' && node.name === 'Expr' && node.args.length === 1) return expression(node.args[0]);
  if (node.kind === 'call' && node.name === 'Return' && node.args.length === 1) {
    const value = node.args[0];
    if (value.kind === 'atom' && value.value === 'None') return 'return';
    if (value.kind === 'call' && value.name === 'Some') return `return ${expression(value.args[0])}`;
  }
  if (node.kind === 'struct' && node.name === 'Let') {
    const field = (key: string) => { const f = node.fields.get(key); if (!f) throw new Unknown(); return f; };
    const init = field('init'), constant = field('is_const'), atomic = node.fields.get('is_atomic');
    const head = `${atomic?.kind === 'atom' && atomic.value === 'true' ? 'atomic ' : ''}${constant.kind === 'atom' && constant.value === 'true' ? 'const' : 'let'} ${name(field('name'))}`;
    if (init.kind === 'atom' && init.value === 'None') return head;
    if (init.kind === 'call' && init.name === 'Some') return `${head} = ${expression(init.args[0])}`;
  }
  if (node.kind === 'struct' && node.name === 'Assign') {
    const target = node.fields.get('target'), value = node.fields.get('value');
    if (target && value) return `${expression(target)} = ${expression(value)}`;
  }
  throw new Unknown();
}

export function statementText(raw: string): string {
  try { return statement(parse(raw)); }
  catch { return raw.replace(/\s+/g, ' '); }
}
