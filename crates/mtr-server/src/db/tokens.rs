//! Enrollment tokens. Only the SHA-256 of the secret is stored.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::types::EnrollmentTokenJson;

/// Prefix that makes secrets recognisable in logs and scanners.
pub const SECRET_PREFIX: &str = "mtr_et_";

/// Generates a new secret: `mtr_et_` + 32 random bytes, base64url.
pub fn generate_secret() -> String {
    format!("{SECRET_PREFIX}{}", crate::password::random_token(32))
}

/// SHA-256 of a secret.
pub fn hash_secret(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// All tokens, newest first.
pub async fn list(pool: &PgPool) -> Result<Vec<EnrollmentTokenJson>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, name, created_at, expires_at, max_uses, uses, revoked
           FROM enrollment_tokens ORDER BY created_at DESC, id",
    )
    .fetch_all(pool)
    .await
}

/// Stores a new token.
pub async fn insert(
    conn: &mut PgConnection,
    id: Uuid,
    name: &str,
    secret_hash: &[u8],
    created_by: Option<Uuid>,
    expires_at: DateTime<Utc>,
    max_uses: i32,
) -> Result<EnrollmentTokenJson, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO enrollment_tokens (id, name, secret_hash, created_by, expires_at, max_uses)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, name, created_at, expires_at, max_uses, uses, revoked",
    )
    .bind(id)
    .bind(name)
    .bind(secret_hash)
    .bind(created_by)
    .bind(expires_at)
    .bind(max_uses)
    .fetch_one(conn)
    .await
}

/// Revokes a token. Returns its name if it exists.
pub async fn revoke(conn: &mut PgConnection, id: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("UPDATE enrollment_tokens SET revoked = true WHERE id = $1 RETURNING name")
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// Atomically uses one enrollment of a valid token; returns its id
/// and name.
///
/// The conditional update makes concurrent enrollments race safely: at most
/// `max_uses` of them succeed.
pub async fn consume(
    tx: &mut Transaction<'_, Postgres>,
    secret_hash: &[u8],
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE enrollment_tokens SET uses = uses + 1
          WHERE secret_hash = $1 AND NOT revoked AND expires_at > now() AND uses < max_uses
          RETURNING id, name",
    )
    .bind(secret_hash)
    .fetch_optional(&mut **tx)
    .await
}

/// Deletes tokens that expired more than 30 days ago.
pub async fn delete_long_expired(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM enrollment_tokens WHERE expires_at < now() - interval '30 days'")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}
