import { describe, expect, it } from 'vitest';
import { computeLayout, filterGraph, nodeColor, project3D } from './codeGraphLayout';
import type { FolderAnalysis } from '../ipc/generated/FolderAnalysis';

const sample: FolderAnalysis = {
  folder: 'src',
  nodes: [
    { id: 'dir:.', label: 'src', path: 'src', parent: null, kind: 'dir', depth: 0, language: 'folder', lines: 0, code_lines: 0, comment_lines: 0, bytes: 0, functions: 0, types: 0, complexity: 0, imports_count: 0, exports_count: 0, fan_in: 0, fan_out: 0, exports: [], in_cycle: false, is_orphan: false },
    { id: 'a.ts', label: 'a.ts', path: 'src/a.ts', parent: 'dir:.', kind: 'file', depth: 1, language: 'typescript', lines: 80, code_lines: 60, comment_lines: 5, bytes: 1200, functions: 3, types: 1, complexity: 8, imports_count: 1, exports_count: 1, fan_in: 1, fan_out: 1, exports: ['a'], in_cycle: true, is_orphan: false },
    { id: 'b.ts', label: 'b.ts', path: 'src/b.ts', parent: 'dir:.', kind: 'file', depth: 1, language: 'typescript', lines: 120, code_lines: 90, comment_lines: 10, bytes: 1900, functions: 4, types: 0, complexity: 26, imports_count: 2, exports_count: 1, fan_in: 1, fan_out: 1, exports: ['b'], in_cycle: true, is_orphan: false },
    { id: 'ext:lodash', label: 'lodash', path: 'ext:lodash', parent: null, kind: 'external', depth: 1, language: 'external', lines: 0, code_lines: 0, comment_lines: 0, bytes: 0, functions: 0, types: 0, complexity: 0, imports_count: 0, exports_count: 0, fan_in: 1, fan_out: 0, exports: [], in_cycle: false, is_orphan: false },
  ],
  edges: [
    { from: 'dir:.', to: 'a.ts', kind: 'contains', specifier: '', resolved: true, in_cycle: false },
    { from: 'dir:.', to: 'b.ts', kind: 'contains', specifier: '', resolved: true, in_cycle: false },
    { from: 'a.ts', to: 'b.ts', kind: 'import', specifier: './b', resolved: true, in_cycle: true },
    { from: 'b.ts', to: 'a.ts', kind: 'import', specifier: './a', resolved: true, in_cycle: true },
    { from: 'b.ts', to: 'ext:lodash', kind: 'import', specifier: 'lodash', resolved: true, in_cycle: false },
  ],
  cycles: [{ nodes: ['a.ts', 'b.ts'] }],
  findings: [],
  summary: { total_files: 2, total_dirs: 0, total_lines: 200, total_code_lines: 150, internal_edges: 2, external_edges: 1, cycle_count: 1, orphan_count: 0, unresolved_count: 0, avg_complexity: 17, truncated: false },
};

describe('codeGraphLayout', () => {
  it('filters tree mode without external packages and deps mode with cyclesOnly / external toggles', () => {
    const tree = filterGraph(sample, 'tree', { showExternal: true, cyclesOnly: false, query: '' });
    expect(tree.nodes.some(n => n.kind === 'external')).toBe(false);
    expect(tree.edges.every(e => e.kind === 'contains')).toBe(true);

    const noExt = filterGraph(sample, 'deps', { showExternal: false, cyclesOnly: false, query: '' });
    expect(noExt.nodes.some(n => n.kind === 'external')).toBe(false);
    expect(noExt.edges.length).toBe(2);

    const cycles = filterGraph(sample, 'deps', { showExternal: true, cyclesOnly: true, query: '' });
    expect(cycles.nodes.map(n => n.id).sort()).toEqual(['a.ts', 'b.ts']);
  });

  it('computes finite 3D coordinates for hierarchical, radial, and force layouts', () => {
    const { nodes, edges } = filterGraph(sample, 'deps', { showExternal: true, cyclesOnly: false, query: '' });
    for (const layout of ['hierarchical', 'radial', 'force'] as const) {
      const placed = computeLayout(nodes, edges, layout, 'deps');
      expect(placed.length).toBe(nodes.length);
      for (const p of placed) {
        expect(Number.isFinite(p.x)).toBe(true);
        expect(Number.isFinite(p.y)).toBe(true);
        expect(Number.isFinite(p.z)).toBe(true);
      }
    }
  });

  it('projects 3D points cleanly and colors nodes by issues and complexity', () => {
    const p = project3D({ x: 0, y: 0, z: 0 }, { yaw: 0.4, pitch: 0.3, zoom: 1, panX: 0, panY: 0 }, 800, 600);
    expect(p.visible).toBe(true);
    expect(p.sx).toBeCloseTo(400);
    expect(p.sy).toBeCloseTo(300);
    expect(nodeColor(sample.nodes[1], 'issues')).toBe('#ff5c77');
    expect(nodeColor(sample.nodes[2], 'complexity')).toBe('#ff5c77');
  });
});
