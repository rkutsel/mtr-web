//! Agent rows: registry, connection state and certificate bookkeeping.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::types::{AgentJson, RejectedTargetJson};

const AGENT_SELECT: &str = "
SELECT a.id, a.name, a.hostname, a.region, a.lat, a.lon, a.labels, a.status,
       a.version, a.os, a.arch, a.last_seen_at, a.last_ip, a.connected_since,
       a.cert_not_after, a.config_version, a.config_applied_version,
       a.rejected_targets, a.outbox_backlog, a.created_at,
       (SELECT count(*) FROM targets t
         WHERE t.enabled AND (t.all_agents OR EXISTS (
               SELECT 1 FROM target_assignments ta
                WHERE ta.target_id = t.id AND ta.agent_id = a.id))) AS target_count
  FROM agents a";

/// An agent row as read from the database.
#[derive(Debug, sqlx::FromRow)]
pub struct AgentRow {
    /// Agent id.
    pub id: Uuid,
    name: String,
    hostname: String,
    region: String,
    lat: Option<f64>,
    lon: Option<f64>,
    labels: Json<BTreeMap<String, String>>,
    status: String,
    version: String,
    os: String,
    arch: String,
    last_seen_at: Option<DateTime<Utc>>,
    last_ip: Option<String>,
    connected_since: Option<DateTime<Utc>>,
    cert_not_after: DateTime<Utc>,
    config_version: i64,
    config_applied_version: i64,
    rejected_targets: Json<Vec<RejectedTargetJson>>,
    outbox_backlog: i64,
    created_at: DateTime<Utc>,
    target_count: i64,
}

impl AgentRow {
    /// Converts the row to its API form; `online` comes from the live hub.
    pub fn into_json(self, online: bool) -> AgentJson {
        AgentJson {
            id: self.id,
            name: self.name,
            hostname: self.hostname,
            region: self.region,
            lat: self.lat,
            lon: self.lon,
            labels: self.labels.0,
            status: self.status,
            online,
            version: self.version,
            os: self.os,
            arch: self.arch,
            last_seen_at: self.last_seen_at,
            last_ip: self.last_ip,
            connected_since: self.connected_since,
            cert_not_after: self.cert_not_after,
            config_version: self.config_version,
            config_applied_version: self.config_applied_version,
            rejected_targets: self.rejected_targets.0,
            outbox_backlog: self.outbox_backlog,
            target_count: self.target_count,
            created_at: self.created_at,
        }
    }
}

/// All agents ordered by name.
pub async fn list(pool: &PgPool) -> Result<Vec<AgentRow>, sqlx::Error> {
    sqlx::query_as(super::sql!("{AGENT_SELECT} ORDER BY a.name, a.id"))
        .fetch_all(pool)
        .await
}

/// One agent.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<AgentRow>, sqlx::Error> {
    sqlx::query_as(super::sql!("{AGENT_SELECT} WHERE a.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// The fields of an agent that users can change, for the audit log.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[allow(missing_docs)]
pub struct AgentSettings {
    pub name: String,
    pub region: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub labels: Json<BTreeMap<String, String>>,
    pub status: String,
}

/// Reads the settings of an agent and locks its row until the transaction ends.
pub async fn lock_settings(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<AgentSettings>, sqlx::Error> {
    sqlx::query_as(
        "SELECT name, region, lat, lon, labels, status FROM agents WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(conn)
    .await
}

/// Fields of a validated `PATCH /agents/{id}`.
#[derive(Debug, Default)]
pub struct AgentUpdate {
    /// New name.
    pub name: Option<String>,
    /// New region.
    pub region: Option<String>,
    /// New latitude (`Some(None)` clears).
    pub lat: Option<Option<f64>>,
    /// New longitude (`Some(None)` clears).
    pub lon: Option<Option<f64>>,
    /// New labels.
    pub labels: Option<BTreeMap<String, String>>,
    /// New status.
    pub status: Option<String>,
}

/// Applies an update in one statement.
pub async fn update(conn: &mut PgConnection, id: Uuid, u: &AgentUpdate) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agents SET
            name   = COALESCE($2, name),
            region = COALESCE($3, region),
            lat    = CASE WHEN $4 THEN $5 ELSE lat END,
            lon    = CASE WHEN $6 THEN $7 ELSE lon END,
            labels = COALESCE($8, labels),
            status = COALESCE($9, status)
         WHERE id = $1",
    )
    .bind(id)
    .bind(u.name.as_deref())
    .bind(u.region.as_deref())
    .bind(u.lat.is_some())
    .bind(u.lat.flatten())
    .bind(u.lon.is_some())
    .bind(u.lon.flatten())
    .bind(u.labels.as_ref().map(Json))
    .bind(u.status.as_deref())
    .execute(conn)
    .await?;
    Ok(())
}

/// Deletes an agent (history cascades).
pub async fn delete(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Data needed to register an agent at enrollment.
#[derive(Debug)]
pub struct NewAgent<'a> {
    /// Agent id.
    pub id: Uuid,
    /// Display name.
    pub name: &'a str,
    /// Reported hostname.
    pub hostname: &'a str,
    /// Region hint from the agent config.
    pub region: &'a str,
    /// Agent version.
    pub version: &'a str,
    /// Operating system.
    pub os: &'a str,
    /// CPU architecture.
    pub arch: &'a str,
    /// Token used to enroll.
    pub enrolled_with: Uuid,
    /// Serial of the issued certificate.
    pub cert_serial: &'a str,
    /// Expiry of the issued certificate.
    pub cert_not_after: DateTime<Utc>,
}

/// Inserts a freshly enrolled agent.
pub async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    a: &NewAgent<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO agents (id, name, hostname, region, version, os, arch,
                             enrolled_with, cert_serial, cert_not_after)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(a.id)
    .bind(a.name)
    .bind(a.hostname)
    .bind(a.region)
    .bind(a.version)
    .bind(a.os)
    .bind(a.arch)
    .bind(a.enrolled_with)
    .bind(a.cert_serial)
    .bind(a.cert_not_after)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What the Session handshake needs to authenticate an agent.
#[derive(Debug, sqlx::FromRow)]
pub struct AuthInfo {
    /// Serial of the certificate in use.
    pub cert_serial: String,
    /// Serial of a renewed certificate the agent has not connected with yet.
    pub pending_cert_serial: Option<String>,
    /// `active` or `disabled`.
    pub status: String,
}

/// Certificate serials and status of an agent.
pub async fn auth_info(pool: &PgPool, id: Uuid) -> Result<Option<AuthInfo>, sqlx::Error> {
    sqlx::query_as("SELECT cert_serial, pending_cert_serial, status FROM agents WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Stores a renewed certificate as pending. The current one stays valid until
/// the agent connects with the new one (see [`promote_certificate`]), because
/// the reply that carries it may never arrive.
pub async fn set_pending_certificate(
    pool: &PgPool,
    id: Uuid,
    serial: &str,
    not_after: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agents SET pending_cert_serial = $2, pending_cert_not_after = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(serial)
    .bind(not_after)
    .execute(pool)
    .await?;
    Ok(())
}

/// Makes the pending certificate the current one, which revokes the previous
/// one. Returns whether `serial` is now current; a concurrent connection may
/// have promoted it first.
pub async fn promote_certificate(
    pool: &PgPool,
    id: Uuid,
    serial: &str,
) -> Result<bool, sqlx::Error> {
    let promoted = sqlx::query(
        "UPDATE agents SET cert_serial = pending_cert_serial,
                cert_not_after = pending_cert_not_after,
                pending_cert_serial = NULL, pending_cert_not_after = NULL
          WHERE id = $1 AND pending_cert_serial = $2 AND status = 'active'",
    )
    .bind(id)
    .bind(serial)
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if promoted {
        return Ok(true);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents
                         WHERE id = $1 AND cert_serial = $2 AND status = 'active')",
    )
    .bind(id)
    .bind(serial)
    .fetch_one(pool)
    .await
}

/// What an agent tells us when its Session starts.
#[derive(Debug)]
pub struct Connected<'a> {
    /// Peer address.
    pub ip: &'a str,
    /// Reported hostname.
    pub hostname: &'a str,
    /// Agent version.
    pub version: &'a str,
    /// Operating system.
    pub os: &'a str,
    /// CPU architecture.
    pub arch: &'a str,
    /// Region hint (used only when the agent has no region yet).
    pub region_hint: &'a str,
    /// Config version the agent is running.
    pub config_version: i64,
}

/// Marks the agent connected and returns its stored `last_seq`; `None` when it
/// does not exist or is disabled (it may have been disabled since the handshake).
pub async fn mark_connected(
    pool: &PgPool,
    id: Uuid,
    c: &Connected<'_>,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE agents SET
            connected_since = now(), last_seen_at = now(), last_ip = $2,
            hostname = CASE WHEN $3 = '' THEN hostname ELSE $3 END,
            version = $4, os = $5, arch = $6,
            region = CASE WHEN region = '' THEN $7 ELSE region END,
            config_applied_version = $8
         WHERE id = $1 AND status = 'active'
         RETURNING last_seq",
    )
    .bind(id)
    .bind(c.ip)
    .bind(c.hostname)
    .bind(c.version)
    .bind(c.os)
    .bind(c.arch)
    .bind(c.region_hint)
    .bind(c.config_version)
    .fetch_optional(pool)
    .await
}

/// Marks the agent offline.
pub async fn mark_disconnected(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE agents SET connected_since = NULL WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Fields refreshed by heartbeats and shown in `agent_status` events.
#[derive(Debug, sqlx::FromRow)]
pub struct StatusRow {
    /// Last time we heard from the agent.
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Agent version.
    pub version: String,
    /// Undelivered events.
    pub outbox_backlog: i64,
}

/// Records a heartbeat; `None` when the agent does not exist or is disabled.
pub async fn heartbeat(
    pool: &PgPool,
    id: Uuid,
    backlog: i64,
) -> Result<Option<StatusRow>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE agents SET last_seen_at = now(), outbox_backlog = $2
          WHERE id = $1 AND status = 'active'
         RETURNING last_seen_at, version, outbox_backlog",
    )
    .bind(id)
    .bind(backlog)
    .fetch_optional(pool)
    .await
}

/// Current status fields of an agent.
pub async fn status(pool: &PgPool, id: Uuid) -> Result<Option<StatusRow>, sqlx::Error> {
    sqlx::query_as("SELECT last_seen_at, version, outbox_backlog FROM agents WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Stores an agent's config acknowledgement.
pub async fn config_acked(
    pool: &PgPool,
    id: Uuid,
    version: i64,
    rejected: &[RejectedTargetJson],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agents SET config_applied_version = $2, rejected_targets = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(version)
    .bind(Json(rejected))
    .execute(pool)
    .await?;
    Ok(())
}

/// Desired config version of an agent.
pub async fn config_version(pool: &PgPool, id: Uuid) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT config_version FROM agents WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Bumps the desired config version of every agent.
pub async fn bump_all_config_versions(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("UPDATE agents SET config_version = config_version + 1")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

/// Whether an agent with this id exists and is active.
pub async fn is_active(pool: &PgPool, id: Uuid) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT status FROM agents WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map(|s| s.map(|s| s == "active"))
}

/// Ids that exist, out of `ids`.
pub async fn existing_ids(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM agents WHERE id = ANY($1)")
        .bind(ids)
        .fetch_all(pool)
        .await
}

/// Clears stale `connected_since` flags left behind by a crashed server.
pub async fn reset_connections(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("UPDATE agents SET connected_since = NULL WHERE connected_since IS NOT NULL")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

/// Number of disabled agents.
pub async fn count_disabled(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM agents WHERE status = 'disabled'")
        .fetch_one(pool)
        .await
}

/// How many of the given (connected) agents are disabled.
pub async fn count_disabled_online(
    pool: &PgPool,
    online: &std::collections::HashSet<Uuid>,
) -> Result<i64, sqlx::Error> {
    let ids: Vec<Uuid> = online.iter().copied().collect();
    sqlx::query_scalar("SELECT count(*) FROM agents WHERE status = 'disabled' AND id = ANY($1)")
        .bind(ids)
        .fetch_one(pool)
        .await
}

/// Number of agents.
pub async fn count(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM agents")
        .fetch_one(pool)
        .await
}
