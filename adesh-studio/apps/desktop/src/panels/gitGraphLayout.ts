import type { GitCommit } from '../ipc/generated/GitCommit';

export const GRAPH_COLORS = [
  '#f5a85d',
  '#5ec8ff',
  '#6ee7b7',
  '#c084fc',
  '#fb7185',
  '#facc15',
  '#38bdf8',
  '#a3e635',
] as const;

export interface GraphEdge {
  readonly fromLane: number;
  readonly toLane: number;
  readonly color: string;
  readonly isMerge: boolean;
}

export interface GraphRow {
  readonly commit: GitCommit;
  readonly lane: number;
  readonly color: string;
  readonly activeLanes: number;
  readonly passThrough: readonly { lane: number; color: string }[];
  readonly incoming: readonly GraphEdge[];
  readonly outgoing: readonly GraphEdge[];
  readonly isHead: boolean;
  readonly isMerge: boolean;
  readonly parsedRefs: readonly { label: string; kind: 'head' | 'tag' | 'remote' | 'branch' }[];
}

export function parseRefBadges(refs: readonly string[]): GraphRow['parsedRefs'] {
  const out: { label: string; kind: 'head' | 'tag' | 'remote' | 'branch' }[] = [];
  for (const raw of refs) {
    const r = raw.trim();
    if (!r) continue;
    if (r.startsWith('HEAD -> ')) {
      out.push({ label: r.slice('HEAD -> '.length), kind: 'head' });
    } else if (r === 'HEAD') {
      out.push({ label: 'HEAD', kind: 'head' });
    } else if (r.startsWith('tag: ')) {
      out.push({ label: r.slice('tag: '.length), kind: 'tag' });
    } else if (r.includes('/')) {
      out.push({ label: r, kind: 'remote' });
    } else {
      out.push({ label: r, kind: 'branch' });
    }
  }
  return out;
}

/**
 * Compute VS Code-style multi-lane SVG commit graph layout in topological order.
 */
export function layoutCommitGraph(commits: readonly GitCommit[]): { rows: GraphRow[]; maxLanes: number } {
  const lanes: (string | null)[] = [];
  const rows: GraphRow[] = [];
  let maxLanes = 1;

  for (const commit of commits) {
    const parents = commit.parents ?? [];
    const refs = commit.refs ?? [];
    const incoming: GraphEdge[] = [];
    const outgoing: GraphEdge[] = [];
    const passThrough: { lane: number; color: string }[] = [];

    let lane = lanes.indexOf(commit.hash);
    if (lane === -1) {
      lane = lanes.indexOf(null);
      if (lane === -1) {
        lane = lanes.length;
        lanes.push(commit.hash);
      } else {
        lanes[lane] = commit.hash;
      }
    }

    const color = GRAPH_COLORS[lane % GRAPH_COLORS.length];

    // Record incoming edges from any lanes that were expecting this commit.
    for (let i = 0; i < lanes.length; i++) {
      if (lanes[i] === commit.hash) {
        if (i !== lane) {
          incoming.push({ fromLane: i, toLane: lane, color: GRAPH_COLORS[i % GRAPH_COLORS.length], isMerge: false });
          lanes[i] = null;
        }
      } else if (lanes[i] !== null) {
        passThrough.push({ lane: i, color: GRAPH_COLORS[i % GRAPH_COLORS.length] });
      }
    }

    // Reserve outgoing lanes for parents.
    if (parents.length === 0) {
      lanes[lane] = null;
    } else {
      lanes[lane] = parents[0];
      outgoing.push({ fromLane: lane, toLane: lane, color, isMerge: false });
      for (let p = 1; p < parents.length; p++) {
        const parent = parents[p];
        let pLane = lanes.indexOf(parent);
        if (pLane === -1) {
          pLane = lanes.indexOf(null);
          if (pLane === -1) {
            pLane = lanes.length;
            lanes.push(parent);
          } else {
            lanes[pLane] = parent;
          }
        }
        outgoing.push({
          fromLane: lane,
          toLane: pLane,
          color: GRAPH_COLORS[pLane % GRAPH_COLORS.length],
          isMerge: true,
        });
      }
    }

    while (lanes.length > 0 && lanes[lanes.length - 1] === null) lanes.pop();
    const activeLanes = Math.max(lane + 1, lanes.length);
    if (activeLanes > maxLanes) maxLanes = activeLanes;

    const parsedRefs = parseRefBadges(refs);
    rows.push({
      commit,
      lane,
      color,
      activeLanes,
      passThrough,
      incoming,
      outgoing,
      isHead: parsedRefs.some(r => r.kind === 'head'),
      isMerge: parents.length > 1,
      parsedRefs,
    });
  }

  return { rows, maxLanes };
}
