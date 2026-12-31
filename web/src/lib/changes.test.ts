import { describe, expect, it } from "vitest";
import type { PathInfo, RouteChange } from "../api/types";
import {
  UNREACHABLE_HINT,
  chainLabel,
  chainOf,
  changeHref,
  compactHops,
  describeChange,
  flapSummary,
  groupChanges,
  isPathChange,
  kindMeta,
  kindsInGroup,
  pathLabels,
  pathLookup,
  sortAscending,
  stepChange,
} from "./changes";

function change(id: string, at: string, over: Partial<RouteChange> = {}): RouteChange {
  return {
    id,
    agent_id: "a1",
    agent_name: "fra-1",
    target_id: "t1",
    target_name: "cloudflare",
    at,
    kind: "ip_path",
    from_path_hash: "aaaa",
    to_path_hash: "bbbb",
    flapping: false,
    details: {},
    ...over,
  };
}

describe("unknown kinds from a newer server", () => {
  it("get a readable label, a neutral colour and no detail", () => {
    const kind = "loss_started" as RouteChange["kind"];
    expect(kindMeta(kind)).toEqual({ label: "Loss started", cssVar: "--text-muted" });
    expect(describeChange(change("n", "2026-01-01T00:00:00Z", { kind }))).toEqual({ title: "Loss started", detail: null });
    expect(kindMeta("constructor").label).toBe("Constructor");
    expect(kindMeta("").label).toBe("Other change");
  });
});

describe("stepChange", () => {
  const list = [
    change("c3", "2026-01-01T03:00:00Z"),
    change("c1", "2026-01-01T01:00:00Z"),
    change("c2", "2026-01-01T02:00:00Z"),
  ];
  it("starts at the newest when nothing is selected", () => {
    expect(stepChange(list, null, "prev")?.id).toBe("c3");
  });
  it("moves chronologically and clamps at the ends", () => {
    expect(stepChange(list, "c2", "prev")?.id).toBe("c1");
    expect(stepChange(list, "c2", "next")?.id).toBe("c3");
    expect(stepChange(list, "c1", "prev")?.id).toBe("c1");
    expect(stepChange(list, "c3", "next")?.id).toBe("c3");
  });
  it("returns null for an empty list", () => {
    expect(stepChange([], null, "next")).toBeNull();
  });
});

describe("sortAscending", () => {
  it("orders by time then id without mutating input", () => {
    const input = [change("b", "2026-01-01T00:00:00Z"), change("a", "2026-01-01T00:00:00Z")];
    expect(sortAscending(input).map((c) => c.id)).toEqual(["a", "b"]);
    expect(input[0]?.id).toBe("b");
  });
});

describe("groupChanges", () => {
  it("collapses consecutive flapping path changes per agent/target", () => {
    const input = [
      change("f4", "2026-01-01T10:30:00Z", { flapping: true }),
      change("r1", "2026-01-01T10:20:00Z", { kind: "rtt_degradation" }),
      change("f3", "2026-01-01T10:15:00Z", { flapping: true }),
      change("f2", "2026-01-01T10:10:00Z", { flapping: true }),
      change("f1", "2026-01-01T10:00:00Z", { flapping: true }),
      change("x", "2026-01-01T05:00:00Z", { flapping: true }),
      change("o", "2026-01-01T10:12:00Z", { flapping: true, agent_id: "a2" }),
    ];
    const items = groupChanges(input);
    const flap = items.find((i) => i.type === "flap");
    expect(flap?.type === "flap" && flap.changes.map((c) => c.id)).toEqual(["f1", "f2", "f3", "f4"]);
    // x and o are lone flapping events: plain singles
    expect(items.filter((i) => i.type === "single").map((i) => i.id).sort()).toEqual(["o", "r1", "x"]);
    expect(items.map((i) => i.id)).toEqual(["r1", "o", "flap:f1", "x"]);
  });
  it("starts a new group after a long gap", () => {
    const input = [
      change("b2", "2026-01-01T09:05:00Z", { flapping: true }),
      change("b1", "2026-01-01T09:00:00Z", { flapping: true }),
      change("a2", "2026-01-01T01:05:00Z", { flapping: true }),
      change("a1", "2026-01-01T01:00:00Z", { flapping: true }),
    ];
    expect(groupChanges(input).filter((i) => i.type === "flap")).toHaveLength(2);
  });
});

const PATH_A: PathInfo = {
  path_hash: "aaaa",
  as_path: [7018, 3356, 13335],
  hops: [
    { ttl: 1, addrs: ["10.0.0.1"], asns: [] },
    { ttl: 5, addrs: ["4.69.1.1", "4.69.1.2"], asns: [] },
    { ttl: 6, addrs: [], asns: [] },
  ],
  as_path_hash: "x",
  first_seen_at: "2026-01-01T00:00:00Z",
  last_seen_at: "2026-01-01T01:00:00Z",
  run_count: 10,
};
const PATH_B: PathInfo = {
  ...PATH_A,
  path_hash: "bbbb",
  as_path: [7018, 1299, 13335],
  hops: [
    { ttl: 1, addrs: ["10.0.0.1"], asns: [] },
    { ttl: 5, addrs: ["62.115.0.9"], asns: [] },
    { ttl: 6, addrs: ["62.115.0.10"], asns: [] },
  ],
};

function diffOf(from: number[], to: number[]) {
  const d = describeChange({ kind: "as_path", details: { from_as_path: from, to_as_path: to } }).detail;
  if (d?.kind !== "diff") throw new Error("expected a diff detail");
  return d;
}

describe("describeChange", () => {
  it("marks a replaced transit as removed on one row and added on the other", () => {
    const d = diffOf([7018, 3356, 13335], [7018, 1299, 13335]);
    expect(d.before).toEqual([
      { asn: 7018, state: "same" },
      { asn: 3356, state: "removed" },
      { asn: 13335, state: "same" },
    ]);
    expect(d.after).toEqual([
      { asn: 7018, state: "same" },
      { asn: 1299, state: "added" },
      { asn: 13335, state: "same" },
    ]);
    expect([...d.changed].sort()).toEqual([1299, 3356]);
  });
  it("handles inserted and dropped hops", () => {
    const d = diffOf([1, 2], [1, 9, 2]);
    expect(d.before.map((h) => h.state)).toEqual(["same", "same"]);
    expect(d.after.map((h) => h.state)).toEqual(["same", "added", "same"]);
    expect(diffOf([1, 2, 3], [1, 3]).before.map((h) => h.state)).toEqual(["same", "removed", "same"]);
  });
  it("counts the common prefix and suffix", () => {
    const d = diffOf([1, 2, 3, 4, 5], [1, 2, 9, 4, 5]);
    expect({ prefix: d.prefix, suffix: d.suffix }).toEqual({ prefix: 2, suffix: 2 });
  });
  it("lists changed TTLs with from and to addresses", () => {
    const lookup = pathLookup([PATH_A, PATH_B]);
    const { detail } = describeChange(
      { kind: "ip_path", details: { changed_ttls: [5, 6] }, from_path_hash: "aaaa", to_path_hash: "bbbb" },
      lookup,
    );
    expect(detail).toEqual({
      kind: "ttls",
      fromHash: "aaaa",
      toHash: "bbbb",
      rows: [
        { ttl: 5, from: ["4.69.1.1", "4.69.1.2"], to: ["62.115.0.9"] },
        { ttl: 6, from: [], to: ["62.115.0.10"] },
      ],
    });
  });
  it("falls back to unknown addresses when path details are not available", () => {
    const { detail } = describeChange({ kind: "ip_path", details: { changed_ttls: [5] }, from_path_hash: "aaaa", to_path_hash: "bbbb" });
    expect(detail).toMatchObject({ kind: "ttls", rows: [{ ttl: 5, from: null, to: null }] });
  });
  it("describes RTT changes with a ratio", () => {
    const d = describeChange({ kind: "rtt_degradation", details: { baseline_rtt_ms: 10, current_rtt_ms: 40 } });
    expect(d.detail).toEqual({ kind: "text", text: "10.0 ms baseline → 40.0 ms (×4.0)" });
  });
  it("tolerates missing details", () => {
    expect(describeChange({ kind: "rtt_recovery", details: {} }).detail).toBeNull();
    expect(describeChange({ kind: "as_path", details: {} }).detail).toBeNull();
    expect(describeChange({ kind: "unreachable", details: {} }).title).toBe("Destination unreachable");
  });
  it("explains unreachable changes", () => {
    expect(UNREACHABLE_HINT).toContain("privilege mode");
  });
});

describe("compactHops", () => {
  it("elides the common prefix and suffix but never the diff", () => {
    const d = diffOf([1, 2, 3, 4, 5, 6, 7], [1, 2, 3, 9, 5, 6, 7]);
    const items = compactHops(d.before, d.prefix, d.suffix);
    expect(items).toEqual([
      { type: "gap", count: 2 },
      { type: "hop", hop: { asn: 3, state: "same" } },
      { type: "hop", hop: { asn: 4, state: "removed" } },
      { type: "hop", hop: { asn: 5, state: "same" } },
      { type: "gap", count: 2 },
    ]);
  });
  it("keeps every hop of a long diff", () => {
    const d = diffOf([1, 2, 3, 4, 5, 6, 7, 8], [1, 20, 30, 40, 50, 60, 70, 8]);
    const hops = compactHops(d.before, d.prefix, d.suffix).filter((i) => i.type === "hop");
    expect(hops).toHaveLength(8);
  });
});

describe("flapping summaries", () => {
  it("reports the two alternating paths and the flip count", () => {
    const items = groupChanges([
      change("c1", "2026-01-01T00:00:00Z", { flapping: true, from_path_hash: "aaaa", to_path_hash: "bbbb" }),
      change("c2", "2026-01-01T00:05:00Z", { flapping: true, from_path_hash: "bbbb", to_path_hash: "aaaa" }),
      change("c3", "2026-01-01T00:10:00Z", { flapping: true, from_path_hash: "aaaa", to_path_hash: "bbbb" }),
    ]);
    const group = items[0];
    if (group?.type !== "flap") throw new Error("expected a flap group");
    expect(flapSummary(group)).toEqual({ a: "aaaa", b: "bbbb", flips: 3 });
    const lookup = pathLookup([PATH_A, PATH_B]);
    expect(chainOf(lookup, "aaaa")).toEqual([7018, 3356, 13335]);
    expect(chainOf(lookup, "zzzz")).toBeNull();
    expect(chainLabel([7018, 3356, 13335])).toBe("AS7018→3356→13335");
  });
});

describe("pathLabels", () => {
  it("names paths by AS chain when it is unique", () => {
    const labels = pathLabels([PATH_A, PATH_B]);
    expect(labels.get("aaaa")).toBe("AS7018→3356→13335");
    expect(labels.get("bbbb")).toBe("AS7018→1299→13335");
  });
  it("falls back to Path A / Path B when chains are identical or unknown", () => {
    const labels = pathLabels([PATH_A, { ...PATH_B, as_path: PATH_A.as_path }, { ...PATH_B, path_hash: "cccc", as_path: [] }]);
    expect([...labels.values()]).toEqual(["Path A", "Path B", "Path C"]);
  });
});

describe("kinds", () => {
  it("classifies kinds", () => {
    expect(isPathChange("as_path")).toBe(true);
    expect(isPathChange("reachable")).toBe(false);
    expect(kindsInGroup("rtt")).toEqual(["rtt_degradation", "rtt_recovery"]);
  });
});

describe("changeHref", () => {
  it("links to the path view with the change selected", () => {
    expect(changeHref(change("c 1", "2026-01-01T00:00:00Z"))).toBe("/paths/a1/t1?change=c%201");
  });
});
