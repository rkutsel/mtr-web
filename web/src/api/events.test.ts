import { QueryClient } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyFleetEvent, cancelScheduledRefetches, flushScheduledRefetches, INVALIDATE_THROTTLE_MS } from "./events";
import { keys } from "./hooks";
import type { Agent, Overview, RouteChange, RunSummary, SeriesPoint, SeriesResponse } from "./types";

const run: RunSummary = {
  agent_id: "a1",
  target_id: "t1",
  started_at: "2026-12-15T10:00:00Z",
  duration_ms: 900,
  resolved_ip: "1.1.1.1",
  path_hash: "p1",
  as_path_hash: "q1",
  dest_reached: true,
  hop_count: 8,
  loss_pct: 0,
  rtt_avg_ms: 12,
  rtt_best_ms: 10,
  rtt_worst_ms: 20,
  rtt_stdev_ms: 2,
};

const change: RouteChange = {
  id: "c1",
  agent_id: "a1",
  agent_name: "fra",
  target_id: "t1",
  target_name: "cf",
  at: "2026-12-15T10:00:00Z",
  kind: "as_path",
  from_path_hash: "p0",
  to_path_hash: "p1",
  flapping: false,
  details: {},
};

describe("applyFleetEvent", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-15T10:05:00Z"));
  });
  afterEach(() => {
    cancelScheduledRefetches();
    vi.useRealTimers();
  });

  it("appends run summaries to every cached series of the pair and sets latest", () => {
    const qc = new QueryClient();
    const empty: SeriesResponse = { points: [], bucket_s: null };
    qc.setQueryData(keys.series("a1", "t1", "24h"), empty);
    qc.setQueryData(keys.series("a1", "t1", "1h"), empty);
    qc.setQueryData(keys.series("a2", "t1", "1h"), empty);
    applyFleetEvent(qc, "run_summary", run);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "24h"))?.points).toHaveLength(1);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "1h"))?.points).toHaveLength(1);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a2", "t1", "1h"))?.points).toHaveLength(0);
    expect(qc.getQueryData<{ rtt_avg_ms: number }>(keys.latest("a1", "t1"))?.rtt_avg_ms).toBe(12);
  });

  it("adds route changes to the overview and matching change lists only", () => {
    const qc = new QueryClient();
    const overview: Overview = {
      agents_total: 1,
      agents_online: 1,
      agents_disabled: 0,
      targets_total: 1,
      targets_enabled: 1,
      route_changes_24h: 0,
      flapping_24h: 0,
      recent_changes: [],
    };
    qc.setQueryData(keys.overview, overview);
    qc.setQueryData(keys.changes({ agent_id: "a1" }), []);
    qc.setQueryData(keys.changes({ agent_id: "a2" }), []);
    applyFleetEvent(qc, "route_change", change);
    expect(qc.getQueryData<Overview>(keys.overview)?.route_changes_24h).toBe(1);
    expect(qc.getQueryData<RouteChange[]>(keys.changes({ agent_id: "a1" }))).toHaveLength(1);
    expect(qc.getQueryData<RouteChange[]>(keys.changes({ agent_id: "a2" }))).toHaveLength(0);
  });

  it("ignores events for data that is not cached", () => {
    const qc = new QueryClient();
    applyFleetEvent(qc, "agent_status", { agent_id: "x", online: true, last_seen_at: null, version: "1", outbox_backlog: 0 });
    expect(qc.getQueryData(keys.agents)).toBeUndefined();
  });

  it("drops points that fell out of the relative window when appending", () => {
    const qc = new QueryClient();
    const old: SeriesPoint = { t: "2026-12-15T08:00:00Z", rtt_avg_ms: 5, rtt_best_ms: 5, rtt_worst_ms: 5, loss_pct: 0, path_hash: "p1", dest_reached: true };
    qc.setQueryData<SeriesResponse>(keys.series("a1", "t1", "1h"), { points: [old], bucket_s: null });
    qc.setQueryData<SeriesResponse>(keys.series("a1", "t1", "24h"), { points: [old], bucket_s: null });
    applyFleetEvent(qc, "run_summary", run);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "1h"))?.points.map((p) => p.t)).toEqual(["2026-12-15T10:00:00Z"]);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "24h"))?.points).toHaveLength(2);
  });

  it("does not append raw runs to server-bucketed series and refetches them throttled", () => {
    const qc = new QueryClient();
    const bucketed: SeriesResponse = { points: [], bucket_s: 300 };
    qc.setQueryData(keys.series("a1", "t1", "7d"), bucketed);
    qc.setQueryData(keys.series("a1", "t1", "1h"), { points: [], bucket_s: null } satisfies SeriesResponse);
    const invalidate = vi.spyOn(qc, "invalidateQueries");
    applyFleetEvent(qc, "run_summary", run);
    applyFleetEvent(qc, "run_summary", { ...run, started_at: "2026-12-15T10:01:00Z" });
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "7d"))?.points).toHaveLength(0);
    expect(qc.getQueryData<SeriesResponse>(keys.series("a1", "t1", "1h"))?.points).toHaveLength(2);
    expect(invalidate).not.toHaveBeenCalled();
    vi.advanceTimersByTime(15_000);
    expect(invalidate).toHaveBeenCalledTimes(1);
  });
  it("refetches everything once after a burst of resyncs, but not after other config changes", () => {
    const qc = new QueryClient();
    const all = [keys.changes({ agent_id: "a1" }), keys.series("a1", "t1", "24h"), ["paths", "a1", "t1"], keys.agents];
    const stale = () => all.map((k) => qc.getQueryState(k)?.isInvalidated);
    for (const k of all) qc.setQueryData(k, []);
    applyFleetEvent(qc, "config_changed", { reason: "target_updated" });
    vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
    expect(stale()).toEqual([false, false, false, true]);

    const invalidate = vi.spyOn(qc, "invalidateQueries");
    applyFleetEvent(qc, "config_changed", { reason: "resync" });
    applyFleetEvent(qc, "config_changed", { reason: "resync" });
    vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
    expect(stale()).toEqual([true, true, true, true]);
    expect(invalidate).toHaveBeenCalledTimes(1);
  });

  describe("throttled invalidation", () => {
    const agent = (online: boolean): Agent =>
      ({ id: "a1", name: "fra", online, last_seen_at: "2026-12-15T10:00:00Z", version: "1", outbox_backlog: 0, connected_since: null }) as Agent;
    const heartbeat = (online: boolean) => ({ agent_id: "a1", online, last_seen_at: "2026-12-15T10:05:00Z", version: "1", outbox_backlog: 0 });

    it("coalesces a burst of route changes into one overview and one paths invalidation", () => {
      const qc = new QueryClient();
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      for (let i = 0; i < 20; i++) {
        applyFleetEvent(qc, "route_change", { ...change, id: `c${i}` });
        vi.advanceTimersByTime(100);
      }
      expect(invalidate).not.toHaveBeenCalled();
      vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
      const keysInvalidated = invalidate.mock.calls.map((c) => JSON.stringify(c[0]?.queryKey));
      expect(keysInvalidated.filter((k) => k === JSON.stringify(keys.overview))).toHaveLength(1);
      expect(keysInvalidated.filter((k) => k === JSON.stringify(["paths", "a1", "t1"]))).toHaveLength(1);
      // Nothing further is pending.
      vi.advanceTimersByTime(60_000);
      expect(invalidate).toHaveBeenCalledTimes(2);
    });

    it("keeps one timer per pair so other pairs are not delayed or merged", () => {
      const qc = new QueryClient();
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      applyFleetEvent(qc, "route_change", change);
      applyFleetEvent(qc, "route_change", { ...change, id: "c2", agent_id: "a2" });
      vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
      const paths = invalidate.mock.calls.map((c) => c[0]?.queryKey).filter((k) => k?.[0] === "paths");
      expect(paths).toEqual([["paths", "a1", "t1"], ["paths", "a2", "t1"]]);
    });

    it("allows a new invalidation once the previous one has fired", () => {
      const qc = new QueryClient();
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      applyFleetEvent(qc, "route_change", change);
      vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
      applyFleetEvent(qc, "route_change", { ...change, id: "c2" });
      vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
      expect(invalidate.mock.calls.filter((c) => c[0]?.queryKey === keys.overview)).toHaveLength(2);
    });

    it("does not invalidate the overview for heartbeats with an unchanged online state", () => {
      const qc = new QueryClient();
      qc.setQueryData(keys.agents, [agent(true)]);
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      for (let i = 0; i < 10; i++) applyFleetEvent(qc, "agent_status", heartbeat(true));
      vi.advanceTimersByTime(60_000);
      expect(invalidate).not.toHaveBeenCalled();
      // The cached list is still patched in place.
      expect(qc.getQueryData<Agent[]>(keys.agents)?.[0]?.last_seen_at).toBe("2026-12-15T10:05:00Z");
    });

    it("invalidates the overview once when the online state flips", () => {
      const qc = new QueryClient();
      qc.setQueryData(keys.agents, [agent(true)]);
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      applyFleetEvent(qc, "agent_status", heartbeat(false));
      applyFleetEvent(qc, "agent_status", heartbeat(false));
      vi.advanceTimersByTime(INVALIDATE_THROTTLE_MS);
      expect(invalidate).toHaveBeenCalledTimes(1);
      expect(invalidate).toHaveBeenCalledWith({ queryKey: keys.overview });
      expect(qc.getQueryData<Agent[]>(keys.agents)?.[0]?.online).toBe(false);
    });

    it("flushes pending invalidations when the stream stops", () => {
      const qc = new QueryClient();
      const invalidate = vi.spyOn(qc, "invalidateQueries");
      applyFleetEvent(qc, "route_change", change);
      flushScheduledRefetches();
      expect(invalidate).toHaveBeenCalledTimes(2);
      vi.advanceTimersByTime(60_000);
      expect(invalidate).toHaveBeenCalledTimes(2);
    });
  });
});
