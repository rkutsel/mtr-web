//! The audit log: who did what. Entries are only ever inserted, in the same
//! transaction as the change they describe.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// What was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[allow(missing_docs)]
pub enum Action {
    SignIn,
    SignInFailed,
    PasswordChanged,
    PasswordChangeFailed,
    PasswordReset,
    UserCreated,
    UserUpdated,
    TokenCreated,
    TokenRevoked,
    AgentEnrolled,
    AgentUpdated,
    AgentDeleted,
    TargetCreated,
    TargetUpdated,
    TargetDeleted,
}

/// Who did it, and from where.
#[derive(Debug, Clone)]
pub struct Actor {
    /// The signed-in user, if any.
    pub id: Option<Uuid>,
    /// Username, or a description when nobody was signed in.
    pub name: String,
    /// Client address.
    pub ip: Option<IpAddr>,
}

impl Actor {
    /// Something other than a signed-in user.
    pub fn other(name: &str, ip: Option<IpAddr>) -> Self {
        Self {
            id: None,
            name: name.to_owned(),
            ip,
        }
    }
}

/// Id and name of what an action was about.
pub type Subject<'a> = Option<(Uuid, &'a str)>;

/// Adds an entry to `tx` and commits it, so that the entry and the change are
/// stored together or not at all. Then writes the same entry to the server
/// log (target `audit`), for copies kept elsewhere.
pub async fn commit(
    mut tx: Transaction<'_, Postgres>,
    actor: &Actor,
    action: Action,
    subject: Subject<'_>,
    details: Value,
) -> Result<(), sqlx::Error> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO audit_log (actor_id, actor, ip, action, subject_id, subject, details)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(actor.id)
    .bind(&actor.name)
    .bind(actor.ip.map(|ip| ip.to_canonical().to_string()))
    .bind(action)
    .bind(subject.map(|s| s.0))
    .bind(subject.map(|s| s.1))
    .bind(&details)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    log(Some(id), actor, action, subject, &details);
    Ok(())
}

/// Writes an entry to the server log only; `id` is its database id, if any.
pub fn log(id: Option<i64>, actor: &Actor, action: Action, subject: Subject<'_>, details: &Value) {
    // `?` escapes line breaks, so that a name cannot forge a second line.
    tracing::info!(
        target: "audit",
        id,
        ?action,
        actor = ?actor.name,
        actor_id = ?actor.id,
        ip = ?actor.ip,
        subject = ?subject.map(|s| s.1),
        subject_id = ?subject.map(|s| s.0),
        %details,
        "audit"
    );
}

/// Like [`commit`], recording the fields that differ between `before` and
/// `after` as `{"changes": {field: [old, new]}}`. Without a difference there
/// is no entry.
pub async fn commit_change(
    tx: Transaction<'_, Postgres>,
    actor: &Actor,
    action: Action,
    subject: Subject<'_>,
    before: &impl Serialize,
    after: &impl Serialize,
) -> Result<(), sqlx::Error> {
    let to_value = |e: serde_json::Error| sqlx::Error::Encode(Box::new(e));
    let changes = diff(
        &serde_json::to_value(before).map_err(to_value)?,
        &serde_json::to_value(after).map_err(to_value)?,
    );
    if changes.is_empty() {
        return tx.commit().await;
    }
    commit(tx, actor, action, subject, json!({ "changes": changes })).await
}

fn diff(before: &Value, after: &Value) -> Map<String, Value> {
    let (Value::Object(before), Value::Object(after)) = (before, after) else {
        return Map::new();
    };
    after
        .iter()
        .filter(|(k, new)| k.as_str() != "updated_at" && before.get(*k) != Some(*new))
        .map(|(k, new)| (k.clone(), json!([before.get(k), new])))
        .collect()
}

/// A stored entry. The action is text: a newer server may have added some.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[allow(missing_docs)]
pub struct AuditRow {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub actor_id: Option<Uuid>,
    pub actor: String,
    pub ip: Option<String>,
    pub action: String,
    pub subject_id: Option<Uuid>,
    pub subject: Option<String>,
    pub details: Value,
}

/// Filters of [`list`]; `None` means any.
#[derive(Debug, Default)]
pub struct Filter {
    /// Part of the actor or subject name, ignoring case.
    pub q: Option<String>,
    /// Only this action.
    pub action: Option<Action>,
    /// Not before.
    pub since: Option<DateTime<Utc>>,
    /// Before.
    pub until: Option<DateTime<Utc>>,
    /// Only entries older than the one with this id.
    pub cursor: Option<i64>,
}

/// Matching entries, newest first.
pub async fn list(pool: &PgPool, f: &Filter, limit: i64) -> Result<Vec<AuditRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, at, actor_id, actor, ip, action, subject_id, subject, details
           FROM audit_log
          WHERE ($1::text IS NULL OR strpos(lower(actor), lower($1)) > 0
                                  OR strpos(lower(subject), lower($1)) > 0)
            AND ($2::text IS NULL OR action = $2)
            AND ($3::timestamptz IS NULL OR at >= $3)
            AND ($4::timestamptz IS NULL OR at < $4)
            AND ($5::bigint IS NULL OR id < $5)
          ORDER BY id DESC LIMIT $6",
    )
    .bind(f.q.as_deref())
    .bind(f.action)
    .bind(f.since)
    .bind(f.until)
    .bind(f.cursor)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Deletes entries older than a year, the least age the database allows.
pub async fn delete_older_than_a_year(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM audit_log WHERE at < now() - interval '1 year'")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_keeps_only_what_changed() {
        let before = json!({"name": "a", "lat": null, "n": 1, "updated_at": 1});
        let after = json!({"name": "b", "lat": 2.5, "n": 1, "updated_at": 2});
        assert_eq!(
            Value::Object(diff(&before, &after)),
            json!({"name": ["a", "b"], "lat": [null, 2.5]})
        );
        assert!(diff(&after, &after).is_empty());
    }
}
