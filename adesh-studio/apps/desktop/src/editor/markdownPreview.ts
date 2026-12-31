/**
 * Lightweight, offline-safe Markdown -> HTML renderer with built-in SVG diagram
 * rendering for Mermaid flowcharts & sequence diagrams.
 * Escapes all raw HTML so untrusted markdown cannot inject scripts.
 */

export function escapeHtml(input: string): string {
  return input
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function inlineFormat(raw: string): string {
  let out = escapeHtml(raw);
  // Inline code first so contents aren't styled as markdown
  const codes: string[] = [];
  out = out.replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codes.push(`<code>${code}</code>`) - 1;
    return `\u0000CODE${idx}\u0000`;
  });
  out = out.replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (_m, alt: string, url: string) =>
    /^https?:|^data:image\//.test(url) ? `<img alt="${alt}" src="${url}" loading="lazy" />` : `[image: ${alt}]`
  );
  out = out.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_m, label: string, url: string) =>
    /^https?:|^mailto:|^#/.test(url) ? `<a href="${url}" target="_blank" rel="noreferrer noopener">${label}</a>` : label
  );
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  out = out.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  out = out.replace(/\*([^*]+)\*/g, '<em>$1</em>');
  out = out.replace(/\u0000CODE(\d+)\u0000/g, (_m, i: string) => codes[Number(i)] ?? '');
  return out;
}

function renderMermaidFlowchart(source: string): string {
  const lines = source.split(/\r?\n/).map(l => l.trim()).filter(l => l && !l.startsWith('%%'));
  const header = lines[0] ?? '';
  const horizontal = /\b(LR|RL)\b/.test(header);
  const nodes = new Map<string, string>();
  const edges: { from: string; to: string; label: string }[] = [];

  const registerNode = (token: string): string => {
    const cleaned = token.trim();
    const m = cleaned.match(/^([A-Za-z0-9_]+)\s*(?:\[([^\]]+)\]|\(([^)]+)\)|\{([^}]+)\})?$/);
    if (!m) {
      const id = cleaned.replace(/[^A-Za-z0-9_]/g, '_') || `n${nodes.size}`;
      if (!nodes.has(id)) nodes.set(id, cleaned);
      return id;
    }
    const id = m[1];
    const label = (m[2] ?? m[3] ?? m[4] ?? id).trim();
    if (!nodes.has(id) || label !== id) nodes.set(id, label);
    return id;
  };

  for (const line of lines.slice(1)) {
    const edgeMatch = line.match(/^(.+?)\s*--+>\s*(?:\|([^|]+)\|\s*)?(.+)$/) ?? line.match(/^(.+?)\s*-+>\s*(.+)$/);
    if (edgeMatch) {
      const hasLabel = edgeMatch.length === 4;
      const from = registerNode(edgeMatch[1]);
      const label = hasLabel ? (edgeMatch[2] ?? '').trim() : '';
      const to = registerNode(hasLabel ? edgeMatch[3] : edgeMatch[2]);
      edges.push({ from, to, label });
    } else if (/^[A-Za-z0-9_]+/.test(line) && !/^subgraph|^end|^style|^classDef/.test(line)) {
      registerNode(line);
    }
  }

  const nodeIds = [...nodes.keys()];
  if (!nodeIds.length) {
    return `<pre class="md-mermaid-fallback">${escapeHtml(source)}</pre>`;
  }

  const boxW = 148;
  const boxH = 42;
  const gapX = 56;
  const gapY = 48;
  const pad = 24;
  const coords = new Map<string, { x: number; y: number }>();

  nodeIds.forEach((id, i) => {
    if (horizontal) {
      coords.set(id, { x: pad + i * (boxW + gapX), y: pad + 18 });
    } else {
      coords.set(id, { x: pad + 30, y: pad + i * (boxH + gapY) });
    }
  });

  const width = horizontal ? pad * 2 + nodeIds.length * boxW + Math.max(0, nodeIds.length - 1) * gapX : pad * 2 + boxW + 80;
  const height = horizontal ? pad * 2 + boxH + 40 : pad * 2 + nodeIds.length * boxH + Math.max(0, nodeIds.length - 1) * gapY;

  const edgeSvg = edges.map(e => {
    const a = coords.get(e.from);
    const b = coords.get(e.to);
    if (!a || !b) return '';
    const x1 = horizontal ? a.x + boxW : a.x + boxW / 2;
    const y1 = horizontal ? a.y + boxH / 2 : a.y + boxH;
    const x2 = horizontal ? b.x : b.x + boxW / 2;
    const y2 = horizontal ? b.y + boxH / 2 : b.y;
    const mx = (x1 + x2) / 2;
    const my = (y1 + y2) / 2;
    const lbl = e.label ? `<text x="${mx}" y="${my - 5}" text-anchor="middle" class="mm-label">${escapeHtml(e.label)}</text>` : '';
    return `<line x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}" class="mm-edge" marker-end="url(#mm-arrow)" />${lbl}`;
  }).join('');

  const nodeSvg = nodeIds.map(id => {
    const pos = coords.get(id)!;
    const label = escapeHtml(nodes.get(id) ?? id);
    return `<g><rect x="${pos.x}" y="${pos.y}" width="${boxW}" height="${boxH}" rx="8" class="mm-node" /><text x="${pos.x + boxW / 2}" y="${pos.y + boxH / 2 + 4}" text-anchor="middle" class="mm-text">${label}</text></g>`;
  }).join('');

  return `<svg class="md-mermaid-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="img" aria-label="Mermaid flowchart"><defs><marker id="mm-arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" fill="var(--accent)" /></marker></defs>${edgeSvg}${nodeSvg}</svg>`;
}

function renderMermaidSequence(source: string): string {
  const lines = source.split(/\r?\n/).map(l => l.trim()).filter(l => l && !l.startsWith('%%'));
  const participants: string[] = [];
  const messages: { from: string; to: string; text: string }[] = [];
  const ensure = (p: string) => { if (!participants.includes(p)) participants.push(p); };

  for (const line of lines.slice(1)) {
    const pm = line.match(/^participant\s+([A-Za-z0-9_]+)(?:\s+as\s+(.+))?$/);
    if (pm) { ensure(pm[1]); continue; }
    const mm = line.match(/^([A-Za-z0-9_]+)\s*[-=]+>{1,2}\s*([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (mm) {
      ensure(mm[1]); ensure(mm[2]);
      messages.push({ from: mm[1], to: mm[2], text: mm[3].trim() });
    }
  }
  if (!participants.length) return `<pre class="md-mermaid-fallback">${escapeHtml(source)}</pre>`;

  const colW = 140;
  const pad = 28;
  const headerH = 38;
  const stepH = 44;
  const width = pad * 2 + participants.length * colW;
  const height = pad * 2 + headerH + Math.max(1, messages.length) * stepH;

  const px = (name: string) => pad + participants.indexOf(name) * colW + colW / 2;
  const actors = participants.map(p => {
    const x = px(p);
    return `<line x1="${x}" y1="${pad + headerH}" x2="${x}" y2="${height - pad}" class="mm-lifeline" /><rect x="${x - 52}" y="${pad}" width="104" height="30" rx="6" class="mm-node" /><text x="${x}" y="${pad + 19}" text-anchor="middle" class="mm-text">${escapeHtml(p)}</text>`;
  }).join('');
  const arrows = messages.map((m, i) => {
    const y = pad + headerH + 26 + i * stepH;
    const x1 = px(m.from), x2 = px(m.to);
    return `<line x1="${x1}" y1="${y}" x2="${x2}" y2="${y}" class="mm-edge" marker-end="url(#mm-arrow)" /><text x="${(x1 + x2) / 2}" y="${y - 6}" text-anchor="middle" class="mm-label">${escapeHtml(m.text)}</text>`;
  }).join('');

  return `<svg class="md-mermaid-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="img" aria-label="Mermaid sequence diagram"><defs><marker id="mm-arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" fill="var(--accent)" /></marker></defs>${actors}${arrows}</svg>`;
}

export function renderMermaidBlock(source: string): string {
  const first = source.trim().split(/\r?\n/)[0]?.trim() ?? '';
  if (/^sequenceDiagram\b/.test(first)) return renderMermaidSequence(source);
  if (/^(graph|flowchart)\b/.test(first)) return renderMermaidFlowchart(source);
  return `<div class="md-diagram-card"><div class="md-diagram-head">Mermaid (${escapeHtml(first || 'diagram')})</div><pre class="md-mermaid-fallback">${escapeHtml(source)}</pre></div>`;
}

export function renderMarkdownToHtml(markdown: string): string {
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const out: string[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code blocks (including Mermaid, diagrams, math)
    const fence = line.match(/^```([a-zA-Z0-9_+-]*)\s*$/);
    if (fence) {
      const lang = fence[1].toLowerCase();
      const buf: string[] = [];
      i += 1;
      while (i < lines.length && !/^```\s*$/.test(lines[i])) {
        buf.push(lines[i]);
        i += 1;
      }
      i += 1;
      const body = buf.join('\n');
      if (lang === 'mermaid') {
        out.push(`<div class="md-diagram-card"><div class="md-diagram-head">Mermaid Diagram</div>${renderMermaidBlock(body)}</div>`);
      } else if (lang === 'math' || lang === 'latex') {
        out.push(`<div class="md-math-block">${escapeHtml(body)}</div>`);
      } else if (lang === 'diagram' || lang === 'ascii') {
        out.push(`<div class="md-diagram-card"><div class="md-diagram-head">Diagram</div><pre class="md-mermaid-fallback">${escapeHtml(body)}</pre></div>`);
      } else {
        out.push(`<div class="md-code-wrap">${lang ? `<div class="md-code-lang">${escapeHtml(lang)}</div>` : ''}<pre><code>${escapeHtml(body)}</code></pre></div>`);
      }
      continue;
    }

    // Display math $$...$$
    if (line.trim() === '$$') {
      const buf: string[] = [];
      i += 1;
      while (i < lines.length && lines[i].trim() !== '$$') { buf.push(lines[i]); i += 1; }
      i += 1;
      out.push(`<div class="md-math-block">${escapeHtml(buf.join('\n'))}</div>`);
      continue;
    }

    // Headings
    const heading = line.match(/^(#{1,6})\s+(.+)$/);
    if (heading) {
      const level = heading[1].length;
      out.push(`<h${level}>${inlineFormat(heading[2])}</h${level}>`);
      i += 1;
      continue;
    }

    // Horizontal rule
    if (/^(?:---+|\*\*\*+|___+)\s*$/.test(line)) {
      out.push('<hr />');
      i += 1;
      continue;
    }

    // Blockquote
    if (line.startsWith('>')) {
      const buf: string[] = [];
      while (i < lines.length && lines[i].startsWith('>')) {
        buf.push(lines[i].replace(/^>\s?/, ''));
        i += 1;
      }
      out.push(`<blockquote>${buf.map(inlineFormat).join('<br />')}</blockquote>`);
      continue;
    }

    // Markdown table
    if (line.includes('|') && i + 1 < lines.length && /^\|?[\s:-]+\|[\s|:-]*$/.test(lines[i + 1])) {
      const parseRow = (r: string) => r.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map(c => c.trim());
      const headers = parseRow(line);
      i += 2;
      const bodyRows: string[][] = [];
      while (i < lines.length && lines[i].includes('|') && lines[i].trim() !== '') {
        bodyRows.push(parseRow(lines[i]));
        i += 1;
      }
      out.push(
        `<table><thead><tr>${headers.map(h => `<th>${inlineFormat(h)}</th>`).join('')}</tr></thead>` +
        `<tbody>${bodyRows.map(r => `<tr>${r.map(c => `<td>${inlineFormat(c)}</td>`).join('')}</tr>`).join('')}</tbody></table>`
      );
      continue;
    }

    // Lists (unordered, task list, ordered)
    if (/^[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^[-*+]\s+/.test(lines[i])) {
        const content = lines[i].replace(/^[-*+]\s+/, '');
        const task = content.match(/^\[([ xX])\]\s+(.+)$/);
        if (task) {
          const checked = task[1].toLowerCase() === 'x';
          items.push(`<li class="md-task"><input type="checkbox" disabled ${checked ? 'checked' : ''} /> ${inlineFormat(task[2])}</li>`);
        } else {
          items.push(`<li>${inlineFormat(content)}</li>`);
        }
        i += 1;
      }
      out.push(`<ul>${items.join('')}</ul>`);
      continue;
    }
    if (/^\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\d+\.\s+/.test(lines[i])) {
        items.push(`<li>${inlineFormat(lines[i].replace(/^\d+\.\s+/, ''))}</li>`);
        i += 1;
      }
      out.push(`<ol>${items.join('')}</ol>`);
      continue;
    }

    // Blank line
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Paragraph
    const para: string[] = [];
    while (i < lines.length && lines[i].trim() && !/^(#{1,6}\s|```|>|[-*+]\s|\d+\.\s|---+$|\$\$$)/.test(lines[i])) {
      para.push(inlineFormat(lines[i]));
      i += 1;
    }
    out.push(`<p>${para.join(' ')}</p>`);
  }

  return out.join('\n');
}

export function isAllowedLocalUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw.trim());
    return parsed.protocol === 'http:' && (parsed.hostname === 'localhost' || parsed.hostname === '127.0.0.1' || parsed.hostname === '::1');
  } catch {
    return false;
  }
}
