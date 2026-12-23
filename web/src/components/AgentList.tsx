import { Link } from "react-router";
import type { Agent } from "../api/types";
import { StatusDot } from "./ui/Badge";
import { Time } from "./ui/Time";

function rank(a: Agent): number {
  if (a.status === "disabled") return 2;
  return a.online ? 1 : 0;
}

/** Offline agents first (they need attention), then online, then disabled; by name within a group. */
export function sortAgentsForList(agents: readonly Agent[]): Agent[] {
  return [...agents].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

export function hasLocation(a: Pick<Agent, "lat" | "lon">): boolean {
  return a.lat !== null && a.lon !== null;
}

function statusOf(a: Agent): { tone: "ok" | "bad" | "idle"; label: string } {
  if (a.status === "disabled") return { tone: "idle", label: "Disabled" };
  return a.online ? { tone: "ok", label: "Online" } : { tone: "bad", label: "Offline" };
}

/**
 * Compact list under the map: one row per agent with status, last seen and target count.
 * Unlike the map it includes agents that have no coordinates.
 */
export function AgentList({ agents }: { agents: readonly Agent[] }) {
  return (
    <ul className="divide-y divide-line border-t border-line" aria-label="Agents">
      {sortAgentsForList(agents).map((a) => {
        const s = statusOf(a);
        return (
          <li key={a.id} data-testid="agent-list-item">
            <Link to={`/agents/${a.id}`} className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-0.5 px-4 py-2 text-[13px] hover:bg-surface-2">
              <StatusDot tone={s.tone} label={s.label} />
              <span className="min-w-0 truncate font-medium">{a.name}</span>
              {!hasLocation(a) ? <span className="text-xs text-muted">(no location)</span> : null}
              <span className="ml-auto flex items-center gap-3 text-xs text-muted">
                <span>
                  seen <Time iso={a.last_seen_at} />
                </span>
                <span className="tnum">
                  {a.target_count} target{a.target_count === 1 ? "" : "s"}
                </span>
              </span>
            </Link>
          </li>
        );
      })}
    </ul>
  );
}
