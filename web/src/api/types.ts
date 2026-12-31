/**
 * Wire types of the mtr-server REST API (`/api/v1`) and SSE streams.
 * These mirror docs/ARCHITECTURE.md exactly; keep them in sync with it.
 */

export type Agent = {
  id: string;
  name: string;
  hostname: string;
  region: string;
  lat: number | null;
  lon: number | null;
  labels: Record<string, string>;
  status: "active" | "disabled";
  online: boolean;
  version: string;
  os: string;
  arch: string;
  last_seen_at: string | null;
  last_ip: string | null;
  connected_since: string | null;
  cert_not_after: string;
  config_version: number;
  config_applied_version: number;
  rejected_targets: { target_id: string; reason: string }[];
  outbox_backlog: number;
  target_count: number;
  created_at: string;
};

export type AgentPatch = Partial<{
  name: string;
  region: string;
  lat: number | null;
  lon: number | null;
  labels: Record<string, string>;
  status: "active" | "disabled";
}>;

export type EnrollmentToken = {
  id: string;
  name: string;
  created_at: string;
  expires_at: string;
  max_uses: number;
  uses: number;
  revoked: boolean;
};

export type Protocol = "icmp" | "udp" | "tcp";
export type Multipath = "classic" | "paris" | "dublin";
export type AddressFamily = "any" | "ipv4" | "ipv6";

export type Target = {
  id: string;
  name: string;
  host: string;
  protocol: Protocol;
  port: number | null;
  interval_s: number;
  rounds: number;
  max_ttl: number;
  multipath: Multipath;
  address_family: AddressFamily;
  all_agents: boolean;
  agent_ids: string[];
  enabled: boolean;
  created_at: string;
  updated_at: string;
};

/** `Target` without the server-assigned fields. */
export type TargetInput = Omit<Target, "id" | "created_at" | "updated_at">;

export type ChangeKind =
  | "ip_path"
  | "as_path"
  | "rtt_degradation"
  | "rtt_recovery"
  | "unreachable"
  | "reachable";

export type RouteChange = {
  id: string;
  agent_id: string;
  agent_name: string;
  target_id: string;
  target_name: string;
  at: string;
  kind: ChangeKind;
  from_path_hash: string | null;
  to_path_hash: string | null;
  flapping: boolean;
  details: Record<string, unknown>;
};

export type RunSummary = {
  agent_id: string;
  target_id: string;
  started_at: string;
  duration_ms: number;
  resolved_ip: string;
  path_hash: string;
  as_path_hash: string;
  dest_reached: boolean;
  hop_count: number;
  loss_pct: number;
  rtt_avg_ms: number | null;
  rtt_best_ms: number | null;
  rtt_worst_ms: number | null;
  rtt_stdev_ms: number | null;
};

export type HopAddr = {
  ip: string;
  hostname: string | null;
  asn: number | null;
  replies: number;
};

export type HopStat = {
  ttl: number;
  addrs: HopAddr[];
  sent: number;
  recv: number;
  loss_pct: number;
  last_ms: number | null;
  best_ms: number | null;
  avg_ms: number | null;
  worst_ms: number | null;
  stdev_ms: number | null;
};

export type PathHop = { ttl: number; addrs: string[]; asns: (number | null)[] };

export type PathInfo = {
  path_hash: string;
  as_path_hash: string;
  as_path: number[];
  hops: PathHop[];
  first_seen_at: string;
  last_seen_at: string | null;
  run_count: number;
};

export type SeriesPoint = {
  t: string;
  rtt_avg_ms: number | null;
  rtt_best_ms: number | null;
  rtt_worst_ms: number | null;
  loss_pct: number;
  dest_reached: boolean;
  path_hash: string;
  /** Present on server-bucketed points: runs aggregated into this bucket. */
  run_count?: number;
  /** Present on server-bucketed points: how many of those runs reached the destination. */
  reached_count?: number;
};

export type AdhocUpdate = {
  session_id: string;
  agent_id: string;
  round: number;
  total_rounds: number;
  resolved_ip: string | null;
  hops: HopStat[];
  done: boolean;
  error: string | null;
};

// ---- Endpoint payloads that are not named types in the contract ----

export type ErrorCode =
  | "invalid_input"
  | "invalid_credentials"
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "conflict"
  | "rate_limited"
  | "agent_offline"
  | "agent_timeout"
  | "busy"
  | "unavailable"
  | "internal";

export type ApiErrorBody = { error: string; message: string };

export type LoginRequest = { username: string; password: string };
export type Role = "viewer" | "operator" | "admin";
export type Me = { id: string; username: string; role: Role };
export type User = { id: string; username: string; role: Role; disabled: boolean; created_at: string };
export type NewUser = { username: string; role: Role };
export type UserPatch = { role?: Role; disabled?: boolean };
/** The password is shown once; the server keeps only a hash. */
export type CreatedUser = { user: User; password: string };
export type AuditAction =
  | "sign_in"
  | "sign_in_failed"
  | "password_changed"
  | "password_change_failed"
  | "password_reset"
  | "user_created"
  | "user_updated"
  | "token_created"
  | "token_revoked"
  | "agent_enrolled"
  | "agent_updated"
  | "agent_deleted"
  | "target_created"
  | "target_updated"
  | "target_deleted";
export type AuditEntry = {
  id: number;
  at: string;
  /** Null when nobody was signed in; `actor` then says what it was. */
  actor_id: string | null;
  actor: string;
  ip: string | null;
  /** An {@link AuditAction}, or one this version does not know. */
  action: string;
  subject_id: string | null;
  subject: string | null;
  /** `changes` maps each changed field to its old and new value. */
  details: { changes?: Record<string, [unknown, unknown]>; [key: string]: unknown };
};
export type AuditQuery = { q?: string; action?: AuditAction; since?: string };
export type AuditPage = { entries: AuditEntry[]; next_cursor: number | null };
export type PasswordChange = { current_password: string; new_password: string };

export type Settings = {
  version: string;
  public_url: string;
  grpc_public_url: string;
  ca_sha256: string;
  allow_private_targets: boolean;
  retention_days: number;
  agent_retention_days: number;
};

export type Overview = {
  agents_total: number;
  agents_online: number;
  /** Agents an operator disabled; they are neither online nor "offline". */
  agents_disabled: number;
  targets_total: number;
  targets_enabled: number;
  route_changes_24h: number;
  flapping_24h: number;
  recent_changes: RouteChange[];
};

export type CreateEnrollmentTokenRequest = {
  name: string;
  ttl_hours?: number;
  max_uses?: number;
};

export type CreatedEnrollmentToken = {
  token: EnrollmentToken;
  secret: string;
  join_command: string;
};

export type PathsQuery = {
  agent_id: string;
  target_id: string;
  since?: string;
  limit?: number;
};

export type RouteChangesQuery = {
  agent_id?: string;
  target_id?: string;
  kind?: ChangeKind;
  since?: string;
  until?: string;
  limit?: number;
};

export type SeriesQuery = {
  agent_id: string;
  target_id: string;
  since?: string;
  until?: string;
  max_points?: number;
};

export type SeriesResponse = { points: SeriesPoint[]; bucket_s: number | null };

export type RunsQuery = {
  target_id: string;
  since?: string;
  until?: string;
  limit?: number;
  include_hops?: boolean;
};

export type RunWithHops = { summary: RunSummary; hops: HopStat[] };
export type RunsResponse = { runs: RunWithHops[] };

export type StartMtrRequest = {
  agent_ids: string[];
  host: string;
  protocol?: Protocol;
  port?: number;
  rounds?: number;
  max_ttl?: number;
  multipath?: Multipath;
  address_family?: AddressFamily;
};

export type StartedMtrSession = {
  agent_id: string;
  session_id: string | null;
  error: string | null;
};

export type StartMtrResponse = { sessions: StartedMtrSession[] };

// ---- Fleet SSE payloads (`GET /api/v1/events`) ----

export type AgentStatusEvent = {
  agent_id: string;
  online: boolean;
  last_seen_at: string | null;
  version: string;
  outbox_backlog: number;
};

export type ConfigChangedEvent = { reason: string };

export type FleetEventMap = {
  agent_status: AgentStatusEvent;
  route_change: RouteChange;
  run_summary: RunSummary;
  config_changed: ConfigChangedEvent;
};

export type FleetEventName = keyof FleetEventMap;
