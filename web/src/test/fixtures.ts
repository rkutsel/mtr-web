import type { Agent } from "../api/types";

/** An online, enabled, located agent; override what a test cares about. */
export function agentFixture(over: Partial<Agent> = {}): Agent {
  return {
    id: "ag_1",
    name: "agent-1",
    hostname: "agent-1.example.net",
    region: "eu",
    lat: 50,
    lon: 8,
    labels: {},
    status: "active",
    online: true,
    version: "0.1.0",
    os: "linux",
    arch: "x86_64",
    last_seen_at: new Date(Date.now() - 60_000).toISOString(),
    last_ip: "203.0.113.5",
    connected_since: null,
    cert_not_after: "2030-01-01T00:00:00Z",
    config_version: 1,
    config_applied_version: 1,
    rejected_targets: [],
    outbox_backlog: 0,
    target_count: 2,
    created_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}
