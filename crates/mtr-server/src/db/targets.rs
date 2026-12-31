//! Targets and their agent assignments.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::api::types::TargetJson;

const TARGET_SELECT: &str = "
SELECT t.id, t.name, t.host, t.protocol, t.port, t.interval_s, t.rounds, t.max_ttl,
       t.multipath, t.address_family, t.all_agents, t.enabled, t.created_at, t.updated_at,
       ARRAY(SELECT ta.agent_id FROM target_assignments ta
              WHERE ta.target_id = t.id ORDER BY ta.agent_id) AS agent_ids
  FROM targets t";

/// A target row with its assignments.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TargetRow {
    /// Target id.
    pub id: Uuid,
    /// Display name.
    pub name: String,
    /// Host or IP literal.
    pub host: String,
    /// `icmp`, `udp`, `tcp`.
    pub protocol: String,
    /// Port, if any.
    pub port: Option<i32>,
    /// Seconds between runs.
    pub interval_s: i32,
    /// Rounds per run.
    pub rounds: i32,
    /// Maximum TTL.
    pub max_ttl: i32,
    /// `classic`, `paris`, `dublin`.
    pub multipath: String,
    /// `any`, `ipv4`, `ipv6`.
    pub address_family: String,
    /// Runs on every agent.
    pub all_agents: bool,
    /// Whether it is active.
    pub enabled: bool,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last change.
    pub updated_at: DateTime<Utc>,
    /// Explicitly assigned agents.
    pub agent_ids: Vec<Uuid>,
}

impl From<TargetRow> for TargetJson {
    fn from(t: TargetRow) -> Self {
        Self {
            id: t.id,
            name: t.name,
            host: t.host,
            protocol: t.protocol,
            port: t.port.and_then(|p| u16::try_from(p).ok()),
            interval_s: u32::try_from(t.interval_s).unwrap_or_default(),
            rounds: u32::try_from(t.rounds).unwrap_or_default(),
            max_ttl: u32::try_from(t.max_ttl).unwrap_or_default(),
            multipath: t.multipath,
            address_family: t.address_family,
            all_agents: t.all_agents,
            agent_ids: t.agent_ids,
            enabled: t.enabled,
            created_at: t.created_at,
            updated_at: t.updated_at,
        }
    }
}

/// Validated values for an insert or replace.
#[derive(Debug)]
pub struct TargetValues {
    /// Display name.
    pub name: String,
    /// Host or IP literal.
    pub host: String,
    /// Protocol.
    pub protocol: String,
    /// Port.
    pub port: Option<i32>,
    /// Interval.
    pub interval_s: i32,
    /// Rounds.
    pub rounds: i32,
    /// Max TTL.
    pub max_ttl: i32,
    /// Multipath strategy.
    pub multipath: String,
    /// Address family.
    pub address_family: String,
    /// Runs everywhere.
    pub all_agents: bool,
    /// Active.
    pub enabled: bool,
    /// Assigned agents.
    pub agent_ids: Vec<Uuid>,
}

/// All targets by name.
pub async fn list(pool: &PgPool) -> Result<Vec<TargetRow>, sqlx::Error> {
    sqlx::query_as(super::sql!("{TARGET_SELECT} ORDER BY t.name, t.id"))
        .fetch_all(pool)
        .await
}

/// One target.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<TargetRow>, sqlx::Error> {
    sqlx::query_as(super::sql!("{TARGET_SELECT} WHERE t.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Reads a target and locks its row until the transaction ends.
pub async fn lock(conn: &mut PgConnection, id: Uuid) -> Result<Option<TargetRow>, sqlx::Error> {
    sqlx::query_as(super::sql!(
        "{TARGET_SELECT} WHERE t.id = $1 FOR UPDATE OF t"
    ))
    .bind(id)
    .fetch_optional(conn)
    .await
}

/// Targets an agent must run: `enabled AND (all_agents OR assigned)`.
pub async fn for_agent(
    pool: &PgPool,
    agent_id: Uuid,
    limit: i64,
) -> Result<Vec<TargetRow>, sqlx::Error> {
    sqlx::query_as(super::sql!(
        "{TARGET_SELECT}
         WHERE t.enabled AND (t.all_agents OR EXISTS (
               SELECT 1 FROM target_assignments ta
                WHERE ta.target_id = t.id AND ta.agent_id = $1))
         ORDER BY t.created_at, t.id LIMIT $2"
    ))
    .bind(agent_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// The enabled target of an agent that probes `host` the same way, if any.
/// Several can match; one with the same multipath strategy and address family
/// is preferred, then the oldest.
pub async fn matching(
    pool: &PgPool,
    agent_id: Uuid,
    host: &str,
    protocol: &str,
    port: Option<i32>,
    multipath: &str,
    address_family: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT t.id FROM targets t
          WHERE t.enabled AND lower(t.host) = lower($2) AND t.protocol = $3
            AND t.port IS NOT DISTINCT FROM $4
            AND (t.all_agents OR EXISTS (
                SELECT 1 FROM target_assignments ta
                 WHERE ta.target_id = t.id AND ta.agent_id = $1))
          ORDER BY (t.multipath = $5) DESC, (t.address_family = $6) DESC, t.created_at, t.id
          LIMIT 1",
    )
    .bind(agent_id)
    .bind(host)
    .bind(protocol)
    .bind(port)
    .bind(multipath)
    .bind(address_family)
    .fetch_optional(pool)
    .await
}

async fn set_assignments(
    conn: &mut PgConnection,
    target_id: Uuid,
    agent_ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM target_assignments WHERE target_id = $1")
        .bind(target_id)
        .execute(&mut *conn)
        .await?;
    if !agent_ids.is_empty() {
        sqlx::query(
            "INSERT INTO target_assignments (target_id, agent_id)
             SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING",
        )
        .bind(target_id)
        .bind(agent_ids)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Creates a target. `conn` must be in a transaction.
pub async fn insert(
    conn: &mut PgConnection,
    id: Uuid,
    v: &TargetValues,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO targets (id, name, host, protocol, port, interval_s, rounds, max_ttl,
                              multipath, address_family, all_agents, enabled)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(id)
    .bind(&v.name)
    .bind(&v.host)
    .bind(&v.protocol)
    .bind(v.port)
    .bind(v.interval_s)
    .bind(v.rounds)
    .bind(v.max_ttl)
    .bind(&v.multipath)
    .bind(&v.address_family)
    .bind(v.all_agents)
    .bind(v.enabled)
    .execute(&mut *conn)
    .await?;
    set_assignments(conn, id, &v.agent_ids).await
}

/// Replaces a target. `conn` must be in a transaction.
pub async fn replace(
    conn: &mut PgConnection,
    id: Uuid,
    v: &TargetValues,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE targets SET name = $2, host = $3, protocol = $4, port = $5, interval_s = $6,
                rounds = $7, max_ttl = $8, multipath = $9, address_family = $10,
                all_agents = $11, enabled = $12, updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(&v.name)
    .bind(&v.host)
    .bind(&v.protocol)
    .bind(v.port)
    .bind(v.interval_s)
    .bind(v.rounds)
    .bind(v.max_ttl)
    .bind(&v.multipath)
    .bind(&v.address_family)
    .bind(v.all_agents)
    .bind(v.enabled)
    .execute(&mut *conn)
    .await?;
    set_assignments(conn, id, &v.agent_ids).await
}

/// Rows removed per statement when deleting a target's history, so that no
/// single transaction holds locks on millions of rows.
pub const DELETE_BATCH: i64 = 50_000;

/// Deletes up to [`DELETE_BATCH`] run summaries of a target; returns how many.
async fn delete_run_batch(pool: &PgPool, id: Uuid) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM run_summaries WHERE ctid IN
            (SELECT ctid FROM run_summaries WHERE target_id = $1 LIMIT $2)",
    )
    .bind(id)
    .bind(DELETE_BATCH)
    .execute(pool)
    .await?
    .rows_affected())
}

/// Deletes the run summaries of a target in batches of [`DELETE_BATCH`], so
/// that the following [`delete`] is quick.
pub async fn delete_runs(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    while delete_run_batch(pool, id).await? >= u64::try_from(DELETE_BATCH).unwrap_or(u64::MAX) {}
    Ok(())
}

/// Deletes a target and what is left of its history. Call [`delete_runs`] first.
pub async fn delete(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM targets WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Which of `candidates` are enabled targets assigned to the agent
/// (`enabled AND (all_agents OR assigned)`, as in [`for_agent`]).
pub async fn assigned_ids(
    pool: &PgPool,
    agent_id: Uuid,
    candidates: &[Uuid],
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT t.id FROM targets t
          WHERE t.id = ANY($2) AND t.enabled AND (t.all_agents OR EXISTS (
                SELECT 1 FROM target_assignments ta
                 WHERE ta.target_id = t.id AND ta.agent_id = $1))",
    )
    .bind(agent_id)
    .bind(candidates)
    .fetch_all(pool)
    .await
}

/// An agent that a change would push over the per-agent target limit.
#[derive(Debug, sqlx::FromRow)]
pub struct OverLimit {
    /// Agent name.
    pub name: String,
    /// Enabled targets the agent would have afterwards.
    pub resulting: i64,
}

/// First agent that would run more than `limit` enabled targets once a
/// target (`target_id`, enabled, running on `all_agents` or on `agent_ids`) is
/// written. The target's own previous state is ignored (`target_id` is
/// excluded from the existing count and counted once as the new target).
pub async fn first_over_limit(
    pool: &PgPool,
    target_id: Uuid,
    all_agents: bool,
    agent_ids: &[Uuid],
    limit: i64,
) -> Result<Option<OverLimit>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.name,
                (SELECT count(*) FROM targets t
                  WHERE t.enabled AND t.id <> $1
                    AND (t.all_agents OR EXISTS (
                         SELECT 1 FROM target_assignments ta
                          WHERE ta.target_id = t.id AND ta.agent_id = a.id))) + 1 AS resulting
           FROM agents a
          WHERE ($2 AND a.status = 'active') OR a.id = ANY($3)
          ORDER BY resulting DESC, a.name
          LIMIT 1",
    )
    .bind(target_id)
    .bind(all_agents)
    .bind(agent_ids)
    .fetch_optional(pool)
    .await
    .map(|row: Option<OverLimit>| row.filter(|r| r.resulting > limit))
}

/// `(total, enabled)` target counts.
pub async fn counts(pool: &PgPool) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as("SELECT count(*), count(*) FILTER (WHERE enabled) FROM targets")
        .fetch_one(pool)
        .await
}
