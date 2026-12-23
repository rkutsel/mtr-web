/** Pure helpers relating agents and targets. */
import type { Agent, Target } from "../api/types";
import { formatRelative } from "./format";

/** `PROTO host[:port]` in one string. */
export function describeEndpoint(t: Pick<Target, "host" | "protocol" | "port">): string {
  return `${t.protocol.toUpperCase()} ${t.host}${t.port ? `:${t.port}` : ""}`;
}

/** Targets an agent measures: those assigned to all agents plus those that list it. */
export function assignedTargets(targets: readonly Target[], agentId: string): Target[] {
  return targets.filter((t) => t.all_agents || t.agent_ids.includes(agentId));
}

/** The agents that measure a target: all active agents, or the picked ones. */
export function agentsForTarget(agents: readonly Agent[], target: Pick<Target, "all_agents" | "agent_ids">): Agent[] {
  return target.all_agents ? agents.filter((a) => a.status === "active") : agents.filter((a) => target.agent_ids.includes(a.id));
}

/** An agent that can run an on-demand trace right now: enabled and connected. */
export function isAgentUsable(a: Pick<Agent, "status" | "online">): boolean {
  return a.status === "active" && a.online;
}

/**
 * Why an agent cannot run an on-demand trace, in words for the picker; null when it can.
 * `now` is injectable for tests.
 */
export function agentUnavailableReason(a: Pick<Agent, "status" | "online" | "last_seen_at">, now: number = Date.now()): string | null {
  if (isAgentUsable(a)) return null;
  if (a.status === "disabled") return "Disabled";
  return a.last_seen_at ? `Offline - last seen ${formatRelative(a.last_seen_at, now)}` : "Offline - never seen";
}

/**
 * The picked agent ids that are known and usable, in pick order and without
 * duplicates. Ids may come from a URL (`?agent=`) or go stale as agents go
 * offline, so they must not reach a request unchecked.
 */
export function selectUsableAgents(selected: readonly string[], agents: readonly Pick<Agent, "id" | "status" | "online">[] | undefined): string[] {
  if (!agents) return [];
  const usable = new Set(agents.filter(isAgentUsable).map((a) => a.id));
  return [...new Set(selected)].filter((id) => usable.has(id));
}

/** Number of route changes per agent. */
export function countChangesByAgent(changes: readonly { agent_id: string }[] | undefined): Map<string, number> {
  const counts = new Map<string, number>();
  for (const c of changes ?? []) counts.set(c.agent_id, (counts.get(c.agent_id) ?? 0) + 1);
  return counts;
}
