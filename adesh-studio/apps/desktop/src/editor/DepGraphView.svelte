<script lang="ts">
  import type { AdlStatus } from '../ipc/generated/AdlStatus';

  interface Props {
    adl: AdlStatus | null;
    busy: boolean;
    output: string;
    onclose: () => void;
    onrefresh: () => void;
    onwhy: (pkg: string) => void;
  }

  let { adl, busy, output, onclose, onrefresh, onwhy }: Props = $props();

  let selected = $state<string | null>(null);
  let zoom = $state(1);

  interface PlacedNode { id: string; label: string; sub: string; x: number; y: number; layer: number }

  let layout = $derived.by(() => {
    const nodes = adl?.nodes ?? [];
    const edges = adl?.edges ?? [];
    if (!nodes.length) return { placed: [] as PlacedNode[], lines: [] as { x1: number; y1: number; x2: number; y2: number; from: string; to: string }[], width: 640, height: 320 };

    const incoming = new Map<string, number>(nodes.map(n => [n, 0]));
    const adj = new Map<string, string[]>(nodes.map(n => [n, []]));
    for (const e of edges) {
      adj.get(e.from)?.push(e.to);
      incoming.set(e.to, (incoming.get(e.to) ?? 0) + 1);
    }

    // BFS layering from roots (nodes with 0 incoming edges).
    const depth = new Map<string, number>();
    const queue = nodes.filter(n => (incoming.get(n) ?? 0) === 0);
    if (!queue.length) queue.push(nodes[0]);
    for (const r of queue) depth.set(r, 0);
    let head = 0;
    while (head < queue.length && head < nodes.length * 4) {
      const cur = queue[head++];
      const d = depth.get(cur) ?? 0;
      for (const nxt of adj.get(cur) ?? []) {
        const nextD = Math.min(d + 1, 12);
        if ((depth.get(nxt) ?? -1) < nextD && nextD < 12) {
          depth.set(nxt, nextD);
          queue.push(nxt);
        }
      }
    }
    for (const n of nodes) if (!depth.has(n)) depth.set(n, 0);

    const layers = new Map<number, string[]>();
    for (const n of nodes) {
      const l = depth.get(n) ?? 0;
      const bucket = layers.get(l) ?? [];
      bucket.push(n);
      layers.set(l, bucket);
    }

    const colW = 210;
    const rowH = 74;
    const nodeW = 156;
    const nodeH = 44;
    const maxLayer = Math.max(...layers.keys(), 0);
    const maxRows = Math.max(...[...layers.values()].map(b => b.length), 1);
    const height = Math.max(300, maxRows * rowH + 80);
    const width = Math.max(620, (maxLayer + 1) * colW + 80);

    const placed: PlacedNode[] = [];
    const coords = new Map<string, { x: number; y: number }>();
    for (const [layer, bucket] of [...layers.entries()].sort((a, b) => a[0] - b[0])) {
      const startY = (height - bucket.length * rowH) / 2 + 16;
      bucket.forEach((id, idx) => {
        const x = 40 + layer * colW;
        const y = startY + idx * rowH;
        const at = id.indexOf('@');
        const label = at > 0 ? id.slice(0, at) : id;
        const sub = at > 0 ? id.slice(at + 1) : layer === 0 ? 'root' : '';
        placed.push({ id, label, sub, x, y, layer });
        coords.set(id, { x, y });
      });
    }

    const lines = edges.flatMap(e => {
      const a = coords.get(e.from);
      const b = coords.get(e.to);
      if (!a || !b) return [];
      return [{ x1: a.x + nodeW, y1: a.y + nodeH / 2, x2: b.x, y2: b.y + nodeH / 2, from: e.from, to: e.to }];
    });

    return { placed, lines, width, height };
  });

  function pkgNameOnly(id: string): string {
    const at = id.indexOf('@');
    return at > 0 ? id.slice(0, at) : id;
  }

  let selectedEdges = $derived.by(() => {
    if (!selected || !adl) return { incoming: [] as string[], outgoing: [] as string[] };
    return {
      incoming: adl.edges.filter(e => e.to === selected).map(e => e.from),
      outgoing: adl.edges.filter(e => e.from === selected).map(e => e.to),
    };
  });
</script>

<div class="diff-view">
  <div class="diff-header">
    <div class="diff-title">
      <span class="diff-badge staged">ADL GRAPH</span>
      <strong>{adl?.project_name ?? 'Dependency Graph'}</strong>
      <small class="graph-stats">{adl?.nodes.length ?? 0} nodes · {adl?.edges.length ?? 0} edges</small>
    </div>
    <div class="diff-actions">
      <button class="subtle-button" onclick={() => { zoom = Math.max(0.5, Number((zoom - 0.15).toFixed(2))); }}>−</button>
      <span class="graph-zoom">{Math.round(zoom * 100)}%</span>
      <button class="subtle-button" onclick={() => { zoom = Math.min(2, Number((zoom + 0.15).toFixed(2))); }}>+</button>
      <button class="subtle-button" disabled={busy} onclick={onrefresh}>Refresh</button>
      <button class="icon-button" aria-label="Close dependency graph" title="Close" onclick={onclose}>×</button>
    </div>
  </div>

  <div class="graph-canvas">
    {#if layout.placed.length}
      <svg width={layout.width * zoom} height={layout.height * zoom} viewBox="0 0 {layout.width} {layout.height}" role="img" aria-label="ADL dependency graph">
        <defs>
          <marker id="dep-arrow" markerWidth="8" markerHeight="6" refX="7" refY="3" orient="auto">
            <path d="M0,0 L8,3 L0,6 Z" fill="var(--muted)" />
          </marker>
          <marker id="dep-arrow-active" markerWidth="8" markerHeight="6" refX="7" refY="3" orient="auto">
            <path d="M0,0 L8,3 L0,6 Z" fill="var(--accent)" />
          </marker>
        </defs>
        {#each layout.lines as edge}
          <path d="M{edge.x1},{edge.y1} C{(edge.x1 + edge.x2) / 2},{edge.y1} {(edge.x1 + edge.x2) / 2},{edge.y2} {edge.x2},{edge.y2}"
            fill="none" stroke={selected !== null && (edge.from === selected || edge.to === selected) ? 'var(--accent)' : 'var(--border)'}
            stroke-width={selected !== null && (edge.from === selected || edge.to === selected) ? 2.2 : 1.4}
            marker-end={selected !== null && (edge.from === selected || edge.to === selected) ? 'url(#dep-arrow-active)' : 'url(#dep-arrow)'}
            opacity={selected && !(edge.from === selected || edge.to === selected) ? 0.25 : 1} />
        {/each}
        {#each layout.placed as node (node.id)}
          <g class="graph-node" transform="translate({node.x}, {node.y})"
            opacity={selected && selected !== node.id && !selectedEdges.incoming.includes(node.id) && !selectedEdges.outgoing.includes(node.id) ? 0.35 : 1}
            role="button" tabindex="0" onclick={() => { selected = node.id; }} onkeydown={event => { if (event.key === 'Enter' || event.key === ' ') selected = node.id; }}>
            <rect width="156" height="44" rx="8" fill={selected === node.id ? 'var(--accent-soft)' : 'var(--surface)'}
              stroke={selected === node.id ? 'var(--accent)' : node.layer === 0 ? 'var(--success)' : 'var(--border)'} stroke-width={selected === node.id ? 2 : 1.2} />
            <text x="12" y="20" fill="var(--strong)" font-size="12" font-weight="600">{node.label.slice(0, 18)}</text>
            <text x="12" y="35" fill="var(--dim)" font-size="10">{node.sub.slice(0, 20)}</text>
          </g>
        {/each}
      </svg>
    {:else}
      <p class="sidebar-hint diff-empty">No dependency graph data returned by <code>adl graph</code>. Ensure this folder contains an <code>adesh.adl</code> manifest and click Refresh.</p>
    {/if}
  </div>

  {#if selected}
    <div class="graph-inspector">
      <div>
        <strong>{selected}</strong>
        <span>Depends on: {selectedEdges.outgoing.join(', ') || 'none'}</span>
        <span>Required by: {selectedEdges.incoming.join(', ') || 'root'}</span>
      </div>
      <button class="subtle-button" disabled={busy} onclick={() => onwhy(pkgNameOnly(selected!))}>Run adl why</button>
    </div>
  {/if}
  {#if output}
    <pre class="graph-output">{output}</pre>
  {/if}
</div>
