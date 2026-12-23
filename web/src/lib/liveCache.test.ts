import { describe, expect, it } from "vitest";
import type { Agent, Overview, RouteChange } from "../api/types";
import { applyAgentStatus, applyChangeToOverview, matchesChangeQuery, prependChange } from "./liveCache";

const agent = (id: string, online = false): Agent => ({
  id,
  name: id,
  hostname: id,
  region: "",
  lat: null,
  lon: null,
  labels: {},
  status: "active",
  online,
  version: "0.1.0",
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
});

const change = (id: string, over: Partial<RouteChange> = {}): RouteChange => ({
  id,
  agent_id: "a1",
  agent_name: "a1",
  target_id: "t1",
  target_name: "t1",
  at: "2026-12-15T10:00:00Z",
  kind: "ip_path",
  from_path_hash: "x",
  to_path_hash: "y",
  flapping: false,
  details: {},
  ...over,
});

describe("applyAgentStatus", () => {
  it("updates only the matching agent and keeps identity when unknown", () => {
    const list = [agent("a1"), agent("a2")];
    const next = applyAgentStatus(list, {
      agent_id: "a2",
      online: true,
      last_seen_at: "2026-12-15T10:00:00Z",
      version: "0.2.0",
      outbox_backlog: 4,
    });
    expect(next[0]).toBe(list[0]);
    expect(next[1]).toMatchObject({ online: true, version: "0.2.0", outbox_backlog: 4, connected_since: "2026-12-15T10:00:00Z" });
    expect(applyAgentStatus(list, { agent_id: "zz", online: true, last_seen_at: null, version: "", outbox_backlog: 0 })).toBe(list);
  });
  it("clears connected_since when going offline", () => {
    const a = { ...agent("a1", true), connected_since: "2026-12-15T09:00:00Z" };
    const [n] = applyAgentStatus([a], { agent_id: "a1", online: false, last_seen_at: null, version: "", outbox_backlog: 0 });
    expect(n?.connected_since).toBeNull();
    expect(n?.version).toBe("0.1.0");
  });
});

describe("matchesChangeQuery", () => {
  it("applies each filter", () => {
    const c = change("c1");
    expect(matchesChangeQuery(c, {})).toBe(true);
    expect(matchesChangeQuery(c, { agent_id: "a2" })).toBe(false);
    expect(matchesChangeQuery(c, { target_id: "t1", kind: "ip_path" })).toBe(true);
    expect(matchesChangeQuery(c, { kind: "as_path" })).toBe(false);
    expect(matchesChangeQuery(c, { since: "2026-12-15T11:00:00Z" })).toBe(false);
    expect(matchesChangeQuery(c, { until: "2026-12-15T09:00:00Z" })).toBe(false);
  });
});

describe("prependChange", () => {
  it("prepends, de-duplicates and caps", () => {
    const list = [change("c1")];
    expect(prependChange(list, change("c2")).map((c) => c.id)).toEqual(["c2", "c1"]);
    expect(prependChange(list, change("c1"))).toBe(list);
    expect(prependChange([change("a"), change("b")], change("c"), 2).map((c) => c.id)).toEqual(["c", "a"]);
  });
});

describe("applyChangeToOverview", () => {
  const o: Overview = {
    agents_total: 1,
    agents_online: 1,
    agents_disabled: 0,
    targets_total: 1,
    targets_enabled: 1,
    route_changes_24h: 3,
    flapping_24h: 1,
    recent_changes: Array.from({ length: 10 }, (_, i) => change(`r${i}`)),
  };
  it("bumps counters and keeps ten recent", () => {
    const n = applyChangeToOverview(o, change("new", { flapping: true }));
    expect(n.recent_changes).toHaveLength(10);
    expect(n.recent_changes[0]?.id).toBe("new");
    expect(n.route_changes_24h).toBe(4);
    expect(n.flapping_24h).toBe(2);
    expect(applyChangeToOverview(n, change("new"))).toBe(n);
  });
});
