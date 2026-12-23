//! Telemetry written by agents (run summaries, paths, route changes) and the
//! read queries behind the charts.

use chrono::{DateTime, Utc};
use mtr_proto::v1 as pb;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::types::{PathInfoJson, RouteChangeJson, RunSummaryJson, SeriesPointJson};

// ---------------------------------------------------------------------------
// Ingest (all functions run inside the batch transaction)
// ---------------------------------------------------------------------------

/// Stores a run summary; returns `false` when the `(agent, seq)` was already
/// stored (redelivery).
pub async fn insert_run_summary(
    tx: &mut Transaction<'_, Postgres>,
    seq: i64,
    s: &RunSummaryJson,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO run_summaries
            (agent_id, seq, target_id, started_at, duration_ms, resolved_ip, path_hash,
             as_path_hash, dest_reached, hop_count, loss_pct,
             rtt_avg_ms, rtt_best_ms, rtt_worst_ms, rtt_stdev_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT DO NOTHING",
    )
    .bind(s.agent_id)
    .bind(seq)
    .bind(s.target_id)
    .bind(s.started_at)
    .bind(i32::try_from(s.duration_ms).unwrap_or(i32::MAX))
    .bind(&s.resolved_ip)
    .bind(&s.path_hash)
    .bind(&s.as_path_hash)
    .bind(s.dest_reached)
    .bind(i32::try_from(s.hop_count).unwrap_or(i32::MAX))
    .bind(s.loss_pct)
    .bind(s.rtt_avg_ms)
    .bind(s.rtt_best_ms)
    .bind(s.rtt_worst_ms)
    .bind(s.rtt_stdev_ms)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// JSON stored in `paths.hops`: `[{ttl, addrs, asns}]`, ASN `0` stored as
/// `null`.
pub fn hops_json(hops: &[pb::PathHop]) -> serde_json::Value {
    let hops: Vec<_> = hops
        .iter()
        .map(|h| {
            let asns: Vec<serde_json::Value> = (0..h.addrs.len())
                .map(|i| match h.asns.get(i) {
                    Some(&asn) if asn != 0 => json!(asn),
                    _ => serde_json::Value::Null,
                })
                .collect();
            json!({ "ttl": h.ttl, "addrs": h.addrs, "asns": asns })
        })
        .collect();
    serde_json::Value::Array(hops)
}

/// Inserts or refines a path. A refined observation (e.g. with ASNs filled
/// in) overwrites the stored hops; `first_seen` keeps the earliest value.
pub async fn upsert_path(
    tx: &mut Transaction<'_, Postgres>,
    agent_id: Uuid,
    target_id: Uuid,
    p: &pb::PathObserved,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO paths (agent_id, target_id, path_hash, as_path_hash, as_path, hops, first_seen)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (agent_id, target_id, path_hash) DO UPDATE SET
            as_path_hash = EXCLUDED.as_path_hash,
            as_path = EXCLUDED.as_path,
            hops = EXCLUDED.hops,
            first_seen = LEAST(paths.first_seen, EXCLUDED.first_seen)",
    )
    .bind(agent_id)
    .bind(target_id)
    .bind(&p.path_hash)
    .bind(&p.as_path_hash)
    .bind(json!(p.as_path))
    .bind(hops_json(&p.hops))
    .bind(super::ms_to_ts(p.first_seen_at_ms))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A route change ready to be stored.
#[derive(Debug)]
pub struct NewRouteChange {
    /// Id chosen by the agent.
    pub id: Uuid,
    /// Outbox sequence number.
    pub seq: i64,
    /// Target.
    pub target_id: Uuid,
    /// When it happened.
    pub at: DateTime<Utc>,
    /// Kind string.
    pub kind: &'static str,
    /// Previous path (`None` when empty).
    pub from_path: Option<String>,
    /// New path (`None` when empty).
    pub to_path: Option<String>,
    /// Flapping flag.
    pub flapping: bool,
    /// Details object.
    pub details: serde_json::Value,
}

/// Stores a route change; returns `false` for a redelivery.
pub async fn insert_route_change(
    tx: &mut Transaction<'_, Postgres>,
    agent_id: Uuid,
    c: &NewRouteChange,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO route_changes
            (id, agent_id, seq, target_id, at, kind, from_path, to_path, flapping, details)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (agent_id, id) DO NOTHING",
    )
    .bind(c.id)
    .bind(agent_id)
    .bind(c.seq)
    .bind(c.target_id)
    .bind(c.at)
    .bind(c.kind)
    .bind(&c.from_path)
    .bind(&c.to_path)
    .bind(c.flapping)
    .bind(&c.details)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Advances the agent's `last_seq` (never backwards) and touches `last_seen_at`.
pub async fn advance_last_seq(
    tx: &mut Transaction<'_, Postgres>,
    agent_id: Uuid,
    seq: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agents SET last_seq = GREATEST(last_seq, $2), last_seen_at = now() WHERE id = $1",
    )
    .bind(agent_id)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Which of `ids` are known targets.
pub async fn existing_targets(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM targets WHERE id = ANY($1)")
        .bind(ids)
        .fetch_all(pool)
        .await
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

const ROUTE_CHANGE_SELECT: &str = "
SELECT rc.id, rc.agent_id, a.name AS agent_name, rc.target_id, t.name AS target_name,
       rc.at, rc.kind, rc.from_path AS from_path_hash, rc.to_path AS to_path_hash,
       rc.flapping, rc.details
  FROM route_changes rc
  JOIN agents a ON a.id = rc.agent_id
  JOIN targets t ON t.id = rc.target_id";

/// Filters of `GET /route-changes`.
#[derive(Debug, Default)]
pub struct RouteChangeFilter {
    /// Only this agent.
    pub agent_id: Option<Uuid>,
    /// Only this target.
    pub target_id: Option<Uuid>,
    /// Only this kind.
    pub kind: Option<String>,
    /// Lower bound (inclusive).
    pub since: Option<DateTime<Utc>>,
    /// Upper bound (exclusive).
    pub until: Option<DateTime<Utc>>,
    /// Maximum rows.
    pub limit: i64,
}

/// Route changes, newest first.
pub async fn list_route_changes(
    pool: &PgPool,
    f: &RouteChangeFilter,
) -> Result<Vec<RouteChangeJson>, sqlx::Error> {
    sqlx::query_as(super::sql!(
        "{ROUTE_CHANGE_SELECT}
         WHERE ($1::uuid IS NULL OR rc.agent_id = $1)
           AND ($2::uuid IS NULL OR rc.target_id = $2)
           AND ($3::text IS NULL OR rc.kind = $3)
           AND ($4::timestamptz IS NULL OR rc.at >= $4)
           AND ($5::timestamptz IS NULL OR rc.at < $5)
         ORDER BY rc.at DESC, rc.id
         LIMIT $6"
    ))
    .bind(f.agent_id)
    .bind(f.target_id)
    .bind(f.kind.as_deref())
    .bind(f.since)
    .bind(f.until)
    .bind(f.limit)
    .fetch_all(pool)
    .await
}

/// Route changes of one agent by id (used to publish freshly ingested ones).
/// Ids are only unique per agent, hence the agent filter.
pub async fn route_changes_by_ids(
    pool: &PgPool,
    agent_id: Uuid,
    ids: &[Uuid],
) -> Result<Vec<RouteChangeJson>, sqlx::Error> {
    sqlx::query_as(super::sql!(
        "{ROUTE_CHANGE_SELECT} WHERE rc.agent_id = $1 AND rc.id = ANY($2) ORDER BY rc.at, rc.id"
    ))
    .bind(agent_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// `(route_changes_24h, flapping_24h)`; the second number counts distinct
/// `(agent, target)` pairs that flapped, not individual changes.
pub async fn change_counts_24h(pool: &PgPool) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*), count(DISTINCT (agent_id, target_id)) FILTER (WHERE flapping)
           FROM route_changes
          WHERE at >= now() - interval '24 hours'",
    )
    .fetch_one(pool)
    .await
}

/// Raw points of a window, oldest first, at most `limit` rows. Asking for
/// `max_points + 1` tells in one bounded query whether the window fits.
pub async fn series_raw(
    pool: &PgPool,
    agent_id: Uuid,
    target_id: Uuid,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<SeriesPointJson>, sqlx::Error> {
    sqlx::query_as(
        "SELECT started_at AS t, rtt_avg_ms, rtt_best_ms, rtt_worst_ms, loss_pct,
                dest_reached, path_hash
           FROM run_summaries
          WHERE agent_id = $1 AND target_id = $2 AND started_at >= $3 AND started_at < $4
          ORDER BY started_at
          LIMIT $5",
    )
    .bind(agent_id)
    .bind(target_id)
    .bind(since)
    .bind(until)
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[derive(sqlx::FromRow)]
struct BucketRow {
    t: DateTime<Utc>,
    rtt_avg_ms: Option<f32>,
    rtt_best_ms: Option<f32>,
    rtt_worst_ms: Option<f32>,
    loss_pct: f32,
    dest_reached: bool,
    path_hash: String,
    run_count: i64,
    reached_count: i64,
}

impl From<BucketRow> for SeriesPointJson {
    fn from(r: BucketRow) -> Self {
        Self {
            t: r.t,
            rtt_avg_ms: r.rtt_avg_ms,
            rtt_best_ms: r.rtt_best_ms,
            rtt_worst_ms: r.rtt_worst_ms,
            loss_pct: r.loss_pct,
            dest_reached: r.dest_reached,
            path_hash: r.path_hash,
            run_count: Some(u32::try_from(r.run_count).unwrap_or(u32::MAX)),
            reached_count: Some(u32::try_from(r.reached_count).unwrap_or(u32::MAX)),
        }
    }
}

/// Points aggregated into `stride_s` wide buckets aligned to `since`.
///
/// RTTs only average runs that reached the destination (`NULL` when none
/// did); loss counts an unreached run as 100 %; a bucket counts as reached
/// when any run in it did. `run_count` / `reached_count` tell how many runs
/// stand behind the numbers. The path is that of the bucket's latest run.
/// Runs in a transaction with JIT off and a bigger `work_mem` so that a wide
/// aggregation stays predictable.
pub async fn series_bucketed(
    pool: &PgPool,
    agent_id: Uuid,
    target_id: Uuid,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    stride_s: u32,
) -> Result<Vec<SeriesPointJson>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    sqlx::query("SET LOCAL work_mem = '16MB'")
        .execute(&mut *tx)
        .await?;
    let rows: Vec<BucketRow> = sqlx::query_as(
        "SELECT date_bin(make_interval(secs => $5), started_at, $3) AS t,
                (avg(rtt_avg_ms) FILTER (WHERE dest_reached))::real AS rtt_avg_ms,
                min(rtt_best_ms) FILTER (WHERE dest_reached) AS rtt_best_ms,
                max(rtt_worst_ms) FILTER (WHERE dest_reached) AS rtt_worst_ms,
                avg(CASE WHEN dest_reached THEN loss_pct ELSE 100 END)::real AS loss_pct,
                (count(*) FILTER (WHERE dest_reached)) > 0 AS dest_reached,
                (array_agg(path_hash ORDER BY started_at DESC))[1] AS path_hash,
                count(*) AS run_count,
                count(*) FILTER (WHERE dest_reached) AS reached_count
           FROM run_summaries
          WHERE agent_id = $1 AND target_id = $2 AND started_at >= $3 AND started_at < $4
          GROUP BY 1
          ORDER BY 1",
    )
    .bind(agent_id)
    .bind(target_id)
    .bind(since)
    .bind(until)
    .bind(f64::from(stride_s))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// Paths of an (agent, target) pair seen since a point in time. Statistics
/// are computed only over the runs in that window, which the
/// `(agent_id, target_id, started_at)` index serves without touching older
/// rows. Public so that tests can `EXPLAIN` it.
pub const PATHS_SQL: &str = "
WITH usage AS (
    SELECT path_hash, max(started_at) AS last_seen, count(*) AS runs
      FROM run_summaries
     WHERE agent_id = $1 AND target_id = $2 AND started_at >= $3
     GROUP BY path_hash
     ORDER BY max(started_at) DESC, path_hash
     LIMIT $4)
SELECT p.path_hash, p.as_path_hash, p.as_path, p.hops, p.first_seen,
       u.last_seen, u.runs
  FROM usage u
  JOIN paths p ON p.agent_id = $1 AND p.target_id = $2 AND p.path_hash = u.path_hash
 ORDER BY u.last_seen DESC, p.path_hash";

#[derive(sqlx::FromRow)]
struct PathRow {
    path_hash: String,
    as_path_hash: String,
    as_path: serde_json::Value,
    hops: serde_json::Value,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    runs: i64,
}

/// Distinct paths of an (agent, target) pair with a run since `since`,
/// newest first, at most `limit`.
pub async fn paths(
    pool: &PgPool,
    agent_id: Uuid,
    target_id: Uuid,
    since: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<PathInfoJson>, sqlx::Error> {
    let rows: Vec<PathRow> = sqlx::query_as(PATHS_SQL)
        .bind(agent_id)
        .bind(target_id)
        .bind(since)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| PathInfoJson {
            path_hash: r.path_hash,
            as_path_hash: r.as_path_hash,
            as_path: r.as_path,
            hops: r.hops,
            first_seen_at: r.first_seen,
            last_seen_at: Some(r.last_seen),
            run_count: r.runs,
        })
        .collect())
}

/// Rows removed per retention statement.
const RETENTION_BATCH: i64 = 50_000;

/// Deletes run summaries older than `days` in batches of 50 000 rows (each
/// its own statement, so no giant transaction); returns how many.
pub async fn delete_runs_older_than(pool: &PgPool, days: u32) -> Result<u64, sqlx::Error> {
    let days = i32::try_from(days).unwrap_or(i32::MAX);
    let mut total = 0u64;
    loop {
        let done = sqlx::query(
            "DELETE FROM run_summaries WHERE ctid IN
                (SELECT ctid FROM run_summaries
                  WHERE started_at < now() - make_interval(days => $1) LIMIT $2)",
        )
        .bind(days)
        .bind(RETENTION_BATCH)
        .execute(pool)
        .await?
        .rows_affected();
        total += done;
        if done < u64::try_from(RETENTION_BATCH).unwrap_or(u64::MAX) {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hops_json_maps_unknown_asn_to_null_and_pads() {
        let hops = vec![
            pb::PathHop {
                ttl: 1,
                addrs: vec!["192.0.2.1".into(), "192.0.2.2".into()],
                asns: vec![64500, 0],
            },
            pb::PathHop {
                ttl: 2,
                addrs: vec![],
                asns: vec![],
            },
            pb::PathHop {
                ttl: 3,
                addrs: vec!["198.51.100.1".into()],
                asns: vec![],
            },
        ];
        let v = hops_json(&hops);
        assert_eq!(v[0]["asns"], json!([64500, null]));
        assert_eq!(v[1]["addrs"], json!([]));
        assert_eq!(v[2]["asns"], json!([null]));
        assert_eq!(v[0]["ttl"], 1);
    }
}
