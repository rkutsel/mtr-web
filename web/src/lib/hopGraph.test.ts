import { describe, expect, it } from "vitest";
import type { PathInfo } from "../api/types";
import { buildHopGraph, COL_WIDTH, divergingTtls, maxNodesPerTtl, ROW_HEIGHT, SOURCE_ID } from "./hopGraph";

function path(hash: string, hops: [number, string[], (number | null)[]][]): PathInfo {
  return {
    path_hash: hash,
    as_path_hash: `as-${hash}`,
    as_path: [],
    hops: hops.map(([ttl, addrs, asns]) => ({ ttl, addrs, asns })),
    first_seen_at: "2026-01-01T00:00:00Z",
    last_seen_at: null,
    run_count: 1,
  };
}

const A = path("aaaa", [
  [1, ["10.0.0.1"], [64500]],
  [2, ["10.0.1.1"], [64500]],
  [3, ["198.51.100.9"], [64501]],
  [4, ["1.1.1.1"], [13335]],
]);
const B = path("bbbb", [
  [1, ["10.0.0.1"], [64500]],
  [2, ["10.0.2.1"], [64502]],
  [3, ["198.51.100.9"], [64501]],
  [4, ["1.1.1.1"], [13335]],
]);

describe("buildHopGraph", () => {
  it("lays out columns by TTL and puts the from-path on row 0", () => {
    const g = buildHopGraph([B, A], { from: "aaaa", to: "bbbb" });
    const byId = new Map(g.nodes.map((n) => [n.id, n]));
    expect(byId.get(SOURCE_ID)?.x).toBe(0);
    expect(byId.get("2|10.0.1.1")).toMatchObject({ row: 0, x: 2 * COL_WIDTH, y: 0 });
    expect(byId.get("2|10.0.2.1")).toMatchObject({ row: 1, y: ROW_HEIGHT });
    expect(g.columns).toBe(5);
    expect(g.rows).toBe(2);
  });

  it("is deterministic regardless of input order", () => {
    const g1 = buildHopGraph([A, B], { from: "aaaa", to: "bbbb" });
    const g2 = buildHopGraph([B, A], { from: "aaaa", to: "bbbb" });
    expect(g2).toEqual(g1);
  });

  it("classifies nodes and edges as from, to or shared", () => {
    const g = buildHopGraph([A, B], { from: "aaaa", to: "bbbb" });
    const state = (id: string) => g.nodes.find((n) => n.id === id)?.state;
    expect(state("1|10.0.0.1")).toBe("both");
    expect(state("2|10.0.1.1")).toBe("from");
    expect(state("2|10.0.2.1")).toBe("to");
    expect(g.edges.find((e) => e.id === "1|10.0.0.1>2|10.0.1.1")?.state).toBe("from");
    expect(g.edges.find((e) => e.id === "3|198.51.100.9>4|1.1.1.1")?.state).toBe("both");
    expect(divergingTtls(g)).toEqual([2]);
  });

  it("marks unrelated paths as other and everything neutral without a selection", () => {
    const C = path("cccc", [[1, ["10.9.9.9"], [null]]]);
    const sel = buildHopGraph([A, B, C], { from: "aaaa", to: "bbbb" });
    expect(sel.nodes.find((n) => n.id === "1|10.9.9.9")?.state).toBe("other");
    const none = buildHopGraph([A, B]);
    expect(none.nodes.every((n) => n.state === "neutral")).toBe(true);
  });

  it("carries ASNs onto nodes", () => {
    const g = buildHopGraph([A]);
    expect(g.nodes.find((n) => n.id === "4|1.1.1.1")?.asn).toBe(13335);
  });

  it("handles unanswered hops and ECMP hops", () => {
    const P = path("pppp", [
      [1, [], []],
      [2, ["10.0.0.2", "10.0.0.3"], [null, 64500]],
      [3, ["8.8.8.8"], [15169]],
    ]);
    const g = buildHopGraph([P]);
    expect(g.nodes.find((n) => n.id === "1|*")?.ip).toBeNull();
    expect(g.nodes.filter((n) => n.ttl === 2).map((n) => n.row)).toEqual([0, 1]);
    expect(g.edges.map((e) => e.id)).toContain("2|10.0.0.2>3|8.8.8.8");
    expect(g.edges.map((e) => e.id)).toContain("2|10.0.0.3>3|8.8.8.8");
    expect(g.nodes.find((n) => n.id === "2|10.0.0.3")?.asn).toBe(64500);
  });

  it("returns just the source for no paths", () => {
    const g = buildHopGraph([]);
    expect(g.nodes).toHaveLength(1);
    expect(g.edges).toHaveLength(0);
  });
});

describe("inferred ECMP edges", () => {
  const ECMP = path("eeee", [
    [1, ["10.0.0.1"], [64500]],
    [2, ["10.0.1.1", "10.0.1.2"], [64500, 64500]],
    [3, ["10.0.2.1", "10.0.2.2"], [64501, 64501]],
    [4, ["1.1.1.1"], [13335]],
  ]);

  it("draws the {A,B}x{C,D} cross product as four inferred edges", () => {
    const g = buildHopGraph([ECMP]);
    const between = g.edges.filter((e) => e.source.startsWith("2|") && e.target.startsWith("3|"));
    expect(between).toHaveLength(4);
    expect(between.every((e) => e.inferred)).toBe(true);
  });

  it("keeps edges next to a single-address hop solid", () => {
    const g = buildHopGraph([ECMP]);
    const solid = g.edges.filter((e) => !e.inferred).map((e) => e.id);
    expect(solid).toEqual(["1|10.0.0.1>2|10.0.1.1", "1|10.0.0.1>2|10.0.1.2", "3|10.0.2.1>4|1.1.1.1", "3|10.0.2.2>4|1.1.1.1", "source>1|10.0.0.1"]);
    const single = buildHopGraph([A]);
    expect(single.edges.every((e) => !e.inferred)).toBe(true);
  });

  it("treats an edge as solid when any path observed it as a real adjacency", () => {
    const direct = path("dddd", [
      [2, ["10.0.1.1"], [64500]],
      [3, ["10.0.2.1"], [64501]],
    ]);
    const g = buildHopGraph([ECMP, direct]);
    expect(g.edges.find((e) => e.id === "2|10.0.1.1>3|10.0.2.1")?.inferred).toBe(false);
    expect(g.edges.find((e) => e.id === "2|10.0.1.2>3|10.0.2.2")?.inferred).toBe(true);
  });

  it("does not report inferred edges as shared between the from and to paths", () => {
    const sibling = { ...ECMP, path_hash: "ffff" };
    const g = buildHopGraph([ECMP, sibling], { from: "eeee", to: "ffff" });
    const inferred = g.edges.filter((e) => e.inferred);
    expect(inferred).toHaveLength(4);
    expect(inferred.every((e) => e.state !== "both")).toBe(true);
    expect(g.edges.find((e) => e.id === "1|10.0.0.1>2|10.0.1.1")?.state).toBe("both");
  });

  it("sizes the graph by the most nodes in one TTL", () => {
    expect(maxNodesPerTtl(buildHopGraph([ECMP]))).toBe(2);
    expect(maxNodesPerTtl(buildHopGraph([]))).toBe(1);
  });
});
