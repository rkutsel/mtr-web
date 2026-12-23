import type { Overview } from "../api/types";
import { Stat } from "./ui/Card";

/** Agents that are enabled but not connected. Disabled agents are counted separately. */
export function offlineCount(o: Pick<Overview, "agents_total" | "agents_online" | "agents_disabled">): number {
  return Math.max(0, o.agents_total - o.agents_online - o.agents_disabled);
}

/** `3 offline, 1 disabled`, or `All connected` when there is nothing to report. */
export function agentsSub(o: Pick<Overview, "agents_total" | "agents_online" | "agents_disabled">): string {
  const offline = offlineCount(o);
  const parts: string[] = [];
  if (offline > 0) parts.push(`${offline} offline`);
  if (o.agents_disabled > 0) parts.push(`${o.agents_disabled} disabled`);
  return parts.length > 0 ? parts.join(", ") : "All connected";
}

/** The four KPI tiles at the top of the overview. Each links to the list it summarises. */
export function FleetTiles({ overview: o }: { overview: Overview }) {
  const offline = offlineCount(o);
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4" aria-label="Key figures" role="group">
      <Stat
        label="Agents online"
        value={`${o.agents_online} / ${o.agents_total}`}
        tone={o.agents_total > 0 && offline === 0 ? "ok" : offline > 0 ? "warn" : undefined}
        sub={agentsSub(o)}
        to={offline > 0 ? "/agents?status=offline" : "/agents"}
      />
      <Stat label="Active targets" value={`${o.targets_enabled} / ${o.targets_total}`} sub="enabled / total" to="/targets" />
      <Stat
        label="Route changes (24 h)"
        value={o.route_changes_24h}
        sub={o.flapping_24h > 0 ? `${o.flapping_24h} flapping` : "none flapping"}
        to="/changes"
      />
      <Stat
        label="Flapping paths (24 h)"
        value={o.flapping_24h}
        tone={o.flapping_24h > 0 ? "warn" : undefined}
        sub={o.flapping_24h > 0 ? "distinct paths changing repeatedly" : "Stable"}
        to={o.flapping_24h > 0 ? "/changes?flapping=1" : "/changes"}
      />
    </div>
  );
}
