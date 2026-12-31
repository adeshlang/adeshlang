import type { FolderAnalysis } from '../ipc/generated/FolderAnalysis';
import type { GraphNode } from '../ipc/generated/GraphNode';
import type { GraphEdge } from '../ipc/generated/GraphEdge';

export type GraphTab = 'tree' | 'deps' | 'analysis';
export type GraphLayout = 'hierarchical' | 'radial' | 'force';
export type ColorBy = 'language' | 'complexity' | 'connectivity' | 'issues';

export interface Point3D {
  x: number;
  y: number;
  z: number;
}

export interface Camera3D {
  yaw: number;
  pitch: number;
  zoom: number;
  panX: number;
  panY: number;
}

export interface ProjectedPoint {
  sx: number;
  sy: number;
  depth: number;
  scale: number;
  visible: boolean;
}

export interface LayoutNode {
  node: GraphNode;
  x: number;
  y: number;
  z: number;
  radius: number;
}

const LANG_COLORS: Record<string, string> = {
  adesh: '#f5a85d',
  adl: '#f2cc60',
  rust: '#ff8f73',
  typescript: '#5ec8ff',
  tsx: '#66d9ff',
  javascript: '#ffe066',
  jsx: '#ffd43b',
  svelte: '#ff7b54',
  python: '#7ee787',
  go: '#67e8f9',
  c: '#a5b8ff',
  cpp: '#c084fc',
  json: '#b4bcc4',
  toml: '#d8b4fe',
  yaml: '#f9a8d4',
  markdown: '#94a3b8',
  css: '#7dd3fc',
  html: '#ffa657',
  folder: '#e2cc7a',
  external: '#9ea8ff',
};

export function nodeColor(node: GraphNode, colorBy: ColorBy): string {
  if (colorBy === 'issues') {
    if (node.in_cycle) return '#ff5c77';
    if (node.complexity >= 25 || node.fan_out >= 10) return '#f59e0b';
    if (node.is_orphan) return '#64748b';
    return '#4ade80';
  }
  if (colorBy === 'complexity') {
    if (node.kind === 'dir') return '#e2cc7a';
    if (node.kind === 'external') return '#9ea8ff';
    if (node.complexity >= 25) return '#ff5c77';
    if (node.complexity >= 12) return '#f5a85d';
    if (node.complexity >= 6) return '#f2cc60';
    return '#6ee7b7';
  }
  if (colorBy === 'connectivity') {
    if (node.kind === 'dir') return '#e2cc7a';
    if (node.kind === 'external') return '#9ea8ff';
    const degree = node.fan_in + node.fan_out;
    if (degree >= 8) return '#ff6b8b';
    if (degree >= 5) return '#f5a85d';
    if (degree >= 2) return '#5ec8ff';
    return '#7dd3fc';
  }
  return LANG_COLORS[node.language] ?? '#94a3b8';
}

export function nodeRadius(node: GraphNode): number {
  if (node.kind === 'dir') return node.depth === 0 ? 18 : 13;
  if (node.kind === 'external') return 9;
  const scaled = Math.sqrt(Math.max(10, node.lines)) * 0.55;
  return Math.max(8, Math.min(20, scaled));
}

function hashSeed(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

export function filterGraph(
  report: FolderAnalysis,
  tab: GraphTab,
  options: { showExternal: boolean; cyclesOnly: boolean; query: string },
): { nodes: GraphNode[]; edges: GraphEdge[] } {
  const q = options.query.trim().toLowerCase();
  if (tab === 'tree') {
    const baseNodes = report.nodes.filter(n => n.kind !== 'external');
    const kept = new Set(
      baseNodes
        .filter(n => !q || n.path.toLowerCase().includes(q) || n.label.toLowerCase().includes(q))
        .map(n => n.id),
    );
    if (q) {
      const byId = new Map(baseNodes.map(n => [n.id, n]));
      for (const id of [...kept]) {
        let cur = byId.get(id)?.parent ?? null;
        while (cur && !kept.has(cur)) {
          kept.add(cur);
          cur = byId.get(cur)?.parent ?? null;
        }
      }
    }
    const nodes = baseNodes.filter(n => kept.has(n.id));
    const edges = report.edges.filter(e => e.kind === 'contains' && kept.has(e.from) && kept.has(e.to));
    return { nodes, edges };
  }

  // Dependency graph mode
  let edges = report.edges.filter(e => e.kind !== 'contains');
  if (!options.showExternal) edges = edges.filter(e => !e.to.startsWith('ext:'));
  if (options.cyclesOnly) edges = edges.filter(e => e.in_cycle);

  const edgeNodes = new Set<string>();
  for (const e of edges) {
    edgeNodes.add(e.from);
    edgeNodes.add(e.to);
  }

  let nodes = report.nodes.filter(n => {
    if (n.kind === 'dir') return false;
    if (n.kind === 'external' && !options.showExternal) return false;
    if (options.cyclesOnly && !n.in_cycle) return false;
    if (options.cyclesOnly && !edgeNodes.has(n.id)) return false;
    return true;
  });

  if (q) {
    const matches = new Set(
      nodes.filter(n => n.path.toLowerCase().includes(q) || n.label.toLowerCase().includes(q)).map(n => n.id),
    );
    const keep = new Set(matches);
    for (const e of edges) {
      if (matches.has(e.from) || matches.has(e.to)) {
        keep.add(e.from);
        keep.add(e.to);
      }
    }
    nodes = nodes.filter(n => keep.has(n.id));
    edges = edges.filter(e => keep.has(e.from) && keep.has(e.to));
  }

  return { nodes, edges };
}

export function computeLayout(
  nodes: GraphNode[],
  edges: GraphEdge[],
  layout: GraphLayout,
  mode: 'tree' | 'deps',
): LayoutNode[] {
  if (!nodes.length) return [];

  if (layout === 'radial') {
    const groups = new Map<number, GraphNode[]>();
    for (const n of nodes) {
      const ring = mode === 'tree'
        ? n.depth
        : n.kind === 'external'
          ? 3
          : n.fan_in >= 4 ? 0 : n.fan_in >= 2 ? 1 : 2;
      const list = groups.get(ring) ?? [];
      list.push(n);
      groups.set(ring, list);
    }
    const result: LayoutNode[] = [];
    for (const [ring, list] of [...groups.entries()].sort((a, b) => a[0] - b[0])) {
      if (ring === 0 && list.length === 1) {
        result.push({ node: list[0], x: 0, y: 0, z: 0, radius: nodeRadius(list[0]) });
        continue;
      }
      const radius = 110 + ring * 135;
      list.forEach((node, idx) => {
        const angle = (idx / Math.max(1, list.length)) * Math.PI * 2 - Math.PI / 2;
        const zWave = mode === 'tree' ? -ring * 75 : Math.sin(angle * 2) * 55 + (node.in_cycle ? 80 : 0);
        result.push({
          node,
          x: Math.cos(angle) * radius,
          y: Math.sin(angle) * radius * (mode === 'tree' ? 0.72 : 1),
          z: zWave,
          radius: nodeRadius(node),
        });
      });
    }
    return result;
  }

  if (layout === 'force') {
    const items: LayoutNode[] = nodes.map((node, idx) => {
      const seed = hashSeed(node.id);
      const angle = (idx / Math.max(1, nodes.length)) * Math.PI * 2;
      const dist = 120 + ((seed % 180));
      return {
        node,
        x: Math.cos(angle) * dist,
        y: Math.sin(angle) * dist,
        z: ((seed >>> 8) % 240) - 120,
        radius: nodeRadius(node),
      };
    });
    const byId = new Map(items.map(i => [i.node.id, i]));
    const iterations = Math.min(80, Math.max(30, 110 - items.length));
    for (let iter = 0; iter < iterations; iter++) {
      // Repulsion
      for (let i = 0; i < items.length; i++) {
        for (let j = i + 1; j < items.length; j++) {
          const a = items[i];
          const b = items[j];
          const dx = b.x - a.x || 0.1;
          const dy = b.y - a.y || 0.1;
          const dz = b.z - a.z || 0.1;
          const distSq = dx * dx + dy * dy + dz * dz + 40;
          const dist = Math.sqrt(distSq);
          const force = Math.min(18, 4200 / distSq);
          const fx = (dx / dist) * force;
          const fy = (dy / dist) * force;
          const fz = (dz / dist) * force;
          a.x -= fx; a.y -= fy; a.z -= fz;
          b.x += fx; b.y += fy; b.z += fz;
        }
      }
      // Spring attraction along edges
      for (const e of edges) {
        const a = byId.get(e.from);
        const b = byId.get(e.to);
        if (!a || !b) continue;
        const dx = b.x - a.x;
        const dy = b.y - a.y;
        const dz = b.z - a.z;
        const dist = Math.sqrt(dx * dx + dy * dy + dz * dz) || 1;
        const target = 115;
        const pull = (dist - target) * 0.045;
        const fx = (dx / dist) * pull;
        const fy = (dy / dist) * pull;
        const fz = (dz / dist) * pull;
        a.x += fx; a.y += fy; a.z += fz;
        b.x -= fx; b.y -= fy; b.z -= fz;
      }
      // Gentle gravity toward center
      for (const a of items) {
        a.x *= 0.96;
        a.y *= 0.96;
        a.z *= 0.96;
      }
    }
    return items;
  }

  // Hierarchical (layered) layout
  const layerOf = new Map<string, number>();
  if (mode === 'tree') {
    for (const n of nodes) layerOf.set(n.id, n.depth);
  } else {
    const incoming = new Map<string, number>();
    const adj = new Map<string, string[]>();
    for (const n of nodes) incoming.set(n.id, 0);
    for (const e of edges) {
      if (!incoming.has(e.from) || !incoming.has(e.to)) continue;
      if (e.in_cycle) continue;
      incoming.set(e.to, (incoming.get(e.to) ?? 0) + 1);
      const list = adj.get(e.from) ?? [];
      list.push(e.to);
      adj.set(e.from, list);
    }
    const queue: string[] = [];
    for (const n of nodes) {
      if ((incoming.get(n.id) ?? 0) === 0 && n.kind !== 'external') {
        layerOf.set(n.id, 0);
        queue.push(n.id);
      }
    }
    while (queue.length) {
      const id = queue.shift()!;
      const layer = layerOf.get(id) ?? 0;
      for (const next of adj.get(id) ?? []) {
        const nextLayer = Math.max(layerOf.get(next) ?? 0, layer + 1);
        layerOf.set(next, Math.min(8, nextLayer));
        const rem = (incoming.get(next) ?? 1) - 1;
        incoming.set(next, rem);
        if (rem <= 0) queue.push(next);
      }
    }
    const maxAssigned = Math.max(0, ...layerOf.values());
    for (const n of nodes) {
      if (!layerOf.has(n.id)) layerOf.set(n.id, n.kind === 'external' ? maxAssigned + 1 : n.depth);
    }
  }

  const layers = new Map<number, GraphNode[]>();
  for (const n of nodes) {
    const l = layerOf.get(n.id) ?? 0;
    const list = layers.get(l) ?? [];
    list.push(n);
    layers.set(l, list);
  }
  const sortedLayers = [...layers.keys()].sort((a, b) => a - b);
  const yGap = 115;
  const xGap = 138;
  const midLayer = (sortedLayers.length - 1) / 2;
  const result: LayoutNode[] = [];

  for (let li = 0; li < sortedLayers.length; li++) {
    const list = layers.get(sortedLayers[li])!;
    list.sort((a, b) => a.path.localeCompare(b.path));
    const maxCols = Math.max(1, Math.min(8, Math.ceil(Math.sqrt(list.length) * 1.6)));
    const y = (li - midLayer) * yGap;
    list.forEach((node, idx) => {
      const col = idx % maxCols;
      const row = Math.floor(idx / maxCols);
      const rowCount = Math.min(maxCols, list.length - row * maxCols);
      const x = (col - (rowCount - 1) / 2) * xGap;
      const totalRows = Math.ceil(list.length / maxCols);
      const z = (row - (totalRows - 1) / 2) * 95 + (node.in_cycle ? 55 : 0);
      result.push({ node, x, y, z, radius: nodeRadius(node) });
    });
  }

  return result;
}

export function project3D(
  point: Point3D,
  camera: Camera3D,
  width: number,
  height: number,
): ProjectedPoint {
  const cosY = Math.cos(camera.yaw);
  const sinY = Math.sin(camera.yaw);
  const cosP = Math.cos(camera.pitch);
  const sinP = Math.sin(camera.pitch);

  // Rotate around Y axis (yaw)
  const x1 = point.x * cosY - point.z * sinY;
  const z1 = point.x * sinY + point.z * cosY;
  // Rotate around X axis (pitch)
  const y2 = point.y * cosP - z1 * sinP;
  const z2 = point.y * sinP + z1 * cosP;

  const fov = 720;
  const distance = 680;
  const depth = distance + z2;
  if (depth <= 60) {
    return { sx: 0, sy: 0, depth, scale: 0, visible: false };
  }
  const scale = (fov / depth) * camera.zoom;
  return {
    sx: width / 2 + camera.panX + x1 * scale,
    sy: height / 2 + camera.panY + y2 * scale,
    depth,
    scale,
    visible: true,
  };
}
