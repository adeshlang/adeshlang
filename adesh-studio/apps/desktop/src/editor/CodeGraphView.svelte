<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { FolderAnalysis } from '../ipc/generated/FolderAnalysis';
  import type { GraphNode } from '../ipc/generated/GraphNode';
  import {
    computeLayout,
    filterGraph,
    nodeColor,
    project3D,
    type Camera3D,
    type ColorBy,
    type GraphLayout,
    type GraphTab,
    type LayoutNode,
  } from './codeGraphLayout';

  interface Props {
    report: FolderAnalysis;
    onclose: () => void;
    onrefresh: (folder: string) => void;
    onopenFile: (path: string) => void;
  }

  let { report, onclose, onrefresh, onopenFile }: Props = $props();

  let tab = $state<GraphTab>('deps');
  let dimension = $state<'2d' | '3d'>('3d');
  let layout = $state<GraphLayout>('hierarchical');
  let colorBy = $state<ColorBy>('language');
  let showExternal = $state(true);
  let cyclesOnly = $state(false);
  let query = $state('');
  let selectedId = $state<string | null>(null);
  let hoveredId = $state<string | null>(null);
  let autoOrbit = $state(true);
  let severityFilter = $state<'all' | 'error' | 'warning' | 'info'>('all');
  let sortCol = $state<'lines' | 'complexity' | 'fan_in' | 'fan_out' | 'imports_count' | 'exports_count'>('complexity');

  // 2D pan/zoom state
  let zoom2d = $state(1);
  let pan2d = $state({ x: 0, y: 0 });
  let dragging2d = $state<{ x: number; y: number; px: number; py: number } | null>(null);

  // 3D camera state
  let camera = $state<Camera3D>({ yaw: 0.52, pitch: 0.34, zoom: 1.0, panX: 0, panY: 0 });
  let dragging3d = $state<{ x: number; y: number; yaw: number; pitch: number; panX: number; panY: number; shift: boolean; moved: boolean } | null>(null);
  let canvas = $state<HTMLCanvasElement | null>(null);
  let host = $state<HTMLDivElement | null>(null);
  let rafId = 0;

  let filtered = $derived(
    filterGraph(report, tab === 'analysis' ? 'deps' : tab, { showExternal, cyclesOnly, query }),
  );
  let layoutNodes = $derived(
    computeLayout(filtered.nodes, filtered.edges, layout, tab === 'tree' ? 'tree' : 'deps'),
  );
  let posMap = $derived(new Map<string, LayoutNode>(layoutNodes.map(item => [item.node.id, item])));
  let nodeById = $derived(new Map<string, GraphNode>(report.nodes.map(n => [n.id, n])));
  let selected = $derived(selectedId ? nodeById.get(selectedId) ?? null : null);

  let incoming = $derived(
    selected
      ? report.edges.filter(e => e.kind !== 'contains' && e.to === selected.id)
      : [],
  );
  let outgoing = $derived(
    selected
      ? report.edges.filter(e => e.kind !== 'contains' && e.from === selected.id)
      : [],
  );
  let selectedFindings = $derived(
    selected ? report.findings.filter(f => f.path === selected.path) : [],
  );

  let filteredFindings = $derived(
    severityFilter === 'all'
      ? report.findings
      : report.findings.filter(f => f.severity === severityFilter),
  );
  let sortedFiles = $derived(
    report.nodes
      .filter(n => n.kind === 'file')
      .filter(n => !query.trim() || n.path.toLowerCase().includes(query.trim().toLowerCase()))
      .slice()
      .sort((a, b) => b[sortCol] - a[sortCol]),
  );

  let svgBounds = $derived.by(() => {
    if (!layoutNodes.length) return { x: -300, y: -200, w: 600, h: 400 };
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (const item of layoutNodes) {
      minX = Math.min(minX, item.x - item.radius - 70);
      maxX = Math.max(maxX, item.x + item.radius + 70);
      minY = Math.min(minY, item.y - item.radius - 45);
      maxY = Math.max(maxY, item.y + item.radius + 45);
    }
    return { x: minX, y: minY, w: Math.max(420, maxX - minX), h: Math.max(300, maxY - minY) };
  });

  let edgeViews = $derived.by(() => {
    const focus = hoveredId ?? selectedId;
    const views: Array<{ d: string; inCycle: boolean; incoming: boolean; outgoing: boolean; dimmed: boolean; tree: boolean }> = [];
    for (const edge of filtered.edges) {
      const a = posMap.get(edge.from);
      const b = posMap.get(edge.to);
      if (!a || !b) continue;
      const hi = isEdgeHighlighted(edge.from, edge.to);
      const mx = (a.x + b.x) / 2;
      const my = (a.y + b.y) / 2 - 22;
      views.push({
        d: `M ${a.x} ${a.y} Q ${mx} ${my} ${b.x} ${b.y}`,
        inCycle: edge.in_cycle,
        incoming: hi === 'in',
        outgoing: hi === 'out',
        dimmed: !!focus && hi === 'none',
        tree: edge.kind === 'contains',
      });
    }
    return views;
  });

  let nodeViews = $derived(
    layoutNodes.map(item => ({
      item,
      col: nodeColor(item.node, colorBy),
      isSel: selectedId === item.node.id,
    })),
  );

  function isEdgeHighlighted(from: string, to: string): 'in' | 'out' | 'none' {
    const focus = hoveredId ?? selectedId;
    if (!focus) return 'none';
    if (to === focus) return 'in';
    if (from === focus) return 'out';
    return 'none';
  }

  function resetView() {
    zoom2d = 1;
    pan2d = { x: 0, y: 0 };
    camera = { yaw: 0.52, pitch: 0.34, zoom: 1.0, panX: 0, panY: 0 };
  }

  // Hit test screen coordinate in 3D canvas
  function hitTest3D(clientX: number, clientY: number): string | null {
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    const mx = clientX - rect.left;
    const my = clientY - rect.top;
    let best: { id: string; depth: number } | null = null;
    for (const item of layoutNodes) {
      const p = project3D({ x: item.x, y: item.y, z: item.z }, camera, rect.width, rect.height);
      if (!p.visible) continue;
      const r = Math.max(8, item.radius * p.scale * 1.15);
      const dx = mx - p.sx;
      const dy = my - p.sy;
      if (dx * dx + dy * dy <= r * r && (!best || p.depth < best.depth)) {
        best = { id: item.node.id, depth: p.depth };
      }
    }
    return best?.id ?? null;
  }

  function draw3D() {
    if (!canvas || !host) return;
    const rect = host.getBoundingClientRect();
    const width = Math.max(100, Math.floor(rect.width));
    const height = Math.max(100, Math.floor(rect.height));
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    if (canvas.width !== width * dpr || canvas.height !== height * dpr) {
      canvas.width = width * dpr;
      canvas.height = height * dpr;
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const styles = getComputedStyle(document.documentElement);
    const bg = styles.getPropertyValue('--editor').trim() || '#1a1c1e';
    const textCol = styles.getPropertyValue('--text').trim() || '#e3e7ea';
    const strongCol = styles.getPropertyValue('--strong').trim() || '#ffffff';
    const borderCol = styles.getPropertyValue('--border').trim() || '#333a42';
    const accentCol = styles.getPropertyValue('--accent').trim() || '#f5a85d';
    const cyanCol = styles.getPropertyValue('--syntax-fn').trim() || '#5ec8ff';
    const errCol = styles.getPropertyValue('--error').trim() || '#ff5c77';

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, width, height);

    // Subtle 3D reference grid
    ctx.strokeStyle = borderCol;
    ctx.globalAlpha = 0.25;
    ctx.lineWidth = 1;
    const gridExtent = 360;
    const step = 90;
    for (let g = -gridExtent; g <= gridExtent; g += step) {
      const a = project3D({ x: g, y: 200, z: -gridExtent }, camera, width, height);
      const b = project3D({ x: g, y: 200, z: gridExtent }, camera, width, height);
      if (a.visible && b.visible) {
        ctx.beginPath(); ctx.moveTo(a.sx, a.sy); ctx.lineTo(b.sx, b.sy); ctx.stroke();
      }
      const c = project3D({ x: -gridExtent, y: 200, z: g }, camera, width, height);
      const d = project3D({ x: gridExtent, y: 200, z: g }, camera, width, height);
      if (c.visible && d.visible) {
        ctx.beginPath(); ctx.moveTo(c.sx, c.sy); ctx.lineTo(d.sx, d.sy); ctx.stroke();
      }
    }
    ctx.globalAlpha = 1;

    // Project all nodes once
    const projected = new Map<string, ReturnType<typeof project3D>>();
    for (const item of layoutNodes) {
      projected.set(item.node.id, project3D({ x: item.x, y: item.y, z: item.z }, camera, width, height));
    }

    const focus = hoveredId ?? selectedId;

    // Draw edges back-to-front
    for (const edge of filtered.edges) {
      const pa = projected.get(edge.from);
      const pb = projected.get(edge.to);
      if (!pa?.visible || !pb?.visible) continue;
      const hi = isEdgeHighlighted(edge.from, edge.to);
      const dimmed = focus && hi === 'none';

      const mx = (pa.sx + pb.sx) / 2;
      const my = (pa.sy + pb.sy) / 2 - Math.min(34, Math.hypot(pb.sx - pa.sx, pb.sy - pa.sy) * 0.14);

      ctx.beginPath();
      ctx.moveTo(pa.sx, pa.sy);
      ctx.quadraticCurveTo(mx, my, pb.sx, pb.sy);
      if (edge.in_cycle) {
        ctx.strokeStyle = errCol;
        ctx.lineWidth = hi !== 'none' ? 2.8 : 2.0;
        ctx.globalAlpha = dimmed ? 0.25 : 0.92;
      } else if (hi === 'out') {
        ctx.strokeStyle = accentCol;
        ctx.lineWidth = 2.4;
        ctx.globalAlpha = 0.95;
      } else if (hi === 'in') {
        ctx.strokeStyle = cyanCol;
        ctx.lineWidth = 2.4;
        ctx.globalAlpha = 0.95;
      } else if (edge.kind === 'contains') {
        ctx.strokeStyle = borderCol;
        ctx.lineWidth = 1.25;
        ctx.globalAlpha = dimmed ? 0.12 : 0.6;
      } else {
        ctx.strokeStyle = edge.kind === 'reexport' ? accentCol : cyanCol;
        ctx.lineWidth = 1.15;
        ctx.globalAlpha = dimmed ? 0.08 : 0.38;
      }
      ctx.stroke();

      // Directional arrow tip on dependency edges
      if (edge.kind !== 'contains' && !dimmed) {
        const angle = Math.atan2(pb.sy - my, pb.sx - mx);
        const targetItem = posMap.get(edge.to);
        const offset = Math.max(6, (targetItem?.radius ?? 10) * pb.scale);
        const ax = pb.sx - Math.cos(angle) * offset;
        const ay = pb.sy - Math.sin(angle) * offset;
        const size = Math.max(4, Math.min(8, 6 * pb.scale));
        ctx.beginPath();
        ctx.moveTo(ax, ay);
        ctx.lineTo(ax - Math.cos(angle - 0.45) * size, ay - Math.sin(angle - 0.45) * size);
        ctx.lineTo(ax - Math.cos(angle + 0.45) * size, ay - Math.sin(angle + 0.45) * size);
        ctx.closePath();
        ctx.fillStyle = ctx.strokeStyle;
        ctx.fill();
      }
    }

    // Draw nodes sorted back-to-front (painter's algorithm)
    const sorted = [...layoutNodes]
      .map(item => ({ item, p: projected.get(item.node.id)! }))
      .filter(entry => entry.p.visible)
      .sort((a, b) => b.p.depth - a.p.depth);

    const showAllLabels = sorted.length <= 45;

    for (const { item, p } of sorted) {
      const n = item.node;
      const r = Math.max(5, item.radius * p.scale);
      const col = nodeColor(n, colorBy);
      const isSelected = selectedId === n.id;
      const isHovered = hoveredId === n.id;
      const connected = focus
        ? n.id === focus || filtered.edges.some(e => (e.from === focus && e.to === n.id) || (e.to === focus && e.from === n.id))
        : true;
      const alpha = focus && !connected ? 0.28 : Math.max(0.42, Math.min(1, 1.25 - p.depth / 1400));

      ctx.globalAlpha = alpha;

      // Ambient glow on active/cycle/selected nodes
      if (isSelected || isHovered || n.in_cycle) {
        const glow = ctx.createRadialGradient(p.sx, p.sy, r * 0.4, p.sx, p.sy, r * 2.2);
        glow.addColorStop(0, n.in_cycle ? `${errCol}88` : `${col}77`);
        glow.addColorStop(1, 'transparent');
        ctx.fillStyle = glow;
        ctx.beginPath();
        ctx.arc(p.sx, p.sy, r * 2.2, 0, Math.PI * 2);
        ctx.fill();
      }

      if (n.kind === 'dir') {
        // Hexagonal folder hub
        ctx.beginPath();
        for (let s = 0; s < 6; s++) {
          const a = (Math.PI / 3) * s - Math.PI / 6;
          const hx = p.sx + Math.cos(a) * r;
          const hy = p.sy + Math.sin(a) * r;
          if (s === 0) ctx.moveTo(hx, hy);
          else ctx.lineTo(hx, hy);
        }
        ctx.closePath();
        ctx.fillStyle = col;
        ctx.fill();
        ctx.lineWidth = isSelected || isHovered ? 2.4 : 1.2;
        ctx.strokeStyle = isSelected || isHovered ? strongCol : '#00000066';
        ctx.stroke();
      } else if (n.kind === 'external') {
        // Diamond external package
        ctx.beginPath();
        ctx.moveTo(p.sx, p.sy - r);
        ctx.lineTo(p.sx + r, p.sy);
        ctx.lineTo(p.sx, p.sy + r);
        ctx.lineTo(p.sx - r, p.sy);
        ctx.closePath();
        ctx.fillStyle = col;
        ctx.fill();
        ctx.lineWidth = isSelected || isHovered ? 2 : 1;
        ctx.strokeStyle = isSelected || isHovered ? strongCol : '#00000055';
        ctx.stroke();
      } else {
        // Shaded 3D sphere for source files
        const grad = ctx.createRadialGradient(p.sx - r * 0.32, p.sy - r * 0.34, r * 0.12, p.sx, p.sy, r);
        grad.addColorStop(0, '#ffffffcc');
        grad.addColorStop(0.28, col);
        grad.addColorStop(1, '#0b0e12cc');
        ctx.fillStyle = grad;
        ctx.beginPath();
        ctx.arc(p.sx, p.sy, r, 0, Math.PI * 2);
        ctx.fill();
        ctx.lineWidth = isSelected ? 2.6 : n.in_cycle ? 2.1 : 1;
        ctx.strokeStyle = isSelected ? strongCol : n.in_cycle ? errCol : `${col}aa`;
        ctx.stroke();
      }

      if (showAllLabels || isSelected || isHovered || n.in_cycle || p.scale > 1.08) {
        ctx.font = `${isSelected || isHovered ? '600 ' : ''}${Math.max(9.5, Math.min(13, Math.round(11 * p.scale)))}px "Segoe UI", sans-serif`;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'top';
        ctx.fillStyle = isSelected || isHovered ? strongCol : textCol;
        ctx.fillText(n.label, p.sx, p.sy + r + 4);
      }
    }
    ctx.globalAlpha = 1;
  }

  $effect(() => {
    if (dimension !== '3d' || tab === 'analysis') {
      if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
      return;
    }
    const tick = () => {
      if (autoOrbit && !dragging3d) {
        camera.yaw += 0.0028;
      }
      draw3D();
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
    return () => { if (rafId) cancelAnimationFrame(rafId); rafId = 0; };
  });

  onDestroy(() => { if (rafId) cancelAnimationFrame(rafId); });
</script>

<section class="diff-view code-graph-view" aria-label="Folder dependency graph and static analysis">
  <header class="diff-header cg-header">
    <div class="cg-title-group">
      <strong>{report.folder || 'Workspace root'}</strong>
      <div class="cg-tabs" role="tablist">
        <button role="tab" aria-selected={tab === 'tree'} class={{ active: tab === 'tree' }} onclick={() => { tab = 'tree'; }}>Tree</button>
        <button role="tab" aria-selected={tab === 'deps'} class={{ active: tab === 'deps' }} onclick={() => { tab = 'deps'; }}>Dependencies</button>
        <button role="tab" aria-selected={tab === 'analysis'} class={{ active: tab === 'analysis' }} onclick={() => { tab = 'analysis'; }}>
          Analysis {#if report.findings.length}<span class="cg-badge">{report.findings.length}</span>{/if}
        </button>
      </div>
      {#if tab !== 'analysis'}
        <div class="cg-dim-toggle" role="group" aria-label="Visualization dimension">
          <button class={{ active: dimension === '2d' }} onclick={() => { dimension = '2d'; }}>2D</button>
          <button class={{ active: dimension === '3d' }} onclick={() => { dimension = '3d'; }}>3D</button>
        </div>
      {/if}
    </div>
    <div class="diff-actions cg-actions">
      <input class="cg-search" placeholder="Filter modules…" bind:value={query} aria-label="Filter graph modules" />
      {#if tab !== 'analysis'}
        <select bind:value={layout} aria-label="Graph layout" class="cg-select">
          <option value="hierarchical">Hierarchical</option>
          <option value="radial">Radial</option>
          <option value="force">Force</option>
        </select>
        <select bind:value={colorBy} aria-label="Color nodes by" class="cg-select">
          <option value="language">Color: Language</option>
          <option value="complexity">Color: Complexity</option>
          <option value="connectivity">Color: Connectivity</option>
          <option value="issues">Color: Issues</option>
        </select>
      {/if}
      {#if tab === 'deps'}
        <button class={["subtle-button", { active: showExternal }]} onclick={() => { showExternal = !showExternal; }}>External</button>
        <button class={["subtle-button", { active: cyclesOnly }]} onclick={() => { cyclesOnly = !cyclesOnly; }}>Cycles ({report.summary.cycle_count})</button>
      {/if}
      {#if tab !== 'analysis' && dimension === '3d'}
        <button class={["subtle-button", { active: autoOrbit }]} onclick={() => { autoOrbit = !autoOrbit; }}>{autoOrbit ? 'Orbit On' : 'Orbit Off'}</button>
      {/if}
      {#if tab !== 'analysis'}
        <button class="subtle-button" onclick={resetView}>Reset</button>
      {/if}
      <button class="subtle-button" onclick={() => onrefresh(report.folder)}>Refresh</button>
      <button class="icon-button" aria-label="Close dependency graph" onclick={onclose}>×</button>
    </div>
  </header>

  {#if tab === 'analysis'}
    <div class="cg-analysis">
      <div class="cg-kpis">
        <div class="cg-kpi"><span>Files</span><strong>{report.summary.total_files}</strong></div>
        <div class="cg-kpi"><span>Folders</span><strong>{report.summary.total_dirs}</strong></div>
        <div class="cg-kpi"><span>Code Lines</span><strong>{report.summary.total_code_lines.toLocaleString()}</strong></div>
        <div class="cg-kpi"><span>Internal Deps</span><strong>{report.summary.internal_edges}</strong></div>
        <div class="cg-kpi"><span>External Deps</span><strong>{report.summary.external_edges}</strong></div>
        <div class={["cg-kpi", { err: report.summary.cycle_count > 0 }]}><span>Cycles</span><strong>{report.summary.cycle_count}</strong></div>
        <div class={["cg-kpi", { warn: report.summary.unresolved_count > 0 }]}><span>Unresolved</span><strong>{report.summary.unresolved_count}</strong></div>
        <div class="cg-kpi"><span>Orphans</span><strong>{report.summary.orphan_count}</strong></div>
        <div class="cg-kpi"><span>Avg Complexity</span><strong>{report.summary.avg_complexity}</strong></div>
      </div>

      {#if report.summary.truncated}
        <p class="cg-truncated">Showing the first 800 files. Analyze a subfolder for complete coverage.</p>
      {/if}

      <div class="cg-analysis-grid">
        <section class="cg-card">
          <div class="cg-card-head">
            <h3>Static Analysis Findings ({filteredFindings.length})</h3>
            <div class="cg-sev-filters">
              {#each ['all', 'error', 'warning', 'info'] as sev}
                <button class={{ active: severityFilter === sev }} onclick={() => { severityFilter = sev as typeof severityFilter; }}>{sev}</button>
              {/each}
            </div>
          </div>
          <div class="cg-findings">
            {#each filteredFindings as finding}
              <button class="cg-finding" onclick={() => onopenFile(finding.path)}>
                <span class={["cg-sev", finding.severity]}>{finding.severity}</span>
                <div class="cg-finding-body">
                  <strong>{finding.category}: {finding.message}</strong>
                  <small>{finding.path}{finding.detail ? ` — ${finding.detail}` : ''}</small>
                </div>
              </button>
            {/each}
            {#if !filteredFindings.length}
              <p class="sidebar-hint">No issues matched the current filter.</p>
            {/if}
          </div>
        </section>

        <section class="cg-card">
          <div class="cg-card-head">
            <h3>Module Metrics ({sortedFiles.length})</h3>
            <select bind:value={sortCol} aria-label="Sort modules by" class="cg-select">
              <option value="complexity">Sort: Complexity</option>
              <option value="lines">Sort: Lines</option>
              <option value="fan_in">Sort: Fan-In</option>
              <option value="fan_out">Sort: Fan-Out</option>
              <option value="imports_count">Sort: Imports</option>
              <option value="exports_count">Sort: Exports</option>
            </select>
          </div>
          <div class="cg-table-wrap">
            <table class="cg-table">
              <thead><tr><th>File</th><th>Lang</th><th>LOC</th><th>In</th><th>Out</th><th>Exp</th><th>Cx</th></tr></thead>
              <tbody>
                {#each sortedFiles as file}
                  <tr class={{ cycle: file.in_cycle, orphan: file.is_orphan }} onclick={() => onopenFile(file.path)}>
                    <td title={file.path}>{file.path}</td>
                    <td><span class="cg-lang-dot" style:background={nodeColor(file, 'language')}></span>{file.language}</td>
                    <td>{file.lines}</td>
                    <td>{file.fan_in}</td>
                    <td>{file.fan_out}</td>
                    <td>{file.exports_count}</td>
                    <td>{file.complexity}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        </section>
      </div>
    </div>
  {:else}
    <div class="cg-workspace">
      <div class="cg-stage" bind:this={host}>
        {#if !layoutNodes.length}
          <div class="diff-empty"><p class="sidebar-hint">No nodes match this filter. Try enabling External, disabling Cycles Only, or switching to Tree.</p></div>
        {:else if dimension === '3d'}
          <canvas
            bind:this={canvas}
            class="cg-canvas"
            aria-label="Interactive 3D dependency graph"
            onpointerdown={e => {
              dragging3d = { x: e.clientX, y: e.clientY, yaw: camera.yaw, pitch: camera.pitch, panX: camera.panX, panY: camera.panY, shift: e.shiftKey || e.button === 2, moved: false };
              (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
            }}
            onpointermove={e => {
              if (dragging3d) {
                const dx = e.clientX - dragging3d.x;
                const dy = e.clientY - dragging3d.y;
                if (Math.hypot(dx, dy) > 3) dragging3d.moved = true;
                if (dragging3d.shift) {
                  camera.panX = dragging3d.panX + dx;
                  camera.panY = dragging3d.panY + dy;
                } else {
                  camera.yaw = dragging3d.yaw - dx * 0.0065;
                  camera.pitch = Math.max(-1.25, Math.min(1.25, dragging3d.pitch + dy * 0.0065));
                }
              } else {
                hoveredId = hitTest3D(e.clientX, e.clientY);
              }
            }}
            onpointerup={e => {
              if (dragging3d && !dragging3d.moved) {
                selectedId = hitTest3D(e.clientX, e.clientY);
              }
              dragging3d = null;
            }}
            onpointerleave={() => { hoveredId = null; dragging3d = null; }}
            onwheel={e => {
              e.preventDefault();
              camera.zoom = Math.max(0.35, Math.min(3.5, camera.zoom * (e.deltaY > 0 ? 0.9 : 1.1)));
            }}
            oncontextmenu={e => e.preventDefault()}
          ></canvas>
          <span class="cg-hint">Drag to orbit · Shift+Drag to pan · Scroll to zoom · Click a node to inspect</span>
        {:else}
          <svg
            class="cg-svg"
            role="application"
            viewBox="{svgBounds.x} {svgBounds.y} {svgBounds.w} {svgBounds.h}"
            aria-label="Interactive 2D dependency graph"
            onpointerdown={e => {
              if (e.target === e.currentTarget) {
                dragging2d = { x: e.clientX, y: e.clientY, px: pan2d.x, py: pan2d.y };
              }
            }}
            onpointermove={e => {
              if (dragging2d) {
                pan2d = { x: dragging2d.px + (e.clientX - dragging2d.x), y: dragging2d.py + (e.clientY - dragging2d.y) };
              }
            }}
            onpointerup={() => { dragging2d = null; }}
            onwheel={e => {
              e.preventDefault();
              zoom2d = Math.max(0.35, Math.min(3.5, zoom2d * (e.deltaY > 0 ? 0.9 : 1.1)));
            }}
          >
            <g transform="translate({pan2d.x} {pan2d.y}) scale({zoom2d})">
              {#each edgeViews as edge}
                <path
                  d={edge.d}
                  fill="none"
                  class={["cg-edge", { cycle: edge.inCycle, incoming: edge.incoming, outgoing: edge.outgoing, dimmed: edge.dimmed, tree: edge.tree }]}
                />
              {/each}
              {#each nodeViews as view (view.item.node.id)}
                <g
                  class={["cg-node2d", { selected: view.isSel, cycle: view.item.node.in_cycle }]}
                  transform="translate({view.item.x} {view.item.y})"
                  role="button"
                  tabindex="0"
                  onpointerenter={() => { hoveredId = view.item.node.id; }}
                  onpointerleave={() => { hoveredId = null; }}
                  onclick={() => { selectedId = view.item.node.id; }}
                  onkeydown={e => { if (e.key === 'Enter') selectedId = view.item.node.id; }}
                >
                  {#if view.item.node.kind === 'dir'}
                    <rect x={-view.item.radius} y={-view.item.radius * 0.72} width={view.item.radius * 2} height={view.item.radius * 1.44} rx="5" fill={view.col} stroke={view.isSel ? 'var(--strong)' : '#0006'} stroke-width={view.isSel ? 2.5 : 1} />
                  {:else if view.item.node.kind === 'external'}
                    <polygon points="0,{-view.item.radius} {view.item.radius},0 0,{view.item.radius} {-view.item.radius},0" fill={view.col} stroke={view.isSel ? 'var(--strong)' : '#0006'} stroke-width={view.isSel ? 2.5 : 1} />
                  {:else}
                    <circle r={view.item.radius} fill={view.col} stroke={view.isSel ? 'var(--strong)' : view.item.node.in_cycle ? 'var(--error)' : '#0006'} stroke-width={view.isSel || view.item.node.in_cycle ? 2.5 : 1} />
                  {/if}
                  <text y={view.item.radius + 14} text-anchor="middle" fill="var(--text)" font-size="11">{view.item.node.label}</text>
                </g>
              {/each}
            </g>
          </svg>
        {/if}
      </div>

      {#if selected}
        <aside class="cg-inspector">
          <div class="cg-inspector-head">
            <span class="cg-lang-dot" style:background={nodeColor(selected, 'language')}></span>
            <strong>{selected.label}</strong>
            <button class="icon-button" aria-label="Close inspector" onclick={() => { selectedId = null; }}>×</button>
          </div>
          <p class="cg-path">{selected.path || '(workspace root)'}</p>
          {#if selected.kind === 'file'}
            <button class="primary-button cg-open-btn" onclick={() => onopenFile(selected!.path)}>Open in Editor</button>
          {/if}
          <div class="cg-stat-grid">
            <div><span>Language</span><strong>{selected.language}</strong></div>
            <div><span>Lines</span><strong>{selected.lines}</strong></div>
            <div><span>Complexity</span><strong>{selected.complexity}</strong></div>
            <div><span>Functions</span><strong>{selected.functions}</strong></div>
            <div><span>Fan-In</span><strong>{selected.fan_in}</strong></div>
            <div><span>Fan-Out</span><strong>{selected.fan_out}</strong></div>
          </div>
          {#if selected.in_cycle}
            <p class="cg-alert err">Part of a circular dependency cycle</p>
          {/if}
          {#if selected.is_orphan}
            <p class="cg-alert warn">No incoming imports inside this folder</p>
          {/if}
          {#if selected.exports.length}
            <h4>Exports ({selected.exports.length})</h4>
            <div class="cg-pills">{#each selected.exports as exp}<span>{exp}</span>{/each}</div>
          {/if}
          {#if incoming.length}
            <h4>Imported By ({incoming.length})</h4>
            <div class="cg-link-list">{#each incoming as e}<button onclick={() => { selectedId = e.from; }}>{nodeById.get(e.from)?.label ?? e.from}</button>{/each}</div>
          {/if}
          {#if outgoing.length}
            <h4>Imports ({outgoing.length})</h4>
            <div class="cg-link-list">{#each outgoing as e}<button onclick={() => { selectedId = e.to; }}>{nodeById.get(e.to)?.label ?? e.specifier}</button>{/each}</div>
          {/if}
          {#if selectedFindings.length}
            <h4>Findings ({selectedFindings.length})</h4>
            <div class="cg-mini-findings">{#each selectedFindings as f}<p><strong>{f.severity}:</strong> {f.message}</p>{/each}</div>
          {/if}
        </aside>
      {/if}
    </div>
  {/if}
</section>
