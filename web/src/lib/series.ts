/** Transforms from API time series to chart-ready data. Pure functions. */
import type { RouteChange, RunSummary, SeriesPoint } from "../api/types";

export type RangeKey = "1h" | "6h" | "24h" | "7d" | "30d";

export const RANGES: { key: RangeKey; label: string; seconds: number }[] = [
  { key: "1h", label: "1h", seconds: 3600 },
  { key: "6h", label: "6h", seconds: 6 * 3600 },
  { key: "24h", label: "24h", seconds: 24 * 3600 },
  { key: "7d", label: "7d", seconds: 7 * 86400 },
  { key: "30d", label: "30d", seconds: 30 * 86400 },
];

export const DEFAULT_RANGE: RangeKey = "24h";

export function isRangeKey(v: string | null | undefined): v is RangeKey {
  return RANGES.some((r) => r.key === v);
}

export function rangeSeconds(key: RangeKey): number {
  return RANGES.find((r) => r.key === key)?.seconds ?? 86400;
}

/** RFC 3339 `since` for a relative range. */
export function rangeSince(key: RangeKey, now: number = Date.now()): string {
  return new Date(now - rangeSeconds(key) * 1000).toISOString();
}

/** Column-oriented data as consumed by uPlot (x in epoch seconds). */
export type ChartData = {
  x: number[];
  avg: (number | null)[];
  best: (number | null)[];
  worst: (number | null)[];
  loss: number[];
  /** Share of runs that reached the destination (0..1), parallel to `x`. */
  reach: number[];
  /** Runs aggregated into each point (1 for raw points), parallel to `x`. */
  runs: number[];
  /** Path hash per point, parallel to `x`. */
  path: string[];
};

/** Runs behind a point: the bucket's `run_count` when bucketed, else one. */
export function runsOf(p: Pick<SeriesPoint, "run_count">): number {
  return typeof p.run_count === "number" && p.run_count > 0 ? p.run_count : 1;
}

/** Runs of a point that reached the destination. Bucketed points report `reached_count`; raw points are 1 or 0. */
export function reachedOf(p: Pick<SeriesPoint, "run_count" | "reached_count" | "dest_reached">): number {
  if (typeof p.run_count === "number" && p.run_count > 0 && typeof p.reached_count === "number") {
    return Math.min(Math.max(p.reached_count, 0), p.run_count);
  }
  return p.dest_reached ? 1 : 0;
}

/** `reached / total` for one point, 0..1. */
export function reachability(p: Pick<SeriesPoint, "run_count" | "reached_count" | "dest_reached">): number {
  return reachedOf(p) / runsOf(p);
}

/** True for a bucket in which some, but not all, runs reached the destination. */
export function isPartiallyReached(p: Pick<SeriesPoint, "run_count" | "reached_count" | "dest_reached">): boolean {
  const r = reachedOf(p);
  return r > 0 && r < runsOf(p);
}

/**
 * Loss to plot and average. A point where nothing reached the destination is
 * 100 % loss regardless of the `loss_pct` it carries: older servers reported 0
 * for such runs, which would draw a dead route as healthy.
 */
export function effectiveLoss(p: SeriesPoint): number {
  return reachedOf(p) === 0 ? 100 : p.loss_pct;
}

/** "3/4 runs reached" for bucketed points, null when the point is a single run. */
export function reachLabel(p: Pick<SeriesPoint, "run_count" | "reached_count" | "dest_reached">): string | null {
  if (typeof p.run_count !== "number" || p.run_count <= 0) return null;
  return `${reachedOf(p)}/${p.run_count} runs reached`;
}

/** Sorts ascending by time and drops duplicate timestamps (last one wins). */
export function normalizePoints(points: readonly SeriesPoint[]): SeriesPoint[] {
  const byTime = new Map<number, SeriesPoint>();
  for (const p of points) {
    const t = Date.parse(p.t);
    if (!Number.isNaN(t)) byTime.set(t, p);
  }
  return [...byTime.entries()].sort((a, b) => a[0] - b[0]).map((e) => e[1]);
}

export function toChartData(points: readonly SeriesPoint[]): ChartData {
  const sorted = normalizePoints(points);
  const out: ChartData = { x: [], avg: [], best: [], worst: [], loss: [], reach: [], runs: [], path: [] };
  for (const p of sorted) {
    out.x.push(Date.parse(p.t) / 1000);
    // Nothing reached the destination: there is no meaningful RTT, leave a gap in the line.
    const rtt = reachedOf(p) > 0;
    out.avg.push(rtt ? p.rtt_avg_ms : null);
    out.best.push(rtt ? p.rtt_best_ms : null);
    out.worst.push(rtt ? p.rtt_worst_ms : null);
    out.loss.push(effectiveLoss(p));
    out.reach.push(reachability(p));
    out.runs.push(runsOf(p));
    out.path.push(p.path_hash);
  }
  return out;
}

export type ChangeMarker = {
  id: string;
  /** Epoch seconds. */
  x: number;
  kind: RouteChange["kind"];
  flapping: boolean;
};

/** Markers for changes inside [minX, maxX] (epoch seconds), oldest first. */
export function toMarkers(changes: readonly RouteChange[], minX: number, maxX: number): ChangeMarker[] {
  return changes
    .map((c) => ({ id: c.id, x: Date.parse(c.at) / 1000, kind: c.kind, flapping: c.flapping }))
    .filter((m) => Number.isFinite(m.x) && m.x >= minX && m.x <= maxX)
    .sort((a, b) => a.x - b.x);
}

export type PathSegment = { pathHash: string; start: number; end: number };

/** Tooltip text for chart index `idx`: "3/4 runs reached" for aggregated points, null for a single run. */
export function reachLabelAt(data: Pick<ChartData, "reach" | "runs">, idx: number): string | null {
  const runs = data.runs[idx];
  const reach = data.reach[idx];
  if (runs === undefined || reach === undefined || runs <= 1) return null;
  return `${Math.round(reach * runs)}/${runs} runs reached`;
}

/** Chart positions of aggregated points where only some runs reached the destination (and an RTT exists). */
export function partialMarks(data: Pick<ChartData, "x" | "avg" | "reach">): { x: number; y: number }[] {
  const out: { x: number; y: number }[] = [];
  data.x.forEach((x, i) => {
    const reach = data.reach[i];
    const y = data.avg[i];
    if (reach !== undefined && reach > 0 && reach < 1 && y != null) out.push({ x, y });
  });
  return out;
}

/** Contiguous stretches of the same path hash (epoch seconds). Empty hashes are skipped. */
export function pathSegments(data: Pick<ChartData, "x" | "path">): PathSegment[] {
  const segs: PathSegment[] = [];
  for (let i = 0; i < data.x.length; i++) {
    const hash = data.path[i] ?? "";
    const x = data.x[i] ?? 0;
    const last = segs[segs.length - 1];
    if (hash === "") continue;
    if (last && last.pathHash === hash) {
      last.end = x;
    } else {
      // Extend the previous segment up to this point so the strip has no holes.
      if (last) last.end = x;
      segs.push({ pathHash: hash, start: x, end: x });
    }
  }
  return segs;
}

export type SeriesSummary = {
  count: number;
  latest: SeriesPoint | null;
  avgRtt: number | null;
  p95Rtt: number | null;
  minRtt: number | null;
  maxRtt: number | null;
  avgLoss: number | null;
  /** Percentage (0..100) of runs that reached the destination, counting every run in a bucket. */
  reachability: number | null;
};

export function summarize(points: readonly SeriesPoint[]): SeriesSummary {
  const sorted = normalizePoints(points);
  // RTT statistics describe runs that got an answer; unreached points have none.
  const answered = sorted.filter((p) => reachedOf(p) > 0);
  const rtts = answered
    .map((p) => p.rtt_avg_ms)
    .filter((v): v is number => v !== null)
    .sort((a, b) => a - b);
  const mean = (xs: number[]): number | null => (xs.length ? xs.reduce((s, v) => s + v, 0) / xs.length : null);
  const bests = answered.map((p) => p.rtt_best_ms).filter((v): v is number => v !== null);
  const worsts = answered.map((p) => p.rtt_worst_ms).filter((v): v is number => v !== null);
  const p95Index = rtts.length ? Math.min(rtts.length - 1, Math.ceil(rtts.length * 0.95) - 1) : -1;
  const totalRuns = sorted.reduce((n, p) => n + runsOf(p), 0);
  const reachedRuns = sorted.reduce((n, p) => n + reachedOf(p), 0);
  return {
    count: sorted.length,
    latest: sorted[sorted.length - 1] ?? null,
    avgRtt: mean(rtts),
    p95Rtt: p95Index >= 0 ? (rtts[p95Index] ?? null) : null,
    minRtt: bests.length ? Math.min(...bests) : null,
    maxRtt: worsts.length ? Math.max(...worsts) : null,
    avgLoss: mean(sorted.map(effectiveLoss)),
    reachability: totalRuns > 0 ? (reachedRuns / totalRuns) * 100 : null,
  };
}

export function runToPoint(r: RunSummary): SeriesPoint {
  return {
    t: r.started_at,
    rtt_avg_ms: r.rtt_avg_ms,
    rtt_best_ms: r.rtt_best_ms,
    rtt_worst_ms: r.rtt_worst_ms,
    loss_pct: r.loss_pct,
    dest_reached: r.dest_reached,
    path_hash: r.path_hash,
  };
}

/** Upper bound on points kept in a raw (un-bucketed) cached series. */
export const MAX_SERIES_POINTS = 5000;

/**
 * Appends a live run summary, keeping order, uniqueness and a size cap.
 * Points older than `sinceMs` (epoch ms) are dropped so a relative window
 * (1 h, 6 h, ...) keeps sliding instead of growing without bound.
 */
export function appendRun(points: readonly SeriesPoint[], run: RunSummary, cap = MAX_SERIES_POINTS, sinceMs?: number): SeriesPoint[] {
  let merged = normalizePoints([...points, runToPoint(run)]);
  if (sinceMs !== undefined) merged = merged.filter((p) => Date.parse(p.t) >= sinceMs);
  return merged.length > cap ? merged.slice(merged.length - cap) : merged;
}

/**
 * Is a chart scale `[min, max]` (epoch seconds) a zoomed-in sub-range of the
 * data in `xs` (ascending)? A tolerance absorbs the float noise of auto ranging.
 */
export function isZoomed(min: number | null | undefined, max: number | null | undefined, xs: ArrayLike<number>): boolean {
  const first = xs[0];
  const last = xs[xs.length - 1];
  if (min == null || max == null || first === undefined || last === undefined) return false;
  const tolerance = Math.max(1, (last - first) * 0.002);
  return min > first + tolerance || max < last - tolerance;
}

/** The newest point at or before `t` (epoch ms), for chart-hover/selected-change lookups. */
export function pointAt(points: readonly SeriesPoint[], t: number): SeriesPoint | null {
  let best: SeriesPoint | null = null;
  let bestT = -Infinity;
  for (const p of points) {
    const pt = Date.parse(p.t);
    if (pt <= t && pt > bestT) {
      best = p;
      bestT = pt;
    }
  }
  return best;
}
