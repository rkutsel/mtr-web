# mtrapp architecture and contracts

This file is the source of truth that the agent, the server and the web UI are
built against. If code and this file disagree, fix one of them in the same
change.

```
 Browser (React SPA) --HTTP JSON + SSE--> +-----------------------------+ <-- gRPC Session over mTLS -- mtr-agent (region A)
                                          | mtr-server                  | <-- agent-initiated, NAT-safe -- mtr-agent (region B)
                                          |  axum  :8080 (UI + API)     | <-- ...                      -- mtr-agent (region N)
                                          |  tonic :8443 (agents, mTLS) |     each agent: trippy-core probes
                                          |  Postgres (fleet view)      |     + local SQLite (source of truth)
                                          +-----------------------------+
```

## Repository layout

| Path | What |
|---|---|
| `proto/mtrapp/v1/agent.proto` | Agent <-> server protocol (gRPC). |
| `crates/mtr-proto` | Generated Rust types (protox + tonic-prost-build, no `protoc` needed). |
| `crates/mtr-core` | Pure logic: path model, hashing, change detector, target safety. No IO. |
| `crates/mtr-agent` | Agent binary. |
| `crates/mtr-server` | Server binary. SQL migrations in `crates/mtr-server/migrations`. |
| `web/` | React + Vite + TypeScript UI. Built into `web/dist`, embedded in the server binary. |
| `deploy/` | `docker-compose.yml` (Postgres for dev), `docker/` (server and agent images, demo stack, systemd test image), `systemd/mtr-agent.service` (agent unit). |
| `scripts/` | Dev and end-to-end scripts. |

## Conventions

* Rust 2024 edition, stable toolchain. `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` must pass.
* Errors: `anyhow` in binaries, `thiserror` in libraries.
* Logging: `tracing`; `RUST_LOG` controls level; `--log-format json` for production.
* Time: milliseconds since the Unix epoch (`i64`) inside Rust and protobuf; RFC 3339 UTC strings in JSON.
* IDs: UUID strings. Agents generate `change_id` (UUID v7). Server generates agent, target, token and session ids (UUID v4).
* Change kinds are the same strings everywhere: `ip_path`, `as_path`, `rtt_degradation`, `rtt_recovery`, `unreachable`, `reachable` (`mtr_core::ChangeKind::as_str`).
* Protocol strings in JSON/SQL: `icmp`, `udp`, `tcp`. Multipath: `classic`, `paris`, `dublin`. Address family: `any`, `ipv4`, `ipv6`.
* Dependencies: prefer the versions already in the workspace and crate manifests. Add a dependency only to the crate that needs it.

## Trust and security model

* **Agents dial out.** The server never connects to an agent. All server -> agent traffic rides on the `Session` stream the agent opened. Works behind NAT/CGNAT with no inbound ports.
* **Internal CA.** On first start the server creates a CA (ECDSA P-256, 10 years) in `MTR_DATA_DIR/ca/` (`ca.key.pem` mode 0600, `ca.cert.pem`). The CA is long-lived state: losing `MTR_DATA_DIR/ca/` invalidates every enrolled agent (their pinned CA hash no longer matches), so back it up (`ca.key.pem` is a secret). If the CA files are missing while the `agents` table is non-empty the server refuses to start with a clear error unless `MTR_CA_REGENERATE=true` is set (explicit disaster-recovery opt-in; all agents must then re-enroll). It issues the gRPC server certificate (1 year, SANs from `MTR_GRPC_TLS_NAMES`, stored as `server.cert.pem` and `server.key.pem` in the same directory) and agent client certificates. The server certificate is checked only at start-up. It is reissued at start when it is missing, when it expires within 30 days, or when the SAN list changed. A running server never renews it. A server that runs for a year without a restart serves an expired certificate and every agent fails the TLS handshake. Operational rule: restart the server at least once in the last 30 days before the certificate expires (days 335 to 365 after it was issued). A restart earlier than that keeps the old certificate and does not extend its life. A routine restart at least every 30 days always falls in that window. Check the expiry with `openssl x509 -enddate -noout -in $MTR_DATA_DIR/ca/server.cert.pem`.
* **Enrollment.**
  1. An admin creates an enrollment token in the UI. The secret is shown once: `mtr_et_<43 chars base64url of 32 random bytes>`. The server stores only SHA-256 of the secret.
  2. The UI shows a join command:
     `mtr-agent enroll --server <MTR_GRPC_PUBLIC_URL> --ca-url <public_url>/api/v1/ca.pem --ca-sha256 <hex sha256 of CA cert DER> --token <secret>`
  3. The agent downloads the CA PEM from `--ca-url` (plain HTTP is fine; the pin authenticates it), checks SHA-256 of its DER equals `--ca-sha256`, saves it, generates an ECDSA P-256 key and a CSR, and calls `Enroll` over TLS that trusts only that CA.
  4. The server checks the token (exists, not revoked, not expired, `uses < max_uses`), increments `uses`, creates the agent row, and signs a client cert: subject CN `agent-<uuid>`, SAN URI `urn:mtrapp:agent:<uuid>`, EKU clientAuth, validity `MTR_AGENT_CERT_DAYS` (default 30). Only the CSR's public key is used.
* **Session auth.** The gRPC listener requests client certs but does not require them (so `Enroll` works). `Session` requires a peer cert chaining to the CA. The agent id comes only from the cert's URI SAN. The agent must exist, have `status = 'active'`, and the cert serial must equal `agents.cert_serial` or `agents.pending_cert_serial`. The first Session with the pending cert makes it the current one, which revokes the previous cert. Otherwise `PERMISSION_DENIED`. A new Session for an agent replaces (closes) the old one.
* **Renewal.** When its cert expires within 10 days, the agent sends `RenewRequest` with a new CSR (new key) on the Session. The server signs it, stores it as `pending_cert_serial`/`pending_cert_not_after`, and replies. The old cert keeps working until the new one is used, so a lost reply cannot lock the agent out. The agent swaps files atomically and reconnects with the new identity.
* **Abuse limits.** Agents only run the predefined measurements in the proto (scheduled MTR, ad-hoc MTR, local queries). Both sides enforce `mtr_core::safety` (blocked address ranges, parameter ranges, `limits::*`). Agents re-check every resolved IP before probing. The agent data directory is mode 0700 and the SQLite files (db, -wal, -shm) are 0600. `Enroll` is refused with `RESOURCE_EXHAUSTED` after 30 invalid tokens per minute from one peer address (per /64 for IPv6); valid enrollments never count. The agent-local `--allow-private-targets` flag is a ceiling: private targets are probed only when both the server setting and the local flag allow it.
* **UI auth.** Username/password (argon2id). Users have a role (`viewer`, `operator`, `admin`) and can be disabled, never deleted. Bootstrap admin from `MTR_ADMIN_USERNAME`/`MTR_ADMIN_PASSWORD`; if the password is unset when no users exist, the server generates one and writes it once to `MTR_DATA_DIR/admin-password.txt` (mode 0600) and prints only the file path (never the password) in the log. Sessions: random 32-byte token in an `HttpOnly; SameSite=Strict; Path=/` cookie `mtr_session` (`Secure` when `MTR_COOKIE_SECURE=true`, or, when the variable is unset, when the request arrived with `X-Forwarded-Proto: https`); only SHA-256 of the token is stored. Every non-GET `/api` request must carry header `x-mtr-client: web` (CSRF guard; no CORS is enabled). Login is rate-limited to 10 failed attempts per minute per client IP, or per /64 for IPv6 (an attempt counts from the moment it starts and a successful login clears the count). A signed-in user can change the password (`POST /auth/password`); that ends all of the user's sessions, their event streams included, and gives the caller a new one. `mtr-server reset-password [--username NAME]` replaces a lost password with a random one, printed once on stdout, and ends the user's sessions; it needs only access to the database. At most 4 password verifications run at once; a login that waits longer than 5 s for a slot gets `503 busy`. The client IP is the TCP peer address unless the peer is listed in `MTR_TRUSTED_PROXIES`, in which case the right-most untrusted entry of `X-Forwarded-For` is used (entries left of an unreadable one are ignored). A session is re-validated (expiry, logout) while an SSE stream is open; the stream ends with the session. Responses carry a `Content-Security-Policy` (`default-src 'self'`, no inline script, map data only from `https://demotiles.maplibre.org`) and `X-Content-Type-Options: nosniff`; behind HTTPS the reverse proxy should add HSTS.

## Agent (`crates/mtr-agent`)

### CLI

```
mtr-agent enroll --server <https://host:8443> --token <secret> --ca-url <url> --ca-sha256 <hex> [--data-dir DIR] [--region <hint>] [--force]
mtr-agent run    [--data-dir DIR] [--privilege-mode auto|privileged|unprivileged] [--allow-private-targets] [--max-concurrent-traces 8] [--no-asn-lookup] [--log-format text|json]
mtr-agent trace  <host> [--protocol icmp|udp|tcp] [--port N] [--rounds 10] [--max-ttl 30] [--multipath paris] [--privilege-mode ...] [--allow-private-targets]
mtr-agent status [--data-dir DIR]
```

Every flag also reads an env var `MTR_AGENT_<FLAG_IN_UPPER_SNAKE>` (e.g. `MTR_AGENT_DATA_DIR`). Default data dir: `/var/lib/mtr-agent` on Linux when running as root or under systemd `StateDirectory`, otherwise `./data/agent`.

`enroll` refuses to overwrite an existing identity unless `--force`. `trace` runs one MTR locally and prints an mtr-style table (no server needed). `status` prints identity, cert expiry, server URL, config version, target count, outbox backlog.

### Data directory

```
<data-dir>/agent.db              SQLite (WAL)
<data-dir>/identity/key.pem      0600
<data-dir>/identity/cert.pem
<data-dir>/identity/ca.pem
<data-dir>/identity/server.json  {"server_url": "...", "agent_id": "..."}
```

### Agent SQLite schema

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- keys: schema_version, next_seq, config_version, settings_json

CREATE TABLE targets (
  id         TEXT PRIMARY KEY,
  spec_json  TEXT NOT NULL,      -- serde form of the proto Target
  updated_at INTEGER NOT NULL
);

CREATE TABLE paths (
  target_id    TEXT NOT NULL,
  path_hash    TEXT NOT NULL,    -- KnownPath.id
  as_path_hash TEXT NOT NULL,
  as_path_json TEXT NOT NULL,
  hops_json    TEXT NOT NULL,    -- mtr_core::Path
  first_seen   INTEGER NOT NULL,
  last_seen    INTEGER NOT NULL,
  seen_count   INTEGER NOT NULL,
  PRIMARY KEY (target_id, path_hash)
);

CREATE TABLE runs (
  id            INTEGER PRIMARY KEY,
  target_id     TEXT NOT NULL,
  started_at    INTEGER NOT NULL,
  duration_ms   INTEGER NOT NULL,
  resolved_ip   TEXT NOT NULL,
  path_hash     TEXT,
  as_path_hash  TEXT,
  dest_reached  INTEGER NOT NULL,
  hop_count     INTEGER NOT NULL,
  loss_pct      REAL NOT NULL,
  rtt_avg_ms    REAL, rtt_best_ms REAL, rtt_worst_ms REAL, rtt_stdev_ms REAL
);
CREATE INDEX runs_target_time ON runs (target_id, started_at);

CREATE TABLE hop_stats (
  run_id     INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  ttl        INTEGER NOT NULL,
  addrs_json TEXT NOT NULL,      -- [{"ip","hostname","asn","replies"}]
  sent INTEGER NOT NULL, recv INTEGER NOT NULL, loss_pct REAL NOT NULL,
  last_ms REAL, best_ms REAL, avg_ms REAL, worst_ms REAL, stdev_ms REAL,
  PRIMARY KEY (run_id, ttl)
);

CREATE TABLE route_changes (
  id           TEXT PRIMARY KEY, -- change_id (UUID v7)
  target_id    TEXT NOT NULL,
  at           INTEGER NOT NULL,
  kind         TEXT NOT NULL,
  from_path    TEXT,
  to_path      TEXT,
  flapping     INTEGER NOT NULL,
  details_json TEXT NOT NULL
);
CREATE INDEX route_changes_target_time ON route_changes (target_id, at);

CREATE TABLE detector_state (target_id TEXT PRIMARY KEY, state_json TEXT NOT NULL, updated_at INTEGER NOT NULL);

CREATE TABLE outbox (
  seq        INTEGER PRIMARY KEY, -- assigned from meta.next_seq
  created_at INTEGER NOT NULL,
  kind       TEXT NOT NULL,       -- run_summary | path_observed | route_change
  payload    BLOB NOT NULL        -- prost-encoded mtr_proto::OutboxEvent (with seq set)
);

CREATE TABLE asn_cache (ip TEXT PRIMARY KEY, asn INTEGER, as_name TEXT, fetched_at INTEGER NOT NULL);
```

A run is stored atomically: `runs` + `hop_stats` + `paths` upserts + `route_changes` + `detector_state` + all outbox rows in one transaction.

Retention (hourly): delete `runs` older than `settings.retention_days` (default 14; cascades `hop_stats`); delete `route_changes` older than 365 days; `asn_cache` entries older than 7 days are refreshed on use. Outbox cap: when more than 200 000 rows are unacked, delete the oldest `run_summary` rows (never `path_observed` or `route_change`) and log a warning.

### Runtime

* **Scheduler.** One tokio task per target. First run at a random offset within `interval_s` (spreads load), then every `interval_s`. Tick: resolve host (respecting address family) -> `safety::check_ip` -> trace -> `Detector::observe` -> store -> notify the link. Concurrency across targets is limited by a semaphore (`--max-concurrent-traces`, default 8). Capacity rule: a target needs about `duration` seconds of a slot per `interval_s`, where `duration` is roughly `rounds * probe_interval + timeouts` (for 10 rounds up to ~15 s); sustainable targets ~= `max_concurrent_traces * interval_s / duration`. Ticks that cannot start because the previous run is still in progress are skipped (`MissedTickBehavior::Skip`); the agent counts them, logs a rate-limited warning (once per target per 10 minutes) and reports the total in its heartbeat log line. Config changes reconcile tasks: start new, abort removed, restart changed.
* **Probe engine.** `trippy-core` 0.13.0 (pinned with `=`), run on blocking threads. The multipath strategy (`paris` default, `dublin`, `classic`) only affects UDP probes; ICMP and TCP traces ignore it (the agent warns when it is set for another protocol). The ICMP identifier and UDP source port of a target are derived deterministically from the target id (stable across runs, spread over 49152..65535; a process-wide counter is used only to avoid collisions between concurrently running targets). Privilege mode `auto` tries privileged raw sockets and falls back to unprivileged when that fails. **Unprivileged mode (ICMP datagram sockets) works on macOS only**: with trippy-core 0.13.0 on Linux the ICMP probe socket fails with `ENOPROTOOPT` (os error 92) because it sets `IP_HDRINCL` on a `SOCK_DGRAM` ICMP socket; on Linux run privileged (`CAP_NET_RAW`/root). Unprivileged mode supports ICMP (macOS only) and TCP (destination hop only); scheduled targets the active mode cannot serve (UDP always, ICMP on Linux) are reported in `ConfigAck.rejected_targets` with a reason, and `mtr-agent trace` exits non-zero when the destination was not reached. Probe failures are reported with a mode-aware message that never advises switching to unprivileged on Linux. Produces `mtr_core::RunObservation`.
* **Unreached runs.** When the destination does not reply (`dest_reached = false`), `RunObservation::dest_stats()` yields `loss_pct = 100`, all RTT fields absent (0 on the wire; the server stores NULL), and `hop_count` = highest responding TTL (0 if nothing replied). Per-hop detail on the agent still has each hop's own loss/RTT. Consumers (server aggregates, UI charts/summaries) must treat an unreached run as 100 % loss with no RTT sample.
* **ASN lookup.** Team Cymru DNS (`origin.asn.cymru.com` / `origin6.asn.cymru.com` TXT), cached in `asn_cache`, skipped for non-public IPs and with `--no-asn-lookup`. Lookup failures leave `asn = None`; they never fail a run. Reverse DNS is done only for ad-hoc runs.
* **Link.** Reconnect loop with exponential backoff (1 s doubling to 60 s, plus jitter). tonic `Channel` with mTLS (`ca.pem`, `cert.pem`/`key.pem`), HTTP/2 keepalive 20 s, connect timeout 10 s. Opens `Session`, sends `Hello`, waits for `Welcome` (10 s timeout), deletes local outbox rows `<= last_seq`, then streams outbox rows `> last_seq` in batches of up to 256, at most 4 unacked batches in flight. On `OutboxAck` deletes rows `<= up_to_seq`. Heartbeat every 15 s. Handles `ConfigUpdate` (validate with `mtr_core::safety`, persist, reconcile, reply `ConfigAck` with rejected targets), `AdhocRequest` (limit 2 concurrent, one `AdhocUpdate` per round, final `done = true`; `AdhocCancel` stops sending updates and ends the trace as soon as possible), `QueryRequest` (`RunsQuery` from SQLite, limit capped at 500), `RenewResponse`.
* **Offline behaviour.** The agent keeps probing on its last persisted config while disconnected; the outbox buffers events.

## Server (`crates/mtr-server`)

### Configuration (env vars, also CLI flags)

| Env | Default | Meaning |
|---|---|---|
| `MTR_DATABASE_URL` | `postgres://mtr:mtr@localhost:5433/mtr` | Postgres. |
| `MTR_HTTP_ADDR` | `0.0.0.0:8080` | UI + REST + SSE. |
| `MTR_GRPC_ADDR` | `0.0.0.0:8443` | Agent gRPC (TLS). |
| `MTR_PUBLIC_URL` | derived from request `Host` / `X-Forwarded-Proto` | Base URL used in the join command's `--ca-url`. |
| `MTR_GRPC_PUBLIC_URL` | `https://localhost:8443` | `--server` in the join command. |
| `MTR_GRPC_TLS_NAMES` | `localhost,127.0.0.1` | SANs of the gRPC server cert (DNS names or IPs). |
| `MTR_DATA_DIR` | `./data/server` | CA and server cert. |
| `MTR_ADMIN_USERNAME` / `MTR_ADMIN_PASSWORD` | `admin` / generated | Bootstrap admin (only when the users table is empty). |
| `MTR_COOKIE_SECURE` | auto | `true`/`false` forces the `Secure` flag; unset = set when `X-Forwarded-Proto: https`. |
| `MTR_TRUSTED_PROXIES` | empty | Comma-separated IPs/CIDRs of reverse proxies whose `X-Forwarded-For`/`X-Forwarded-Proto` are honoured. |
| `MTR_CA_REGENERATE` | `false` | Allow creating a new CA when CA files are missing but agents exist (all agents must re-enroll). |
| `MTR_DB_INGEST_POOL` / `MTR_DB_API_POOL` | `8` / `8` | Separate Postgres pools for gRPC ingest and REST so UI load cannot starve ingest. |
| `MTR_API_STATEMENT_TIMEOUT_S` | `15` | `statement_timeout` for the REST pool. |
| `MTR_API_HEAVY_CONCURRENCY` | `4` | Max concurrent `/series` + `/paths` queries; over the limit -> `503 busy` + `Retry-After`. |
| `MTR_SESSION_TTL_HOURS` | `168` | UI session lifetime. |
| `MTR_AGENT_CERT_DAYS` | `30` | Agent client cert validity. |
| `MTR_RETENTION_DAYS` | `90` | `run_summaries` retention. See storage sizing below. |
| `MTR_AGENT_RETENTION_DAYS` | `14` | Pushed to agents in `AgentSettings`. |
| `MTR_CONFIRM_RUNS` | `3` | Pushed to agents in `AgentSettings`. |
| `MTR_ALLOW_PRIVATE_TARGETS` | `false` | Allow private destinations (lab). |
| `MTR_WEB_DIR` | unset | Serve the UI from this directory instead of the embedded build. |

### Postgres schema

```sql
CREATE TABLE users (
  id            UUID PRIMARY KEY,
  username      TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  role          TEXT NOT NULL DEFAULT 'viewer', -- migration 0005: viewer | operator | admin
  disabled_at   TIMESTAMPTZ                     -- migration 0005: NULL while active
);

CREATE TABLE sessions (
  token_hash BYTEA PRIMARY KEY,
  user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE enrollment_tokens (
  id          UUID PRIMARY KEY,
  name        TEXT NOT NULL,
  secret_hash BYTEA NOT NULL UNIQUE,
  created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
  created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  expires_at  TIMESTAMPTZ NOT NULL,
  max_uses    INTEGER NOT NULL,
  uses        INTEGER NOT NULL DEFAULT 0,
  revoked     BOOLEAN NOT NULL DEFAULT false
);

CREATE TABLE agents (
  id                     UUID PRIMARY KEY,
  name                   TEXT NOT NULL,
  hostname               TEXT NOT NULL,
  region                 TEXT NOT NULL DEFAULT '',
  lat                    DOUBLE PRECISION,
  lon                    DOUBLE PRECISION,
  labels                 JSONB NOT NULL DEFAULT '{}',
  status                 TEXT NOT NULL DEFAULT 'active',   -- active | disabled
  version                TEXT NOT NULL DEFAULT '',
  os                     TEXT NOT NULL DEFAULT '',
  arch                   TEXT NOT NULL DEFAULT '',
  enrolled_with          UUID REFERENCES enrollment_tokens(id) ON DELETE SET NULL,
  cert_serial            TEXT NOT NULL,
  cert_not_after         TIMESTAMPTZ NOT NULL,
  pending_cert_serial    TEXT,            -- renewed, not used yet
  pending_cert_not_after TIMESTAMPTZ,
  last_seen_at           TIMESTAMPTZ,
  last_ip                TEXT,
  connected_since        TIMESTAMPTZ,     -- NULL when offline
  config_version         BIGINT NOT NULL DEFAULT 1,
  config_applied_version BIGINT NOT NULL DEFAULT 0,
  rejected_targets       JSONB NOT NULL DEFAULT '[]',
  outbox_backlog         BIGINT NOT NULL DEFAULT 0,
  last_seq               BIGINT NOT NULL DEFAULT 0,
  created_at             TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE targets (
  id             UUID PRIMARY KEY,
  name           TEXT NOT NULL,
  host           TEXT NOT NULL,
  protocol       TEXT NOT NULL DEFAULT 'icmp',
  port           INTEGER,
  interval_s     INTEGER NOT NULL DEFAULT 60,
  rounds         INTEGER NOT NULL DEFAULT 10,
  max_ttl        INTEGER NOT NULL DEFAULT 30,
  multipath      TEXT NOT NULL DEFAULT 'paris',
  address_family TEXT NOT NULL DEFAULT 'any',
  all_agents     BOOLEAN NOT NULL DEFAULT true,
  enabled        BOOLEAN NOT NULL DEFAULT true,
  created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE target_assignments (
  target_id UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  agent_id  UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  PRIMARY KEY (target_id, agent_id)
);

CREATE TABLE paths (
  agent_id     UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  target_id    UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  path_hash    TEXT NOT NULL,
  as_path_hash TEXT NOT NULL,
  as_path      JSONB NOT NULL,   -- [u32]
  hops         JSONB NOT NULL,   -- [{"ttl","addrs":[..],"asns":[..]}]
  first_seen   TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (agent_id, target_id, path_hash)
);

CREATE TABLE run_summaries (
  agent_id     UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  seq          BIGINT NOT NULL,
  target_id    UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  started_at   TIMESTAMPTZ NOT NULL,
  duration_ms  INTEGER NOT NULL,
  resolved_ip  TEXT NOT NULL,
  path_hash    TEXT NOT NULL,
  as_path_hash TEXT NOT NULL,
  dest_reached BOOLEAN NOT NULL,
  hop_count    INTEGER NOT NULL,
  loss_pct     REAL NOT NULL,
  rtt_avg_ms   REAL, rtt_best_ms REAL, rtt_worst_ms REAL, rtt_stdev_ms REAL,
  PRIMARY KEY (agent_id, seq)
);
CREATE INDEX run_summaries_series ON run_summaries (agent_id, target_id, started_at);
CREATE INDEX run_summaries_started_at ON run_summaries (started_at);
CREATE INDEX run_summaries_target_idx ON run_summaries (target_id);   -- migration 0002

CREATE TABLE route_changes (
  id         UUID NOT NULL,      -- change_id from the agent
  agent_id   UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  seq        BIGINT NOT NULL,
  target_id  UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  at         TIMESTAMPTZ NOT NULL,
  kind       TEXT NOT NULL,
  from_path  TEXT,
  to_path    TEXT,
  flapping   BOOLEAN NOT NULL,
  details    JSONB NOT NULL,
  PRIMARY KEY (agent_id, id),    -- migration 0002: ids are only unique per agent
  UNIQUE (agent_id, seq)
);
CREATE INDEX route_changes_target_idx ON route_changes (target_id);   -- migration 0002
CREATE INDEX route_changes_at ON route_changes (at DESC);
CREATE INDEX route_changes_agent_target ON route_changes (agent_id, target_id, at DESC);

CREATE TABLE audit_log (         -- migration 0006; triggers refuse UPDATE, TRUNCATE and DELETE within a year
  id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  actor_id   UUID,               -- NULL when nobody was signed in
  actor      TEXT NOT NULL,
  ip         TEXT,
  action     TEXT NOT NULL,
  subject_id UUID,
  subject    TEXT,
  details    JSONB NOT NULL
);

CREATE TABLE schema_compat (     -- migration 0004: one row
  singleton            BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
  min_server_migration BIGINT NOT NULL
);
```

**Rollback.** A server starts on a database with migrations it does not know only when its own newest migration is at least `schema_compat.min_server_migration`. Every migration from 0004 on starts with `-- older servers: safe` (additive: older servers can ignore it) or `-- older servers: refuse` and raises the minimum to its own number, for example when an older server would ignore new access rules. A unit test checks this. The web app shows change kinds it does not know with a neutral colour and a label made from the kind.

Protobuf zero values map to SQL: empty `path_hash` stays `''`; `rtt_*` of `0.0` with `dest_reached = false` and no replying hop is stored as NULL.

### Behaviour

* **Per-agent config.** An agent's targets are `enabled AND (all_agents OR assigned)`. Any change to targets, assignments or settings bumps `config_version` of affected agents (bumping all agents is acceptable) and pushes a `ConfigUpdate` to each connected agent. A full `ConfigUpdate` is always sent right after `Welcome`.
* **Outbox ingest.** One transaction per batch: insert rows with `ON CONFLICT DO NOTHING`; upsert `paths` (refined hops overwrite); skip events whose `target_id` no longer exists (never fail the batch for that); set `last_seq = GREATEST(last_seq, max seq in batch)`; commit; then `OutboxAck{up_to_seq}` and publish UI events.
* **Heartbeat.** Updates `last_seen_at`, `outbox_backlog`; online state is "has a live Session". The `agent_status` UI event is published only when online state or backlog changes materially, not on every heartbeat.
* **Ad-hoc sessions.** In-memory: `session_id -> {agent_id, latest update, broadcast sender}`. Max 2 concurrent per agent (`429`), rounds `1..=100`. Kept 5 minutes after `done`. When the agent has an enabled target with the same host, protocol and port, its id is sent as `flow_key` and the trace probes the same flow (not for TCP, classic UDP, or Dublin UDP over IPv6). Cancelled sessions send `AdhocCancel`.
* **Queries.** `QueryRequest` with a 10 s timeout. Offline agent -> `503 {"error":"agent_offline"}`; timeout -> `504`.
* **Storage sizing.** `run_summaries` is a single unpartitioned table. Measured at 38.9 M rows: about 355 B per row including indexes (heap about 150 B, indexes about 180 B, so the indexes are over half of the total). The measurement had three indexes (primary key, `run_summaries_series`, `run_summaries_started_at`). The `target_id` index from migration `0002` adds a little more. Rows per day = `agents * targets_per_agent * 86400 / interval_s`. For a fleet of 300 agents with 20 targets each at the 60 s default interval that is 8.64 M rows/day, about 3.1 GB/day, and about 276 GB at the 90-day default. A fleet of 300 agents with 50 targets each needs about 7.7 GB/day and about 690 GB. Small fleets are far cheaper: one agent with one target adds 1440 rows (about 0.5 MB) per day. Pick `MTR_RETENTION_DAYS` for your fleet. Partitioning and rollups are future work. Retention deletes run in batches (`DELETE ... WHERE ctid IN (SELECT ... LIMIT 50000)`), not one statement. Deleting one day of the 300-agent fleet (438 k rows in the test) took 0.2 to 0.5 s and wrote about 89 MB of WAL.
* **Ingest filtering.** Events whose `(agent_id, target_id)` is not an assignment of that agent (as computed by `targets::for_agent`) are skipped like events of unknown targets, so an agent cannot write data for targets it was not given. Free-text fields are length-capped (`target_id` 64, `path_hash`/`as_path_hash` 64, addresses 64, `details_json` 16 KiB, rejected-target reasons 256 chars, at most 1000 rejected targets); strings containing NUL are rejected with `InvalidArgument`; `seq` must be `> 0` and at most `i64::MAX / 2`. The gRPC `max_decoding_message_size` is 4 MiB. `route_changes` is keyed `(agent_id, id)`.
* **Audit log.** An entry is inserted in the same transaction as the change it describes, so neither exists without the other; a request that changes nothing leaves none. Recorded: sign-ins, failed sign-ins and password changes, password resets, users and tokens created or changed, agents enrolled, changed or deleted, targets created, changed or deleted. Not recorded: sign-outs, live MTRs, refused enrollments (server log only). Names are copied into the entry, so it stays readable after a deletion. An unknown username is never recorded, because it may be a password typed into the wrong field. Failed attempts share a budget of 100 rows plus one per second; past it they go to the server log only. After the commit the server writes the same entry to its log with target `audit` (`MTR_LOG_FORMAT=json` for one JSON object per line); a `RUST_LOG` that hides `info` for that target hides them. `mtr-server reset-password` writes no log, so its entry is only in the database. The triggers guard against mistakes and injected SQL, not against someone who owns the database: that needs a copy of the log lines on another host.
* **Retention.** At start and then hourly: delete `run_summaries` older than `MTR_RETENTION_DAYS`, expired sessions, enrollment tokens expired more than 30 days ago, and audit log entries older than a year. `route_changes` are kept and never pruned. They are small and form the history of the network.
* **Static UI.** `rust-embed` of `web/dist` (allowed to be missing; then `/` serves a short page saying the UI is not built). Unknown non-`/api` paths fall back to `index.html` (SPA routing). `index.html` is `Cache-Control: no-cache`; hashed assets are cached for a year.

## REST API (`/api/v1`, JSON, snake_case)

Errors: `{"error": "<code>", "message": "<human text>"}` with a fitting status (`400 invalid_input`, `401 unauthorized`, `403 forbidden`, `404 not_found`, `409 conflict`, `429 rate_limited`, `503 agent_offline`, `503 busy` / `503 unavailable` (heavy-query limiter or database pool timeout / I/O error; both carry a `Retry-After` header in seconds), `504 agent_timeout`, `500 internal`). `GET /healthz` returns `200` only when a trivial query on the REST pool succeeds, else `503`.
All endpoints except `POST /auth/login`, `GET /ca.pem` and `GET /healthz` need a session cookie. Non-GET requests need `x-mtr-client: web`.

**Roles.** Each role includes the ones before it. `viewer`: every GET below that is not marked otherwise, and the user's own `/auth/*` calls. `operator`: also create, change and delete targets, and start and cancel live MTRs. `admin`: also change and delete agents, and everything under `/enrollment-tokens`, `/users` and `/audit`. A call above the caller's role gets `403 forbidden`. The role is read from the database on every request, so a change applies to open sessions at once.

### Types

```ts
type Agent = {
  id: string; name: string; hostname: string; region: string;
  lat: number | null; lon: number | null; labels: Record<string, string>;
  status: "active" | "disabled"; online: boolean;
  version: string; os: string; arch: string;
  last_seen_at: string | null; last_ip: string | null; connected_since: string | null;
  cert_not_after: string;
  config_version: number; config_applied_version: number;
  rejected_targets: { target_id: string; reason: string }[];
  outbox_backlog: number; target_count: number; created_at: string;
};
type AgentPatch = Partial<{ name: string; region: string; lat: number | null; lon: number | null;
  labels: Record<string, string>; status: "active" | "disabled" }>;

type EnrollmentToken = { id: string; name: string; created_at: string; expires_at: string;
  max_uses: number; uses: number; revoked: boolean };

type Protocol = "icmp" | "udp" | "tcp";
type Multipath = "classic" | "paris" | "dublin";
type AddressFamily = "any" | "ipv4" | "ipv6";

type Target = { id: string; name: string; host: string; protocol: Protocol; port: number | null;
  interval_s: number; rounds: number; max_ttl: number; multipath: Multipath; address_family: AddressFamily;
  all_agents: boolean; agent_ids: string[]; enabled: boolean; created_at: string; updated_at: string };
// TargetInput: Target without id/created_at/updated_at. Defaults: protocol "icmp", port null,
// interval_s 60, rounds 10, max_ttl 30, multipath "paris", address_family "any",
// all_agents true, agent_ids [], enabled true. name defaults to host.

type ChangeKind = "ip_path" | "as_path" | "rtt_degradation" | "rtt_recovery" | "unreachable" | "reachable";
type RouteChange = { id: string; agent_id: string; agent_name: string; target_id: string; target_name: string;
  at: string; kind: ChangeKind; from_path_hash: string | null; to_path_hash: string | null;
  flapping: boolean; details: Record<string, unknown> };

type RunSummary = { agent_id: string; target_id: string; started_at: string; duration_ms: number; resolved_ip: string;
  path_hash: string; as_path_hash: string; dest_reached: boolean; hop_count: number; loss_pct: number;
  rtt_avg_ms: number | null; rtt_best_ms: number | null; rtt_worst_ms: number | null; rtt_stdev_ms: number | null };

type HopAddr = { ip: string; hostname: string | null; asn: number | null; replies: number };
type HopStat = { ttl: number; addrs: HopAddr[]; sent: number; recv: number; loss_pct: number;
  last_ms: number | null; best_ms: number | null; avg_ms: number | null; worst_ms: number | null; stdev_ms: number | null };

type PathInfo = { path_hash: string; as_path_hash: string; as_path: number[];
  hops: { ttl: number; addrs: string[]; asns: (number | null)[] }[];
  first_seen_at: string; last_seen_at: string | null; run_count: number };

type SeriesPoint = { t: string; rtt_avg_ms: number | null; rtt_best_ms: number | null; rtt_worst_ms: number | null;
  loss_pct: number; dest_reached: boolean; path_hash: string;
  /** present on bucketed points only: runs in the bucket and how many reached the destination */
  run_count?: number; reached_count?: number };

type AdhocUpdate = { session_id: string; agent_id: string; round: number; total_rounds: number;
  resolved_ip: string | null; hops: HopStat[]; done: boolean; error: string | null };
```

### Endpoints

| Method + path | Body / query | Response |
|---|---|---|
| `POST /auth/login` | `{username, password}` | `200 {id, username, role}` + cookie; `401 invalid_credentials` (also for a disabled user) |
| `POST /auth/logout` | | `204` |
| `GET /auth/me` | | `200 {id, username, role}` or `401` |
| `POST /auth/password` | `{current_password, new_password}` (12..=256 characters) | `204` + new cookie; ends all other sessions of the user. `403 forbidden` when the current password is wrong; counts against the login limit |
| `GET /users` | | `User[]` (by name): `{id, username, role, disabled, created_at}` |
| `POST /users` | `{username, role}` (1..=64 of letters, digits, `.`, `_`, `-`, `@`) | `201 {user, password}`; the generated password is returned once. `409 conflict` when the name is taken, ignoring case |
| `PATCH /users/{id}` | `{role?, disabled?}` | `User`. Disabling ends all of the user's sessions. `409 conflict` when no active admin would be left |
| `POST /users/{id}/password` | | `{password}`, generated and returned once; ends the user's sessions. `400` for one's own account |
| `GET /audit` | `?q=&action=&since=&until=&cursor=&limit=` (`limit` 1..=500, default 100; `q` is part of the actor or subject name, ignoring case) | `{entries: [{id, at, actor_id, actor, ip, action, subject_id, subject, details}], next_cursor}`, newest first. Pass `next_cursor` as `cursor` for older entries; it is `null` on the last page. An update has `details.changes`: `{field: [old, new]}` |
| `GET /settings` | | `{version, public_url, grpc_public_url, ca_sha256, allow_private_targets, retention_days, agent_retention_days}` |
| `GET /overview` | | `{agents_total, agents_online, targets_total, targets_enabled, route_changes_24h, flapping_24h, agents_disabled, recent_changes: RouteChange[] /* 10 */}`. `flapping_24h` counts distinct `(agent_id, target_id)` pairs with a flapping change in the last 24 h; `agents_disabled` counts agents with `status = 'disabled'` |
| `GET /agents` | | `Agent[]` (by name) |
| `GET /agents/{id}` | | `Agent` |
| `PATCH /agents/{id}` | `AgentPatch` | `Agent`. Disabling closes the live Session. |
| `DELETE /agents/{id}` | | `204`. Closes the Session; cascades data. |
| `GET /enrollment-tokens` | | `EnrollmentToken[]` (newest first) |
| `POST /enrollment-tokens` | `{name, ttl_hours?: 1..720 = 24, max_uses?: 1..1000 = 1}` | `201 {token: EnrollmentToken, secret, join_command}` |
| `DELETE /enrollment-tokens/{id}` | | `204` (revoke) |
| `GET /targets` | | `Target[]` (by name) |
| `POST /targets` | `TargetInput` | `201 Target`. Validated with `mtr_core::safety`. `409 conflict` (`target_limit`) when the create (or a `PUT` changing assignment) would give any agent more than 500 enabled targets (`MAX_TARGETS_PER_AGENT`); the message names the agent. |
| `GET /targets/{id}` | | `Target` |
| `PUT /targets/{id}` | `TargetInput` | `Target` |
| `DELETE /targets/{id}` | | `204` |
| `GET /route-changes` | `agent_id?, target_id?, kind?, since?, until?, limit? (200, max 1000)` | `RouteChange[]` (newest first) |
| `GET /series` | `agent_id, target_id, since?, until?, max_points? (500, max 5000)` | `{points: SeriesPoint[], bucket_s: number \| null}`; buckets with `date_bin` when there are more rows than `max_points` (path_hash = latest in bucket). Default window: last 24 h; the window is capped at 30 days (larger spans are clamped by moving `since` forward). In bucketed points the `rtt_*` aggregates are computed only over runs with `dest_reached = true` (null when the bucket has none), `loss_pct` is the mean over all runs of the bucket with unreached runs counting as 100, `dest_reached` is true iff `reached_count > 0`, and `run_count`/`reached_count` are set. Raw (unbucketed) points have `run_count`/`reached_count` absent. |
| `GET /paths` | `agent_id, target_id, since? (default 7 d), limit? (200, max 1000)` | `PathInfo[]` (newest first by `last_seen_at`); only paths seen within the window, per-path stats computed within that window; results cached for up to 10 s |
| `GET /agents/{id}/runs` | `target_id, since?, until?, limit? (50, max 500), include_hops? (true)` | `{runs: {summary: RunSummary, hops: HopStat[]}[]}` via `QueryRequest`; `503`/`504` |
| `POST /mtr` | `{agent_ids: string[], host, protocol?, port?, rounds? (10), max_ttl? (30), multipath? ("paris"), address_family? ("any")}` | `201 {sessions: {agent_id, session_id: string \| null, error: string \| null}[]}` |
| `GET /mtr/{session_id}/events` | | SSE, see below |
| `DELETE /mtr/{session_id}` | | `204` |
| `GET /events` | | SSE, see below |
| `GET /ca.pem` | | CA certificate PEM (`application/x-pem-file`), public |
| `GET /healthz` | | `200 ok` (outside `/api/v1` too: `/healthz`) |

`since`/`until` are RFC 3339 strings.

### Server-sent events

`GET /api/v1/events` (fleet stream). Keep-alive comment every 15 s.

| `event:` | `data:` |
|---|---|
| `agent_status` | `{agent_id, online, last_seen_at, version, outbox_backlog}` |
| `route_change` | `RouteChange` |
| `run_summary` | `RunSummary` |
| `config_changed` | `{reason}` (targets or agents changed; UIs refetch them. `resync` = events were dropped; UIs refetch everything) |

`GET /api/v1/mtr/{session_id}/events`: `event: update`, `data: AdhocUpdate`. The latest update is sent immediately on subscribe. The stream ends after the update with `done = true`.

## Web UI (`web/`)

React 19 + Vite + TypeScript (strict). Libraries: `react-router` (v8, data-less SPA routing), `@tanstack/react-query`, `@xyflow/react` (hop graphs), `maplibre-gl` (agent map, style `https://demotiles.maplibre.org/style.json`, no API key), `uplot` (latency/loss charts), Tailwind CSS v4 via `@tailwindcss/vite`. No heavy UI kit.

* `vite.config.ts` proxies `/api` and `/healthz` to `http://localhost:8080` in dev; `npm run build` writes `web/dist`.
* API client: `fetch` with `credentials: "same-origin"`, header `x-mtr-client: web` on non-GET, JSON errors surfaced as toasts. 401 anywhere -> redirect to `/login`.
* Live data: one `EventSource('/api/v1/events')` shared app-wide; events update or invalidate react-query caches.

Pages:

| Route | Content |
|---|---|
| `/login` | Username/password. |
| `/` | Overview: KPI tiles, world map of agents (online/offline markers), live feed of route changes. |
| `/agents` | Table: status dot, name, region, version, last seen, targets, backlog, config applied. "Add agent" opens a dialog that creates an enrollment token and shows the join command with a copy button and systemd instructions. |
| `/agents/:id` | Edit name/region/lat/lon/labels, enable/disable, delete; assigned targets with per-target last RTT/loss; "Run MTR" shortcut. |
| `/targets` | Table + create/edit form (host, protocol, port, interval, rounds, max TTL, multipath, family, all agents or picked agents, enabled). |
| `/targets/:id` | Matrix of agents x this target: last RTT, loss, current path hash, changes in 24 h. Click -> path view. |
| `/paths/:agentId/:targetId` | The main analysis view: uPlot latency chart (avg line, best/worst band, loss on a second axis) with vertical markers at route changes; RIPE-Atlas-style change timeline (colour-coded kinds: hop change, AS change, RTT, reachability; flapping badge; sequential mode with prev/next); hop graph (React Flow, columns = TTL, nodes = addresses with ASN, from-path vs to-path highlighted for the selected change); hop table of a selected run fetched on demand from the agent. |
| `/mtr` | Live MTR: pick agents (multi), host, protocol, rounds; one streaming mtr-style table per agent (Host, ASN, Loss%, Snt, Last, Avg, Best, Wrst, StDev). |
| `/changes` | Fleet-wide route changes with filters (agent, target, kind, time range). |

Light and dark themes (prefers-color-scheme + toggle). Usable at 1280 px and down to 390 px wide.

## Dev workflow

```
docker compose -f deploy/docker-compose.yml up -d          # Postgres on localhost:5433 (mtr/mtr)
cargo run -p mtr-server                                     # :8080 UI/API, :8443 agents
(cd web && npm install && npm run dev)                      # :5173 with /api proxy
cargo run -p mtr-agent -- enroll ...                        # command from the UI
cargo run -p mtr-agent -- run --privilege-mode unprivileged --allow-private-targets
scripts/e2e.sh                                              # full local end-to-end check
```
