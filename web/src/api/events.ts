/**
 * One shared `EventSource('/api/v1/events')` for the whole app.
 *
 * Events update or invalidate react-query caches (see `lib/liveCache.ts`).
 * The connection reconnects with exponential backoff; after an outage every
 * cache is invalidated because events may have been missed. `EventSource`
 * cannot expose HTTP status, so on error the session is probed with
 * `/auth/me`, which routes a 401 to the login page via the client.
 */
import type { QueryClient } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";
import { api, API_BASE } from "./client";
import { keys } from "./hooks";
import type {
  Agent,
  FleetEventMap,
  FleetEventName,
  Me,
  Overview,
  RouteChange,
  RouteChangesQuery,
  SeriesPoint,
  SeriesResponse,
} from "./types";
import {
  applyAgentStatus,
  applyChangeToOverview,
  matchesChangeQuery,
  patchAgent,
  prependChange,
} from "../lib/liveCache";
import { appendRun, isRangeKey, rangeSeconds, runToPoint } from "../lib/series";

export type LiveStatus = "connecting" | "live" | "reconnecting" | "offline";

const EVENT_NAMES: FleetEventName[] = ["agent_status", "route_change", "run_summary", "config_changed"];
const MIN_BACKOFF_MS = 1_000;
const MAX_BACKOFF_MS = 30_000;

type EventSourceFactory = (url: string) => EventSource;

/** Bucketed series cannot be extended by one raw run; refetch them, at most once per pair per interval. */
const BUCKETED_REFETCH_MS = 15_000;
/**
 * Overview and path lists are server aggregates that live events only approximate. A burst of
 * events (a flapping route, a heartbeat storm) invalidates them once, this long after the first.
 */
export const INVALIDATE_THROTTLE_MS = 8_000;

type Pending = { timer: ReturnType<typeof setTimeout>; run: () => void };
const scheduledRefetches = new Map<string, Pending>();

/**
 * Trailing throttle: the first call for `id` arms one timer; calls until it fires coalesce into it.
 * Exactly one timer exists per id, so a burst costs one invalidation.
 */
function throttled(id: string, delayMs: number, run: () => void): void {
  if (scheduledRefetches.has(id)) return;
  const timer = setTimeout(() => {
    scheduledRefetches.delete(id);
    run();
  }, delayMs);
  scheduledRefetches.set(id, { timer, run });
}

function scheduleSeriesRefetch(qc: QueryClient, agentId: string, targetId: string): void {
  throttled(`series/${agentId}/${targetId}`, BUCKETED_REFETCH_MS, () => {
    void qc.invalidateQueries({
      queryKey: keys.seriesPair(agentId, targetId),
      predicate: (q) => (q.state.data as SeriesResponse | undefined)?.bucket_s != null,
    });
  });
}

function scheduleOverviewInvalidation(qc: QueryClient): void {
  throttled("overview", INVALIDATE_THROTTLE_MS, () => void qc.invalidateQueries({ queryKey: keys.overview }));
}

function schedulePathsInvalidation(qc: QueryClient, agentId: string, targetId: string): void {
  throttled(`paths/${agentId}/${targetId}`, INVALIDATE_THROTTLE_MS, () => {
    void qc.invalidateQueries({ queryKey: ["paths", agentId, targetId] });
  });
}

/** Cancels pending throttled invalidations without running them (between tests). */
export function cancelScheduledRefetches(): void {
  for (const p of scheduledRefetches.values()) clearTimeout(p.timer);
  scheduledRefetches.clear();
}

/** Runs every pending throttled invalidation now (on stream stop), so no staleness is lost. */
export function flushScheduledRefetches(): void {
  const pending = [...scheduledRefetches.values()];
  scheduledRefetches.clear();
  for (const p of pending) {
    clearTimeout(p.timer);
    p.run();
  }
}

/** Applies one decoded fleet event to the query cache. Exported for tests. */
export function applyFleetEvent<K extends FleetEventName>(qc: QueryClient, name: K, data: FleetEventMap[K]): void {
  switch (name) {
    case "agent_status": {
      const ev = data as FleetEventMap["agent_status"];
      // Heartbeats only refresh last-seen and backlog; the overview counts change when the online state does.
      const before = qc.getQueryData<Agent[]>(keys.agents)?.find((a) => a.id === ev.agent_id) ?? qc.getQueryData<Agent>(keys.agent(ev.agent_id));
      qc.setQueryData<Agent[]>(keys.agents, (list) => (list ? applyAgentStatus(list, ev) : list));
      qc.setQueryData<Agent>(keys.agent(ev.agent_id), (a) => (a ? patchAgent(a, ev) : a));
      if (!before || before.online !== ev.online) scheduleOverviewInvalidation(qc);
      break;
    }
    case "route_change": {
      const change = data as RouteChange;
      qc.setQueryData<Overview>(keys.overview, (o) => (o ? applyChangeToOverview(o, change) : o));
      for (const [key, list] of qc.getQueriesData<RouteChange[]>({ queryKey: keys.changesAll })) {
        const query = key[1] as RouteChangesQuery | undefined;
        if (!list || !query || !matchesChangeQuery(change, query)) continue;
        qc.setQueryData<RouteChange[]>(key, prependChange(list, change, query.limit));
      }
      // The patches above are approximations (flapping counts distinct pairs); reconcile once the burst settles.
      scheduleOverviewInvalidation(qc);
      schedulePathsInvalidation(qc, change.agent_id, change.target_id);
      break;
    }
    case "run_summary": {
      const run = data as FleetEventMap["run_summary"];
      qc.setQueryData<SeriesPoint | null>(keys.latest(run.agent_id, run.target_id), runToPoint(run));
      for (const [key, res] of qc.getQueriesData<SeriesResponse>({ queryKey: keys.seriesPair(run.agent_id, run.target_id) })) {
        if (!res) continue;
        // Server-bucketed points are aggregates: appending a raw run would mix scales and
        // never fall out of the window. Refetch instead (throttled).
        if (res.bucket_s != null) {
          scheduleSeriesRefetch(qc, run.agent_id, run.target_id);
          continue;
        }
        const range = key[3];
        const sinceMs = typeof range === "string" && isRangeKey(range) ? Date.now() - rangeSeconds(range) * 1000 : undefined;
        qc.setQueryData<SeriesResponse>(key, { ...res, points: appendRun(res.points, run, undefined, sinceMs) });
      }
      break;
    }
    case "config_changed": {
      // The server dropped events for this stream, of any kind. Throttled so that a browser
      // that keeps falling behind does not restart every query over and over.
      if ((data as FleetEventMap["config_changed"]).reason === "resync") {
        throttled("resync", INVALIDATE_THROTTLE_MS, () => void qc.invalidateQueries());
        break;
      }
      void qc.invalidateQueries({ queryKey: keys.agents });
      void qc.invalidateQueries({ queryKey: keys.targets });
      scheduleOverviewInvalidation(qc);
      break;
    }
  }
}

// Status lives at module level so components can subscribe before the stream exists.
let liveStatus: LiveStatus = "connecting";
const statusListeners = new Set<() => void>();

// When the data on screen was last known to be current: the moment the stream was live, or
// the moment it stopped being live. Falls back to page load before the first connection.
let lastLiveAt = Date.now();

/** Exported for tests and the stream owner; components read it through {@link useLiveStatus}. */
export function setLiveStatus(s: LiveStatus): void {
  if (liveStatus === s) return;
  if (liveStatus === "live" || s === "live") lastLiveAt = Date.now();
  liveStatus = s;
  for (const l of statusListeners) l();
}

function subscribeStatus(l: () => void): () => void {
  statusListeners.add(l);
  return () => statusListeners.delete(l);
}

/** Owns the connection lifecycle. One instance per app; see {@link startFleetEvents}. */
export class FleetEvents {
  private es: EventSource | null = null;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private backoff = MIN_BACKOFF_MS;
  private failures = 0;
  private stopped = true;
  private hadOutage = false;

  constructor(
    private readonly qc: QueryClient,
    private readonly create: EventSourceFactory = (url) => new EventSource(url, { withCredentials: true }),
    private readonly onStatus: (s: LiveStatus) => void = setLiveStatus,
  ) {}

  start(): void {
    if (!this.stopped) return;
    this.stopped = false;
    this.connect();
  }

  stop(): void {
    this.stopped = true;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.es?.close();
    this.es = null;
    flushScheduledRefetches();
  }

  private connect(): void {
    this.onStatus(this.hadOutage ? "reconnecting" : "connecting");
    let es: EventSource;
    try {
      es = this.create(`${API_BASE}/events`);
    } catch {
      this.scheduleRetry();
      return;
    }
    this.es = es;
    es.onopen = () => {
      this.backoff = MIN_BACKOFF_MS;
      this.failures = 0;
      this.onStatus("live");
      if (this.hadOutage) {
        this.hadOutage = false;
        // Events may have been missed while disconnected.
        void this.qc.invalidateQueries();
      }
    };
    es.onerror = () => {
      es.close();
      if (this.es === es) this.es = null;
      this.hadOutage = true;
      // Distinguish "session expired" (client redirects to /login) from "server unreachable".
      void api.get<Me>("/auth/me").catch(() => undefined);
      this.scheduleRetry();
    };
    for (const name of EVENT_NAMES) {
      es.addEventListener(name, (e) => {
        try {
          const data = JSON.parse((e as MessageEvent<string>).data) as FleetEventMap[typeof name];
          applyFleetEvent(this.qc, name, data);
        } catch {
          // A malformed event must not take the stream down.
        }
      });
    }
  }

  private scheduleRetry(): void {
    if (this.stopped) return;
    this.failures += 1;
    this.onStatus(this.failures >= 3 ? "offline" : "reconnecting");
    const delay = this.backoff;
    this.backoff = Math.min(this.backoff * 2, MAX_BACKOFF_MS);
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      if (!this.stopped) this.connect();
    }, delay);
  }
}

let shared: FleetEvents | null = null;

/** Starts (or returns) the app-wide stream. Call the returned function to stop it. */
export function startFleetEvents(qc: QueryClient): () => void {
  shared ??= new FleetEvents(qc);
  shared.start();
  const current = shared;
  return () => {
    current.stop();
    if (shared === current) shared = null;
  };
}

/** Epoch ms at which the shown data was last known to be current (see the "Updates paused" banner). */
export function useLastLiveAt(): number {
  return useSyncExternalStore(subscribeStatus, () => lastLiveAt, () => lastLiveAt);
}

/** Connection state of the shared stream, for the header indicator. */
export function useLiveStatus(): LiveStatus {
  return useSyncExternalStore(subscribeStatus, () => liveStatus, () => "connecting");
}
