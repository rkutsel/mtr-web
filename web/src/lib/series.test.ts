import { describe, expect, it } from "vitest";
import type { RouteChange, RunSummary, SeriesPoint } from "../api/types";
import {
  appendRun,
  isPartiallyReached,
  isZoomed,
  isRangeKey,
  reachability,
  partialMarks,
  reachLabel,
  reachLabelAt,
  pathSegments,
  pointAt,
  rangeSince,
  summarize,
  toChartData,
  toMarkers,
} from "./series";

function pt(t: string, avg: number | null, over: Partial<SeriesPoint> = {}): SeriesPoint {
  return {
    t,
    rtt_avg_ms: avg,
    rtt_best_ms: avg === null ? null : avg - 1,
    rtt_worst_ms: avg === null ? null : avg + 5,
    loss_pct: 0,
    dest_reached: avg !== null,
    path_hash: "aaaa",
    ...over,
  };
}

describe("toChartData", () => {
  it("sorts, dedupes and converts to epoch seconds", () => {
    const d = toChartData([
      pt("2026-01-01T00:02:00Z", 12),
      pt("2026-01-01T00:00:00Z", 10),
      pt("2026-01-01T00:00:00Z", 11),
    ]);
    expect(d.x).toEqual([Date.parse("2026-01-01T00:00:00Z") / 1000, Date.parse("2026-01-01T00:02:00Z") / 1000]);
    expect(d.avg).toEqual([11, 12]);
  });
  it("leaves gaps for unreachable runs", () => {
    const d = toChartData([pt("2026-01-01T00:00:00Z", 10), pt("2026-01-01T00:01:00Z", null, { loss_pct: 100 })]);
    expect(d.avg).toEqual([10, null]);
    expect(d.loss).toEqual([0, 100]);
  });
});

describe("reachability", () => {
  const legacyUnreached = (t: string) => pt(t, null, { loss_pct: 0, dest_reached: false });
  const mixed = [
    pt("2026-01-01T00:00:00Z", 10),
    pt("2026-01-01T00:01:00Z", 20),
    legacyUnreached("2026-01-01T00:02:00Z"),
    legacyUnreached("2026-01-01T00:03:00Z"),
  ];

  it("plots unreached points as 100% loss even when the server sent loss_pct 0", () => {
    const d = toChartData(mixed);
    expect(d.loss).toEqual([0, 0, 100, 100]);
    expect(d.avg).toEqual([10, 20, null, null]);
    expect(d.reach).toEqual([1, 1, 0, 0]);
  });

  it("counts unreached points in avgLoss and reachability but not in RTT statistics", () => {
    const s = summarize(mixed);
    expect(s.avgLoss).toBe(50);
    expect(s.reachability).toBe(50);
    expect(s.avgRtt).toBe(15);
    expect(s.minRtt).toBe(9);
    expect(s.maxRtt).toBe(25);
  });

  it("does not let an unreached point carrying stale RTT values leak into the statistics", () => {
    const s = summarize([pt("2026-01-01T00:00:00Z", 10), pt("2026-01-01T00:01:00Z", 500, { dest_reached: false, loss_pct: 0 })]);
    expect(s.maxRtt).toBe(15);
    expect(s.avgRtt).toBe(10);
  });

  it("derives bucketed reachability from run_count and reached_count", () => {
    const bucket = pt("2026-01-01T00:00:00Z", 12, { run_count: 4, reached_count: 3, dest_reached: true });
    expect(reachability(bucket)).toBe(0.75);
    expect(isPartiallyReached(bucket)).toBe(true);
    expect(reachLabel(bucket)).toBe("3/4 runs reached");
    expect(toChartData([bucket]).reach).toEqual([0.75]);
  });

  it("does not treat a bucket as reached just because dest_reached is true", () => {
    const dead = pt("2026-01-01T00:00:00Z", null, { run_count: 5, reached_count: 0, dest_reached: true, loss_pct: 0 });
    const d = toChartData([dead]);
    expect(d.avg).toEqual([null]);
    expect(d.loss).toEqual([100]);
    expect(isPartiallyReached(dead)).toBe(false);
    expect(reachLabel(dead)).toBe("0/5 runs reached");
  });

  it("weights reachability by runs across buckets and raw points", () => {
    const s = summarize([
      pt("2026-01-01T00:00:00Z", 10, { run_count: 4, reached_count: 3 }),
      pt("2026-01-01T00:01:00Z", 10, { run_count: 4, reached_count: 4 }),
    ]);
    expect(s.reachability).toBeCloseTo(87.5);
  });

  it("exposes tooltip text and partial markers for chart data", () => {
    const d = toChartData([
      pt("2026-01-01T00:00:00Z", 12, { run_count: 4, reached_count: 3 }),
      pt("2026-01-01T00:01:00Z", 12, { run_count: 4, reached_count: 4 }),
      pt("2026-01-01T00:02:00Z", 12),
    ]);
    expect(reachLabelAt(d, 0)).toBe("3/4 runs reached");
    expect(reachLabelAt(d, 2)).toBeNull();
    expect(partialMarks(d)).toEqual([{ x: d.x[0], y: 12 }]);
  });

  it("has no label or partial marker for raw points", () => {
    const raw = pt("2026-01-01T00:00:00Z", 10);
    expect(reachLabel(raw)).toBeNull();
    expect(isPartiallyReached(raw)).toBe(false);
  });
});

describe("toMarkers", () => {
  const change = (id: string, at: string): RouteChange => ({
    id,
    agent_id: "a",
    agent_name: "a",
    target_id: "t",
    target_name: "t",
    at,
    kind: "ip_path",
    from_path_hash: null,
    to_path_hash: null,
    flapping: false,
    details: {},
  });
  it("keeps only markers inside the window, oldest first", () => {
    const lo = Date.parse("2026-01-01T00:00:00Z") / 1000;
    const hi = Date.parse("2026-01-01T01:00:00Z") / 1000;
    const m = toMarkers(
      [change("late", "2026-01-01T00:50:00Z"), change("out", "2026-01-02T00:00:00Z"), change("early", "2026-01-01T00:10:00Z")],
      lo,
      hi,
    );
    expect(m.map((x) => x.id)).toEqual(["early", "late"]);
  });
});

describe("pathSegments", () => {
  it("splits on path hash changes without holes", () => {
    const segs = pathSegments({ x: [1, 2, 3, 4, 5], path: ["a", "a", "b", "b", "a"] });
    expect(segs).toEqual([
      { pathHash: "a", start: 1, end: 3 },
      { pathHash: "b", start: 3, end: 5 },
      { pathHash: "a", start: 5, end: 5 },
    ]);
  });
  it("skips empty hashes", () => {
    expect(pathSegments({ x: [1, 2], path: ["", ""] })).toEqual([]);
  });
});

describe("summarize", () => {
  it("computes aggregate stats", () => {
    const s = summarize([
      pt("2026-01-01T00:00:00Z", 10),
      pt("2026-01-01T00:01:00Z", 20),
      pt("2026-01-01T00:02:00Z", null, { loss_pct: 100 }),
      pt("2026-01-01T00:03:00Z", 30, { loss_pct: 20 }),
    ]);
    expect(s.count).toBe(4);
    expect(s.avgRtt).toBe(20);
    expect(s.p95Rtt).toBe(30);
    expect(s.minRtt).toBe(9);
    expect(s.maxRtt).toBe(35);
    expect(s.avgLoss).toBe(30);
    expect(s.reachability).toBe(75);
    expect(s.latest?.t).toBe("2026-01-01T00:03:00Z");
  });
  it("is empty-safe", () => {
    expect(summarize([])).toMatchObject({ count: 0, latest: null, avgRtt: null, reachability: null });
  });
});

describe("appendRun / pointAt / ranges", () => {
  const run: RunSummary = {
    agent_id: "a",
    target_id: "t",
    started_at: "2026-01-01T00:05:00Z",
    duration_ms: 1,
    resolved_ip: "1.1.1.1",
    path_hash: "bbbb",
    as_path_hash: "x",
    dest_reached: true,
    hop_count: 5,
    loss_pct: 0,
    rtt_avg_ms: 9,
    rtt_best_ms: 8,
    rtt_worst_ms: 12,
    rtt_stdev_ms: 1,
  };
  it("appends in order and caps the length", () => {
    const base = [pt("2026-01-01T00:00:00Z", 10), pt("2026-01-01T00:10:00Z", 11)];
    expect(appendRun(base, run).map((p) => p.t)).toEqual([
      "2026-01-01T00:00:00Z",
      "2026-01-01T00:05:00Z",
      "2026-01-01T00:10:00Z",
    ]);
    expect(appendRun(base, run, 2)).toHaveLength(2);
  });
  it("drops points older than the window start", () => {
    const base = [pt("2026-01-01T00:00:00Z", 10), pt("2026-01-01T00:10:00Z", 11)];
    const out = appendRun(base, run, 5000, Date.parse("2026-01-01T00:03:00Z"));
    expect(out.map((p) => p.t)).toEqual(["2026-01-01T00:05:00Z", "2026-01-01T00:10:00Z"]);
  });
  it("detects a zoomed scale", () => {
    const xs = [1000, 2000, 3000];
    expect(isZoomed(1000, 3000, xs)).toBe(false);
    expect(isZoomed(1000.4, 2999.7, xs)).toBe(false);
    expect(isZoomed(1500, 3000, xs)).toBe(true);
    expect(isZoomed(1000, 2500, xs)).toBe(true);
    expect(isZoomed(null, null, xs)).toBe(false);
    expect(isZoomed(1, 2, [])).toBe(false);
  });
  it("finds the newest point at or before a time", () => {
    const pts = [pt("2026-01-01T00:00:00Z", 1), pt("2026-01-01T00:10:00Z", 2)];
    expect(pointAt(pts, Date.parse("2026-01-01T00:05:00Z"))?.rtt_avg_ms).toBe(1);
    expect(pointAt(pts, Date.parse("2025-01-01T00:00:00Z"))).toBeNull();
  });
  it("computes range windows", () => {
    expect(rangeSince("1h", Date.parse("2026-01-01T01:00:00Z"))).toBe("2026-01-01T00:00:00.000Z");
    expect(isRangeKey("7d")).toBe(true);
    expect(isRangeKey("2d")).toBe(false);
  });
});
