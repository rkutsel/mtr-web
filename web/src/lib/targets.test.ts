import { describe, expect, it } from "vitest";
import type { Agent, Target } from "../api/types";
import { agentUnavailableReason, agentsForTarget, assignedTargets, countChangesByAgent, describeEndpoint, isAgentUsable, selectUsableAgents } from "./targets";

function target(over: Partial<Target> = {}): Target {
  return {
    id: "t1",
    name: "cf",
    host: "one.one.one.one",
    protocol: "icmp",
    port: null,
    interval_s: 60,
    rounds: 10,
    max_ttl: 30,
    multipath: "paris",
    address_family: "any",
    all_agents: false,
    agent_ids: [],
    enabled: true,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}

function agent(id: string, status: Agent["status"] = "active"): Agent {
  return {
    id,
    name: id,
    hostname: id,
    region: "",
    lat: null,
    lon: null,
    labels: {},
    status,
    online: true,
    version: "1",
    os: "linux",
    arch: "x86_64",
    last_seen_at: null,
    last_ip: null,
    connected_since: null,
    cert_not_after: "2027-01-01T00:00:00Z",
    config_version: 1,
    config_applied_version: 1,
    rejected_targets: [],
    outbox_backlog: 0,
    target_count: 0,
    created_at: "2026-01-01T00:00:00Z",
  };
}

describe("describeEndpoint", () => {
  it("omits the port when there is none", () => {
    expect(describeEndpoint(target())).toBe("ICMP one.one.one.one");
  });
  it("appends the port", () => {
    expect(describeEndpoint(target({ protocol: "tcp", port: 443 }))).toBe("TCP one.one.one.one:443");
  });
});

describe("assignedTargets", () => {
  const list = [target({ id: "a", all_agents: true }), target({ id: "b", agent_ids: ["x"] }), target({ id: "c", agent_ids: ["y"] })];
  it("keeps all-agent targets and those naming the agent", () => {
    expect(assignedTargets(list, "x").map((t) => t.id)).toEqual(["a", "b"]);
  });
});

describe("agentsForTarget", () => {
  const agents = [agent("x"), agent("y"), agent("z", "disabled")];
  it("uses every active agent for all-agent targets", () => {
    expect(agentsForTarget(agents, { all_agents: true, agent_ids: [] }).map((a) => a.id)).toEqual(["x", "y"]);
  });
  it("uses the listed agents otherwise", () => {
    expect(agentsForTarget(agents, { all_agents: false, agent_ids: ["z"] }).map((a) => a.id)).toEqual(["z"]);
  });
});

describe("selectUsableAgents / countChangesByAgent", () => {
  const fleet = [
    { id: "a", status: "active" as const, online: true },
    { id: "b", status: "active" as const, online: false },
    { id: "c", status: "disabled" as const, online: true },
  ];
  it("keeps only known, enabled and online agents, once each", () => {
    expect(selectUsableAgents(["a", "b", "c", "zzz", "a"], fleet)).toEqual(["a"]);
    expect(selectUsableAgents(["a"], undefined)).toEqual([]);
    expect(isAgentUsable(fleet[0]!)).toBe(true);
    expect(isAgentUsable(fleet[2]!)).toBe(false);
  });
  it("counts changes per agent", () => {
    const counts = countChangesByAgent([{ agent_id: "a" }, { agent_id: "b" }, { agent_id: "a" }]);
    expect(counts.get("a")).toBe(2);
    expect(counts.get("b")).toBe(1);
    expect(countChangesByAgent(undefined).size).toBe(0);
  });
});

describe("agentUnavailableReason", () => {
  const now = Date.parse("2026-06-01T12:00:00Z");
  it("is null for an online, enabled agent", () => {
    expect(agentUnavailableReason({ status: "active", online: true, last_seen_at: null }, now)).toBeNull();
  });
  it("says Disabled for a disabled agent, even a connected one", () => {
    expect(agentUnavailableReason({ status: "disabled", online: true, last_seen_at: null }, now)).toBe("Disabled");
  });
  it("gives the last-seen time for an offline agent", () => {
    expect(agentUnavailableReason({ status: "active", online: false, last_seen_at: "2026-06-01T11:55:00Z" }, now)).toBe("Offline - last seen 5m ago");
    expect(agentUnavailableReason({ status: "active", online: false, last_seen_at: null }, now)).toBe("Offline - never seen");
  });
});
