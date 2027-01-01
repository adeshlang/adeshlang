export type InlineNode =
  | { kind: 'text'; text: string }
  | { kind: 'strong'; children: InlineNode[] }
  | { kind: 'em'; children: InlineNode[] }
  | { kind: 'code'; text: string };

export type HoverBlock =
  | { kind: 'heading'; level: number; children: InlineNode[] }
  | { kind: 'paragraph'; children: InlineNode[] }
  | { kind: 'list'; items: InlineNode[][]; start?: number }
  | { kind: 'table'; headers: InlineNode[][]; rows: InlineNode[][][]; aligns: Array<'left' | 'center' | 'right'> }
  | { kind: 'code'; lang: string; code: string }
  | { kind: 'hr' };

export interface CodeToken {
  kind: 'plain' | 'comment' | 'string' | 'keyword' | 'bool' | 'number' | 'fn' | 'type' | 'punct';
  text: string;
}

const CODE_KEYWORDS = new Set([
  'fn', 'let', 'mut', 'const', 'var', 'if', 'else', 'for', 'while', 'do', 'loop', 'in',
  'return', 'break', 'continue', 'match', 'switch', 'case', 'default', 'struct', 'enum',
  'impl', 'trait', 'type', 'pub', 'use', 'import', 'export', 'from', 'as', 'async', 'await',
  'try', 'catch', 'finally', 'throw', 'new', 'class', 'extends', 'self', 'super', 'mod',
]);

const CODE_LITERALS = new Set(['true', 'false', 'null', 'nil', 'None', 'Some', 'Ok', 'Err', 'undefined']);

export function tokenizeCode(code: string): CodeToken[] {
  const tokens: CodeToken[] = [];
  const push = (kind: CodeToken['kind'], text: string) => {
    if (!text) return;
    const prev = tokens[tokens.length - 1];
    if (prev && prev.kind === kind) prev.text += text;
    else tokens.push({ kind, text });
  };

  let i = 0;
  const len = code.length;
  while (i < len) {
    const ch = code[i];
    const next = code[i + 1];

    // Line comment
    if (ch === '/' && next === '/') {
      const end = code.indexOf('\n', i);
      const stop = end < 0 ? len : end;
      push('comment', code.slice(i, stop));
      i = stop;
      continue;
    }

    // Block comment
    if (ch === '/' && next === '*') {
      const end = code.indexOf('*/', i + 2);
      const stop = end < 0 ? len : end + 2;
      push('comment', code.slice(i, stop));
      i = stop;
      continue;
    }

    // Strings
    if (ch === '"' || ch === "'" || ch === '`') {
      let j = i + 1;
      while (j < len) {
        if (code[j] === '\\') { j += 2; continue; }
        if (code[j] === ch) { j++; break; }
        j++;
      }
      push('string', code.slice(i, j));
      i = j;
      continue;
    }

    // Numbers
    if (ch >= '0' && ch <= '9') {
      let j = i + 1;
      while (j < len && /[0-9a-fA-FxXoObB._]/.test(code[j])) j++;
      push('number', code.slice(i, j));
      i = j;
      continue;
    }

    // Identifiers, keywords, types, and function calls
    if (/[A-Za-z_]/.test(ch)) {
      let j = i + 1;
      while (j < len && /[A-Za-z0-9_]/.test(code[j])) j++;
      const word = code.slice(i, j);
      if (CODE_KEYWORDS.has(word)) {
        push('keyword', word);
      } else if (CODE_LITERALS.has(word)) {
        push('bool', word);
      } else {
        let k = j;
        while (k < len && code[k] === ' ') k++;
        if (code[k] === '(') push('fn', word);
        else if (word[0] >= 'A' && word[0] <= 'Z' && /[a-z]/.test(word)) push('type', word);
        else push('plain', word);
      }
      i = j;
      continue;
    }

    // Punctuation / operators
    if (/[{}()\[\].,;:+\-*/%=<>!&|?^~@#]/.test(ch)) {
      push('punct', ch);
      i++;
      continue;
    }

    push('plain', ch);
    i++;
  }

  return tokens;
}

export function parseInline(text: string): InlineNode[] {
  const nodes: InlineNode[] = [];
  const pushText = (value: string) => {
    if (!value) return;
    const prev = nodes[nodes.length - 1];
    if (prev && prev.kind === 'text') prev.text += value;
    else nodes.push({ kind: 'text', text: value });
  };

  let i = 0;
  const len = text.length;
  while (i < len) {
    // Inline code span
    if (text[i] === '`') {
      const end = text.indexOf('`', i + 1);
      if (end > i) {
        nodes.push({ kind: 'code', text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    // Bold **...**
    if (text[i] === '*' && text[i + 1] === '*') {
      const end = text.indexOf('**', i + 2);
      if (end > i + 1) {
        nodes.push({ kind: 'strong', children: parseInline(text.slice(i + 2, end)) });
        i = end + 2;
        continue;
      }
    }

    // Italic *...* (avoid matching list bullets or unmatched *)
    if (text[i] === '*' && text[i + 1] !== ' ' && text[i + 1] !== '*') {
      const end = text.indexOf('*', i + 1);
      if (end > i + 1 && text[end - 1] !== ' ') {
        nodes.push({ kind: 'em', children: parseInline(text.slice(i + 1, end)) });
        i = end + 1;
        continue;
      }
    }

    pushText(text[i]);
    i++;
  }

  return nodes;
}

function splitTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|') && !trimmed.endsWith('\\|')) trimmed = trimmed.slice(0, -1);
  const cells: string[] = [];
  let current = '';
  for (let i = 0; i < trimmed.length; i++) {
    if (trimmed[i] === '\\' && trimmed[i + 1] === '|') {
      current += '|';
      i++;
    } else if (trimmed[i] === '|') {
      cells.push(current.trim());
      current = '';
    } else {
      current += trimmed[i];
    }
  }
  cells.push(current.trim());
  return cells;
}

function isTableSeparator(line: string): Array<'left' | 'center' | 'right'> | null {
  if (!line.includes('|') || !line.includes('-')) return null;
  const cells = splitTableRow(line);
  if (!cells.length) return null;
  const aligns: Array<'left' | 'center' | 'right'> = [];
  for (const cell of cells) {
    if (!/^:?-{1,}:?$/.test(cell)) return null;
    if (cell.startsWith(':') && cell.endsWith(':')) aligns.push('center');
    else if (cell.endsWith(':')) aligns.push('right');
    else aligns.push('left');
  }
  return aligns;
}

export function parseHoverMarkdown(markdown: string): HoverBlock[] {
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const blocks: HoverBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) { i++; continue; }

    // Fenced code block
    const fence = trimmed.match(/^```([\w.+-]*)\s*$/);
    if (fence) {
      const lang = fence[1] || '';
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ kind: 'code', lang, code: codeLines.join('\n') });
      continue;
    }

    // Horizontal rule
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      blocks.push({ kind: 'hr' });
      i++;
      continue;
    }

    // Heading (# .. ###)
    const heading = trimmed.match(/^(#{1,4})\s+(.+)$/);
    if (heading) {
      blocks.push({ kind: 'heading', level: heading[1].length, children: parseInline(heading[2]) });
      i++;
      continue;
    }

    // Standalone bold title line (e.g. "**fn print(...args, options?)**" or "**Options**")
    const boldTitle = trimmed.match(/^\*\*([^*]+)\*\*$/);
    if (boldTitle) {
      const text = boldTitle[1];
      const level = text.startsWith('fn ') || text.includes('(') ? 3 : 4;
      blocks.push({ kind: 'heading', level, children: parseInline(text) });
      i++;
      continue;
    }

    // Markdown table
    if (line.includes('|') && i + 1 < lines.length) {
      const aligns = isTableSeparator(lines[i + 1]);
      if (aligns) {
        const headers = splitTableRow(line).map(cell => parseInline(cell));
        const rows: InlineNode[][][] = [];
        i += 2;
        while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
          rows.push(splitTableRow(lines[i]).map(cell => parseInline(cell)));
          i++;
        }
        blocks.push({ kind: 'table', headers, rows, aligns });
        continue;
      }
    }

    // Bullet list
    if (/^[-*+]\s+/.test(trimmed)) {
      const items: InlineNode[][] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        items.push(parseInline(lines[i].replace(/^\s*[-*+]\s+/, '')));
        i++;
      }
      blocks.push({ kind: 'list', items });
      continue;
    }

    // Numbered list. Answers put blank lines or code between the steps, so the
    // first number is kept.
    const numbered = /^\s*(\d+)[.)]\s+/;
    const first = numbered.exec(line);
    if (first) {
      const items: InlineNode[][] = [];
      while (i < lines.length && numbered.test(lines[i])) items.push(parseInline(lines[i++].replace(numbered, '')));
      blocks.push({ kind: 'list', items, start: Number(first[1]) });
      continue;
    }

    // Paragraph (stop before blank lines, fences, headings, lists, or tables)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i];
      const curTrim = cur.trim();
      if (!curTrim) break;
      if (paraLines.length > 0) {
        if (curTrim.startsWith('```') || /^#{1,4}\s+/.test(curTrim) || /^[-*+]\s+/.test(curTrim) || /^\d+[.)]\s+/.test(curTrim) || /^\*\*[^*]+\*\*$/.test(curTrim)) break;
        if (cur.includes('|') && i + 1 < lines.length && isTableSeparator(lines[i + 1])) break;
      }
      paraLines.push(curTrim);
      i++;
    }
    if (paraLines.length) {
      blocks.push({ kind: 'paragraph', children: parseInline(paraLines.join(' ')) });
    }
  }

  return blocks;
}

function appendInline(parent: HTMLElement, nodes: InlineNode[]) {
  for (const node of nodes) {
    if (node.kind === 'text') {
      parent.appendChild(document.createTextNode(node.text));
    } else if (node.kind === 'strong') {
      const el = document.createElement('strong');
      appendInline(el, node.children);
      parent.appendChild(el);
    } else if (node.kind === 'em') {
      const el = document.createElement('em');
      appendInline(el, node.children);
      parent.appendChild(el);
    } else if (node.kind === 'code') {
      const el = document.createElement('code');
      el.className = 'hover-inline-code';
      el.textContent = node.text;
      parent.appendChild(el);
    }
  }
}

export function renderHoverDom(markdown: string): HTMLElement {
  const root = document.createElement('div');
  root.className = 'als-hover';

  for (const block of parseHoverMarkdown(markdown)) {
    if (block.kind === 'heading') {
      const el = document.createElement(block.level <= 3 ? 'h4' : 'h5');
      el.className = block.level <= 3 ? 'hover-title' : 'hover-section';
      appendInline(el, block.children);
      root.appendChild(el);
    } else if (block.kind === 'paragraph') {
      const p = document.createElement('p');
      p.className = 'hover-paragraph';
      appendInline(p, block.children);
      root.appendChild(p);
    } else if (block.kind === 'list') {
      const ul = document.createElement(block.start === undefined ? 'ul' : 'ol');
      if (block.start !== undefined) ul.setAttribute('start', String(block.start));
      ul.className = 'hover-list';
      for (const item of block.items) {
        const li = document.createElement('li');
        appendInline(li, item);
        ul.appendChild(li);
      }
      root.appendChild(ul);
    } else if (block.kind === 'table') {
      const wrap = document.createElement('div');
      wrap.className = 'hover-table-wrap';
      const table = document.createElement('table');
      table.className = 'hover-table';
      const thead = document.createElement('thead');
      const headRow = document.createElement('tr');
      block.headers.forEach((cell, idx) => {
        const th = document.createElement('th');
        th.style.textAlign = block.aligns[idx] ?? 'left';
        appendInline(th, cell);
        headRow.appendChild(th);
      });
      thead.appendChild(headRow);
      table.appendChild(thead);
      const tbody = document.createElement('tbody');
      for (const row of block.rows) {
        const tr = document.createElement('tr');
        row.forEach((cell, idx) => {
          const td = document.createElement('td');
          td.style.textAlign = block.aligns[idx] ?? 'left';
          appendInline(td, cell);
          tr.appendChild(td);
        });
        tbody.appendChild(tr);
      }
      table.appendChild(tbody);
      wrap.appendChild(table);
      root.appendChild(wrap);
    } else if (block.kind === 'code') {
      const box = document.createElement('div');
      box.className = 'hover-code-block';
      if (block.lang) {
        const badge = document.createElement('span');
        badge.className = 'hover-code-lang';
        badge.textContent = block.lang;
        box.appendChild(badge);
      }
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      for (const tok of tokenizeCode(block.code)) {
        if (tok.kind === 'plain') {
          code.appendChild(document.createTextNode(tok.text));
        } else {
          const span = document.createElement('span');
          span.className = `tok-${tok.kind}`;
          span.textContent = tok.text;
          code.appendChild(span);
        }
      }
      pre.appendChild(code);
      box.appendChild(pre);
      root.appendChild(box);
    } else if (block.kind === 'hr') {
      root.appendChild(document.createElement('hr'));
    }
  }

  return root;
}
