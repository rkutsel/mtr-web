/**
 * Deterministic layout for the hop graph.
 *
 * Columns are TTLs (column 0 is the probing agent), rows are the distinct
 * addresses seen at that TTL across the supplied paths. The first path (the
 * "from" path, else the "to" path) always occupies row 0, so the path being
 * left reads as a straight line and alternatives branch below it. The same
 * input always produces the same coordinates; there is no force simulation.
 */
import type { PathInfo } from "../api/types";

export const COL_WIDTH = 200;
export const ROW_HEIGHT = 96;

export type HighlightState = "both" | "from" | "to" | "other" | "neutral";

export type HopGraphNode = {
  id: string;
  ttl: number;
  /** `null` for the source node and for unanswered hops (`* * *`). */
  ip: string | null;
  asn: number | null;
  row: number;
  x: number;
  y: number;
  isSource: boolean;
  state: HighlightState;
  /** Hashes of the supplied paths that pass through this node. */
  pathHashes: string[];
};

export type HopGraphEdge = {
  id: string;
  source: string;
  target: string;
  state: HighlightState;
  pathHashes: string[];
  /**
   * True when the edge only exists because two TTLs both answered from several addresses
   * (ECMP): the probes do not say which address of one TTL leads to which of the next, so
   * the full cross product is drawn as a guess. Single-address neighbours are solid.
   */
  inferred: boolean;
};

export type HopGraph = {
  nodes: HopGraphNode[];
  edges: HopGraphEdge[];
  columns: number;
  rows: number;
  width: number;
  height: number;
};

export type HopGraphOptions = {
  /** Path the route left (`from_path_hash` of the selected change). */
  from?: string | null;
  /** Path the route moved to (`to_path_hash`). */
  to?: string | null;
};

export const SOURCE_ID = "source";

function nodeId(ttl: number, ip: string | null): string {
  return `${ttl}|${ip ?? "*"}`;
}

function stateOf(hashes: readonly string[], opts: HopGraphOptions, inferred = false): HighlightState {
  const from = opts.from ?? null;
  const to = opts.to ?? null;
  if (from === null && to === null) return "neutral";
  const inFrom = from !== null && hashes.includes(from);
  const inTo = to !== null && hashes.includes(to);
  // A guessed edge is never evidence that both paths share a link.
  if (inFrom && inTo) return inferred ? "other" : "both";
  if (inFrom) return "from";
  if (inTo) return "to";
  return "other";
}

/** Paths in layout priority order: from, to, then the rest by hash. */
function orderPaths(paths: readonly PathInfo[], opts: HopGraphOptions): PathInfo[] {
  const rank = (p: PathInfo): number => (p.path_hash === opts.from ? 0 : p.path_hash === opts.to ? 1 : 2);
  const seen = new Set<string>();
  const unique = paths.filter((p) => (seen.has(p.path_hash) ? false : (seen.add(p.path_hash), true)));
  return unique.sort((a, b) => rank(a) - rank(b) || a.path_hash.localeCompare(b.path_hash));
}

export function buildHopGraph(paths: readonly PathInfo[], opts: HopGraphOptions = {}): HopGraph {
  const ordered = orderPaths(paths, opts);
  const nodes = new Map<string, HopGraphNode>();
  const edges = new Map<string, HopGraphEdge>();
  // Edges observed as a real adjacency (not a cross product) in at least one path.
  const solidEdges = new Set<string>();
  const nextRow = new Map<number, number>();

  const source: HopGraphNode = {
    id: SOURCE_ID,
    ttl: 0,
    ip: null,
    asn: null,
    row: 0,
    x: 0,
    y: 0,
    isSource: true,
    state: "neutral",
    pathHashes: [],
  };
  nodes.set(SOURCE_ID, source);
  nextRow.set(0, 1);

  for (const path of ordered) {
    const hops = [...path.hops].sort((a, b) => a.ttl - b.ttl);
    let previous: string[] = [SOURCE_ID];
    for (const hop of hops) {
      const addrs: (string | null)[] = hop.addrs.length > 0 ? [...new Set(hop.addrs)] : [null];
      const current: string[] = [];
      for (const ip of addrs) {
        const id = nodeId(hop.ttl, ip);
        let node = nodes.get(id);
        if (!node) {
          const row = nextRow.get(hop.ttl) ?? 0;
          nextRow.set(hop.ttl, row + 1);
          node = {
            id,
            ttl: hop.ttl,
            ip,
            asn: null,
            row,
            x: hop.ttl * COL_WIDTH,
            y: row * ROW_HEIGHT,
            isSource: false,
            state: "neutral",
            pathHashes: [],
          };
          nodes.set(id, node);
        }
        const idx = ip === null ? -1 : hop.addrs.indexOf(ip);
        const asn = idx >= 0 ? (hop.asns[idx] ?? null) : null;
        if (node.asn === null && asn !== null) node.asn = asn;
        if (!node.pathHashes.includes(path.path_hash)) node.pathHashes.push(path.path_hash);
        current.push(id);
      }
      const crossProduct = previous.length > 1 && current.length > 1;
      for (const src of previous) {
        for (const dst of current) {
          const id = `${src}>${dst}`;
          let edge = edges.get(id);
          if (!edge) {
            edge = { id, source: src, target: dst, state: "neutral", pathHashes: [], inferred: false };
            edges.set(id, edge);
          }
          if (!crossProduct) solidEdges.add(id);
          if (!edge.pathHashes.includes(path.path_hash)) edge.pathHashes.push(path.path_hash);
        }
      }
      previous = current;
    }
  }

  // The source belongs to every path.
  source.pathHashes = ordered.map((p) => p.path_hash);

  const nodeList = [...nodes.values()].sort((a, b) => a.ttl - b.ttl || a.row - b.row);
  for (const node of nodeList) node.state = stateOf(node.pathHashes, opts);
  const edgeList = [...edges.values()].sort((a, b) => a.id.localeCompare(b.id));
  for (const edge of edgeList) {
    edge.inferred = !solidEdges.has(edge.id);
    edge.state = stateOf(edge.pathHashes, opts, edge.inferred);
  }

  const columns = nodeList.reduce((m, n) => Math.max(m, n.ttl + 1), 1);
  const rows = nodeList.reduce((m, n) => Math.max(m, n.row + 1), 1);
  return {
    nodes: nodeList,
    edges: edgeList,
    columns,
    rows,
    width: columns * COL_WIDTH,
    height: rows * ROW_HEIGHT,
  };
}

/** Most nodes in any single TTL column (the graph's visual height, in nodes). */
export function maxNodesPerTtl(graph: Pick<HopGraph, "nodes">): number {
  const counts = new Map<number, number>();
  for (const n of graph.nodes) counts.set(n.ttl, (counts.get(n.ttl) ?? 0) + 1);
  return Math.max(1, ...counts.values());
}

/** TTLs where the two paths do not share the same node set (for captions). */
export function divergingTtls(graph: HopGraph): number[] {
  const ttls = new Set<number>();
  for (const n of graph.nodes) {
    if (n.state === "from" || n.state === "to") ttls.add(n.ttl);
  }
  return [...ttls].sort((a, b) => a - b);
}
