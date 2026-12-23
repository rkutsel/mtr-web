//! SQLite schema and migrations.

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

/// Ordered migrations. Migration `i` brings the schema to version `i + 1`.
pub const MIGRATIONS: &[&str] = &[
    // Version 1: initial schema.
    "
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

    CREATE TABLE targets (
      id         TEXT PRIMARY KEY,
      spec_json  TEXT NOT NULL,
      updated_at INTEGER NOT NULL
    );

    CREATE TABLE paths (
      target_id    TEXT NOT NULL,
      path_hash    TEXT NOT NULL,
      as_path_hash TEXT NOT NULL,
      as_path_json TEXT NOT NULL,
      hops_json    TEXT NOT NULL,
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
      addrs_json TEXT NOT NULL,
      sent INTEGER NOT NULL, recv INTEGER NOT NULL, loss_pct REAL NOT NULL,
      last_ms REAL, best_ms REAL, avg_ms REAL, worst_ms REAL, stdev_ms REAL,
      PRIMARY KEY (run_id, ttl)
    );

    CREATE TABLE route_changes (
      id           TEXT PRIMARY KEY,
      target_id    TEXT NOT NULL,
      at           INTEGER NOT NULL,
      kind         TEXT NOT NULL,
      from_path    TEXT,
      to_path      TEXT,
      flapping     INTEGER NOT NULL,
      details_json TEXT NOT NULL
    );
    CREATE INDEX route_changes_target_time ON route_changes (target_id, at);

    CREATE TABLE detector_state (
      target_id  TEXT PRIMARY KEY,
      state_json TEXT NOT NULL,
      updated_at INTEGER NOT NULL
    );

    CREATE TABLE outbox (
      seq        INTEGER PRIMARY KEY,
      created_at INTEGER NOT NULL,
      kind       TEXT NOT NULL,
      payload    BLOB NOT NULL
    );

    CREATE TABLE asn_cache (
      ip         TEXT PRIMARY KEY,
      asn        INTEGER,
      as_name    TEXT,
      fetched_at INTEGER NOT NULL
    );
    ",
];

/// Schema version this binary understands.
pub fn latest_version() -> u32 {
    MIGRATIONS.len() as u32
}

/// Applies pragmas and migrations, then seeds the meta keys.
///
/// # Errors
/// Fails when the database is unusable or newer than this binary.
pub fn init(conn: &mut Connection, now_ms: i64) -> Result<()> {
    // `journal_mode` returns a row, so it cannot go through `execute_batch`
    // on every SQLite build; query it instead.
    let _mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
        .context("enabling WAL")?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
    )
    .context("setting pragmas")?;

    let has_meta: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
            [],
            |r| r.get(0),
        )
        .context("probing for meta table")?;
    let current: u32 = if has_meta {
        conn.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
    } else {
        0
    };
    if current > latest_version() {
        anyhow::bail!(
            "database schema version {current} is newer than this agent supports ({})",
            latest_version()
        );
    }
    for (idx, sql) in MIGRATIONS.iter().enumerate() {
        let version = idx as u32 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("applying migration {version}"))?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![version.to_string()],
        )?;
        tx.commit()?;
    }
    // Idempotent seeding: next_seq starts at the wall clock of first creation
    // so a wiped database never reuses sequence numbers.
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES ('next_seq', ?1)",
        params![now_ms.max(1).to_string()],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES ('config_version', '0')",
        [],
    )?;
    Ok(())
}
