/**
 * Pure reducers that apply fleet events (`api/events.ts`) to cached query data.
 * Kept free of react-query so they are trivially testable.
 */
import type { Agent, AgentStatusEvent, Overview, RouteChange, RouteChangesQuery } from "../api/types";

export const MAX_CACHED_CHANGES = 1000;

/** Marks an agent online/offline and refreshes the fields carried by `agent_status`. */
export function applyAgentStatus(agents: Agent[], ev: AgentStatusEvent): Agent[] {
  let hit = false;
  const next = agents.map((a) => {
    if (a.id !== ev.agent_id) return a;
    hit = true;
    return patchAgent(a, ev);
  });
  return hit ? next : agents;
}

export function patchAgent(a: Agent, ev: AgentStatusEvent): Agent {
  return {
    ...a,
    online: ev.online,
    last_seen_at: ev.last_seen_at ?? a.last_seen_at,
    version: ev.version || a.version,
    outbox_backlog: ev.outbox_backlog,
    connected_since: ev.online ? (a.online ? a.connected_since : ev.last_seen_at ?? a.connected_since) : null,
  };
}

/** Does a change belong in a cached `/route-changes` result for `query`? */
export function matchesChangeQuery(change: RouteChange, q: RouteChangesQuery): boolean {
  if (q.agent_id && q.agent_id !== change.agent_id) return false;
  if (q.target_id && q.target_id !== change.target_id) return false;
  if (q.kind && q.kind !== change.kind) return false;
  const at = Date.parse(change.at);
  if (q.since && at < Date.parse(q.since)) return false;
  if (q.until && at > Date.parse(q.until)) return false;
  return true;
}

/** Prepends a change to a newest-first list, ignoring duplicates and honouring `limit`. */
export function prependChange(list: RouteChange[], change: RouteChange, limit?: number): RouteChange[] {
  if (list.some((c) => c.id === change.id)) return list;
  const next = [change, ...list];
  const cap = Math.min(limit ?? MAX_CACHED_CHANGES, MAX_CACHED_CHANGES);
  return next.length > cap ? next.slice(0, cap) : next;
}

/** Folds a live change into the overview: recent feed (10) and 24 h counters. */
export function applyChangeToOverview(o: Overview, change: RouteChange): Overview {
  if (o.recent_changes.some((c) => c.id === change.id)) return o;
  return {
    ...o,
    recent_changes: [change, ...o.recent_changes].slice(0, 10),
    route_changes_24h: o.route_changes_24h + 1,
    flapping_24h: o.flapping_24h + (change.flapping ? 1 : 0),
  };
}
