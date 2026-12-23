-- mtr-server initial schema (see docs/ARCHITECTURE.md, "Postgres schema").

CREATE TABLE users (
  id            UUID PRIMARY KEY,
  username      TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
  token_hash BYTEA PRIMARY KEY,
  user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX sessions_expires_at ON sessions (expires_at);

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
  last_seen_at           TIMESTAMPTZ,
  last_ip                TEXT,
  connected_since        TIMESTAMPTZ,     -- NULL when offline
  config_version         BIGINT NOT NULL DEFAULT 1,
  config_applied_version BIGINT NOT NULL DEFAULT 0,
  rejected_targets       JSONB NOT NULL DEFAULT '[]',
  outbox_backlog         BIGINT NOT NULL DEFAULT 0,
  last_seq               BIGINT NOT NULL DEFAULT 0,
  created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT agents_status_check CHECK (status IN ('active', 'disabled'))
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
CREATE INDEX target_assignments_agent ON target_assignments (agent_id);

CREATE TABLE paths (
  agent_id     UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  target_id    UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  path_hash    TEXT NOT NULL,
  as_path_hash TEXT NOT NULL,
  as_path      JSONB NOT NULL,   -- [u32]
  hops         JSONB NOT NULL,   -- [{"ttl","addrs":[..],"asns":[..]}] (asn 0 stored as null)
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

CREATE TABLE route_changes (
  id         UUID PRIMARY KEY,   -- change_id from the agent
  agent_id   UUID NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  seq        BIGINT NOT NULL,
  target_id  UUID NOT NULL REFERENCES targets(id) ON DELETE CASCADE,
  at         TIMESTAMPTZ NOT NULL,
  kind       TEXT NOT NULL,
  from_path  TEXT,
  to_path    TEXT,
  flapping   BOOLEAN NOT NULL,
  details    JSONB NOT NULL,
  UNIQUE (agent_id, seq)
);
CREATE INDEX route_changes_at ON route_changes (at DESC);
CREATE INDEX route_changes_agent_target ON route_changes (agent_id, target_id, at DESC);
