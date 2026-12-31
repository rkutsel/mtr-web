/**
 * Realistic API fixtures for the e2e suite. Timestamps are relative to "now" so
 * relative-time formatting and time-range queries behave as in production.
 */
import type { AuditEntry,
  Agent,
  EnrollmentToken,
  HopStat,
  Overview,
  PathInfo,
  RouteChange,
  RunWithHops,
  SeriesPoint,
  Settings,
  Target,
} from "../src/api/types";

const MIN = 60_000;
const HOUR = 60 * MIN;

export const iso = (msAgo: number, now = Date.now()): string => new Date(now - msAgo).toISOString();

export const IDS = {
  fra: "ag_fra1",
  nyc: "ag_nyc1",
  sgp: "ag_sgp1",
  lab: "ag_lab1",
  cloudflare: "tg_cloudflare",
  api: "tg_api",
} as const;

export const PATH_A = "a1b2c3d4e5f60718";
export const PATH_B = "b7c8d9e0f1a21324";

export const settings: Settings = {
  version: "0.1.0",
  public_url: "https://mtr.example.net",
  grpc_public_url: "https://mtr.example.net:8443",
  ca_sha256: "9f2c4b1ea7d03358c6e1f07a2b5d49c8e3a61f0d7b8c2e54a9d1f3067b8e4c21",
  allow_private_targets: false,
  retention_days: 90,
  agent_retention_days: 14,
};

export function agents(now = Date.now()): Agent[] {
  const base = {
    labels: {},
    version: "0.1.0",
    os: "linux",
    arch: "x86_64",
    config_version: 7,
    config_applied_version: 7,
    rejected_targets: [],
    outbox_backlog: 0,
    cert_not_after: iso(-200 * 24 * HOUR, now),
    created_at: iso(30 * 24 * HOUR, now),
  };
  return [
    {
      ...base,
      id: IDS.fra,
      name: "fra-1",
      hostname: "edge-fra-01.example.net",
      region: "eu-central",
      lat: 50.11,
      lon: 8.68,
      labels: { provider: "hetzner", tier: "edge" },
      status: "active",
      online: true,
      last_seen_at: iso(8_000, now),
      last_ip: "203.0.113.10",
      connected_since: iso(3 * 24 * HOUR, now),
      target_count: 2,
    },
    {
      ...base,
      id: IDS.nyc,
      name: "nyc-1",
      hostname: "edge-nyc-01.example.net",
      region: "us-east",
      lat: 40.71,
      lon: -74.0,
      status: "active",
      online: true,
      last_seen_at: iso(5_000, now),
      last_ip: "198.51.100.24",
      connected_since: iso(26 * HOUR, now),
      target_count: 2,
    },
    {
      ...base,
      id: IDS.sgp,
      name: "sgp-1",
      hostname: "edge-sgp-01.example.net",
      region: "ap-southeast",
      lat: 1.35,
      lon: 103.82,
      status: "active",
      online: false,
      last_seen_at: iso(47 * MIN, now),
      last_ip: "192.0.2.77",
      connected_since: null,
      outbox_backlog: 128,
      config_applied_version: 6,
      rejected_targets: [{ target_id: IDS.api, reason: "private address not allowed" }],
      target_count: 1,
    },
    {
      ...base,
      id: IDS.lab,
      name: "old-lab",
      hostname: "lab-box.internal",
      region: "",
      lat: null,
      lon: null,
      status: "disabled",
      online: false,
      last_seen_at: iso(9 * 24 * HOUR, now),
      last_ip: null,
      connected_since: null,
      target_count: 0,
    },
  ];
}

export function targets(now = Date.now()): Target[] {
  const base = { rounds: 10, max_ttl: 30, multipath: "paris" as const, address_family: "any" as const, enabled: true };
  return [
    {
      ...base,
      id: IDS.cloudflare,
      name: "cloudflare-dns",
      host: "one.one.one.one",
      protocol: "icmp",
      port: null,
      interval_s: 60,
      all_agents: true,
      agent_ids: [],
      created_at: iso(29 * 24 * HOUR, now),
      updated_at: iso(29 * 24 * HOUR, now),
    },
    {
      ...base,
      id: IDS.api,
      name: "payments-api",
      host: "api.example.com",
      protocol: "tcp",
      port: 443,
      interval_s: 30,
      all_agents: false,
      agent_ids: [IDS.fra, IDS.nyc],
      created_at: iso(12 * 24 * HOUR, now),
      updated_at: iso(2 * 24 * HOUR, now),
    },
  ];
}

export const tokens = (now = Date.now()): EnrollmentToken[] => [
  { id: "tk_1", name: "ams-edge-01", created_at: iso(2 * HOUR, now), expires_at: iso(-22 * HOUR, now), max_uses: 1, uses: 0, revoked: false },
];

/** Route changes for fra-1 to cloudflare-dns, newest first, including a flapping burst. */
export function routeChanges(now = Date.now()): RouteChange[] {
  const mk = (id: string, ago: number, over: Partial<RouteChange>): RouteChange => ({
    id,
    agent_id: IDS.fra,
    agent_name: "fra-1",
    target_id: IDS.cloudflare,
    target_name: "cloudflare-dns",
    at: iso(ago, now),
    kind: "ip_path",
    from_path_hash: PATH_A,
    to_path_hash: PATH_B,
    flapping: false,
    details: {},
    ...over,
  });
  return [
    mk("rc_6", 25 * MIN, { kind: "rtt_recovery", from_path_hash: PATH_B, to_path_hash: PATH_B, details: { baseline_rtt_ms: 38.2, current_rtt_ms: 11.4 } }),
    mk("rc_5", 3 * HOUR, { flapping: true, from_path_hash: PATH_B, to_path_hash: PATH_A, details: { changed_ttls: [4, 5] } }),
    mk("rc_4", 3 * HOUR + 12 * MIN, { flapping: true, details: { changed_ttls: [4, 5] } }),
    mk("rc_3", 3 * HOUR + 31 * MIN, { flapping: true, from_path_hash: PATH_B, to_path_hash: PATH_A, details: { changed_ttls: [4, 5] } }),
    mk("rc_2", 9 * HOUR, { kind: "as_path", details: { from_as_path: [64500, 3356, 13335], to_as_path: [64500, 1299, 13335] } }),
    mk("rc_1", 14 * HOUR, { kind: "rtt_degradation", from_path_hash: PATH_A, to_path_hash: PATH_A, details: { baseline_rtt_ms: 11.4, current_rtt_ms: 38.2 } }),
  ];
}

/** An unrelated change on another pair, so fleet-wide views show more than one agent. */
export function otherChanges(now = Date.now()): RouteChange[] {
  return [
    {
      id: "rc_nyc_1",
      agent_id: IDS.nyc,
      agent_name: "nyc-1",
      target_id: IDS.api,
      target_name: "payments-api",
      at: iso(70 * MIN, now),
      kind: "unreachable",
      from_path_hash: PATH_A,
      to_path_hash: null,
      flapping: false,
      details: {},
    },
    {
      // A long AS chain with a long target name: the case that used to widen the overview past a phone screen.
      id: "rc_nyc_2",
      agent_id: IDS.nyc,
      agent_name: "nyc-1",
      target_id: IDS.api,
      target_name: "payments-api-internal-eu-central-1.example.net",
      at: iso(95 * MIN, now),
      kind: "as_path",
      from_path_hash: PATH_A,
      to_path_hash: PATH_B,
      flapping: false,
      details: {
        from_as_path: [64500, 7018, 3356, 1299, 174, 6762, 2914, 6453, 3257, 13335],
        to_as_path: [64500, 7018, 3356, 1299, 174, 6762, 2914, 6453, 1273, 13335],
      },
    },
  ];
}

export const allChanges = (now = Date.now()): RouteChange[] =>
  [...routeChanges(now), ...otherChanges(now)].sort((a, b) => Date.parse(b.at) - Date.parse(a.at));

export function overview(now = Date.now()): Overview {
  const ag = agents(now);
  const tg = targets(now);
  return {
    agents_total: ag.length,
    agents_online: ag.filter((a) => a.online).length,
    agents_disabled: ag.filter((a) => a.status === "disabled").length,
    targets_total: tg.length,
    targets_enabled: tg.filter((t) => t.enabled).length,
    route_changes_24h: 7,
    flapping_24h: 1,
    recent_changes: allChanges(now),
  };
}

/** One point every 15 minutes for the last 24 h; the path flips where the route changes occur. */
export function series(now = Date.now()): SeriesPoint[] {
  const points: SeriesPoint[] = [];
  const step = 15 * MIN;
  for (let ago = 24 * HOUR; ago >= 0; ago -= step) {
    const wobble = Math.sin(ago / (40 * MIN)) * 1.6;
    const degraded = ago <= 14 * HOUR && ago > 25 * MIN;
    const pathB = (ago <= 3 * HOUR + 31 * MIN && ago > 3 * HOUR + 12 * MIN) || (ago <= 3 * HOUR && ago > 25 * MIN && false);
    const avg = (degraded ? 38 : 11.4) + wobble + (ago % (90 * MIN) === 0 ? 4 : 0);
    const lossy = ago === 7 * HOUR;
    points.push({
      t: iso(ago, now),
      rtt_avg_ms: Math.round(avg * 100) / 100,
      rtt_best_ms: Math.round((avg - 1.2) * 100) / 100,
      rtt_worst_ms: Math.round((avg + 5.5) * 100) / 100,
      loss_pct: lossy ? 10 : 0,
      dest_reached: true,
      path_hash: pathB ? PATH_B : PATH_A,
    });
  }
  return points;
}

const hop = (ttl: number, ip: string | null, asn: number | null, host: string | null, avg: number | null, loss = 0): HopStat => ({
  ttl,
  addrs: ip ? [{ ip, hostname: host, asn, replies: 10 }] : [],
  sent: 10,
  recv: ip ? Math.round(10 * (1 - loss / 100)) : 0,
  loss_pct: ip ? loss : 100,
  last_ms: avg === null ? null : avg + 0.3,
  best_ms: avg === null ? null : avg - 0.9,
  avg_ms: avg,
  worst_ms: avg === null ? null : avg + 4.2,
  stdev_ms: avg === null ? null : 0.8,
});

export const hopsA: HopStat[] = [
  hop(1, "203.0.113.1", 64500, "gw.fra.example.net", 0.4),
  hop(2, "198.18.0.5", 64500, null, 0.9),
  hop(3, "80.81.192.40", 6695, "de-cix.fra.example", 1.6),
  hop(4, "4.69.220.17", 3356, "ae-1.level3.fra", 4.8),
  hop(5, "4.68.70.202", 3356, null, 7.1),
  hop(6, "162.158.84.5", 13335, "ae1.cloudflare.fra", 10.2),
  hop(7, "1.1.1.1", 13335, "one.one.one.one", 11.4),
];

export const hopsB: HopStat[] = [
  hop(1, "203.0.113.1", 64500, "gw.fra.example.net", 0.4),
  hop(2, "198.18.0.5", 64500, null, 0.9),
  hop(3, "80.81.192.40", 6695, "de-cix.fra.example", 1.6),
  hop(4, "62.115.9.101", 1299, "fra-b3-link.telia.net", 5.2),
  hop(5, null, null, null, null),
  hop(6, "162.158.84.9", 13335, "ae2.cloudflare.fra", 11.0, 10),
  hop(7, "1.1.1.1", 13335, "one.one.one.one", 12.3, 10),
];

export const paths: PathInfo[] = [
  {
    path_hash: PATH_A,
    as_path_hash: "as_aaaa",
    as_path: [64500, 6695, 3356, 13335],
    hops: hopsA.map((h) => ({ ttl: h.ttl, addrs: h.addrs.map((a) => a.ip), asns: h.addrs.map((a) => a.asn) })),
    first_seen_at: iso(24 * HOUR),
    last_seen_at: iso(3 * HOUR),
    run_count: 3120,
  },
  {
    path_hash: PATH_B,
    as_path_hash: "as_bbbb",
    as_path: [64500, 6695, 1299, 13335],
    hops: hopsB.map((h) => ({ ttl: h.ttl, addrs: h.addrs.map((a) => a.ip), asns: h.addrs.map((a) => a.asn) })),
    first_seen_at: iso(3 * HOUR + 31 * MIN),
    last_seen_at: iso(30 * MIN),
    run_count: 311,
  },
];

export function runs(now = Date.now()): RunWithHops[] {
  const summary = (ago: number, hash: string, avg: number, loss: number) => ({
    agent_id: IDS.fra,
    target_id: IDS.cloudflare,
    started_at: iso(ago, now),
    duration_ms: 9_400,
    resolved_ip: "1.1.1.1",
    path_hash: hash,
    as_path_hash: hash === PATH_A ? "as_aaaa" : "as_bbbb",
    dest_reached: true,
    hop_count: 7,
    loss_pct: loss,
    rtt_avg_ms: avg,
    rtt_best_ms: avg - 1,
    rtt_worst_ms: avg + 5,
    rtt_stdev_ms: 0.9,
  });
  return [
    { summary: summary(2 * MIN, PATH_A, 11.4, 0), hops: hopsA },
    { summary: summary(3 * HOUR + 20 * MIN, PATH_B, 12.3, 10), hops: hopsB },
    { summary: summary(3 * HOUR + 40 * MIN, PATH_A, 11.2, 0), hops: hopsA },
  ];
}

/** `AdhocUpdate` frames for the live MTR stream: two partial rounds, then done. */
export function adhocUpdates(sessionId: string, agentId: string) {
  const frame = (round: number, done: boolean, hops: HopStat[]) => ({
    session_id: sessionId,
    agent_id: agentId,
    round,
    total_rounds: 3,
    resolved_ip: "1.1.1.1",
    hops,
    done,
    error: null,
  });
  return [frame(1, false, hopsA.slice(0, 4)), frame(2, false, hopsA.slice(0, 6)), frame(3, true, hopsA)];
}

/** Audit entries, newest first. The mock serves six at a time. */
export function audit(now: number): AuditEntry[] {
  const entry = (id: number, hoursAgo: number, action: string, rest: Partial<AuditEntry> = {}): AuditEntry => ({
    id,
    at: new Date(now - hoursAgo * 3_600_000).toISOString(),
    actor_id: "us_1",
    actor: "admin",
    ip: "198.51.100.7",
    action,
    subject_id: null,
    subject: null,
    details: {},
    ...rest,
  });
  return [
    entry(8, 0.2, "target_updated", { subject: "Cloudflare DNS", details: { changes: { interval_s: [60, 30], enabled: [true, false] } } }),
    entry(7, 0.5, "sign_in"),
    entry(6, 0.6, "sign_in_failed", { actor_id: null, actor: "not signed in", ip: "2001:db8:12:34::9", subject: "admin", details: { reason: "wrong password" } }),
    entry(5, 20, "agent_enrolled", { actor_id: null, actor: "enrolling agent", ip: "203.0.113.20", subject: "fra-probe-1", details: { token: "frankfurt" } }),
    entry(4, 30, "token_created", { subject: "frankfurt", details: { expires_at: new Date(now).toISOString(), max_uses: 1 } }),
    entry(3, 50, "user_updated", { subject: "former-colleague", details: { changes: { disabled: [false, true] } } }),
    entry(2, 400, "target_deleted", { actor_id: "us_2", actor: "noc.shift", subject: "old-dns", details: { host: "192.0.2.53", protocol: "udp", port: 53 } }),
    entry(1, 900, "user_created", { actor_id: null, actor: "first server start", ip: null, subject: "admin", details: { role: "admin" } }),
  ];
}
