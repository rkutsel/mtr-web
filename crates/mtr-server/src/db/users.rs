//! UI users and their cookie sessions.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// A user with its password hash.
#[derive(Debug, sqlx::FromRow)]
pub struct UserRecord {
    /// User id.
    pub id: Uuid,
    /// Login name.
    pub username: String,
    /// Argon2 PHC string.
    pub password_hash: String,
}

/// The user behind a valid session cookie.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionUser {
    /// User id.
    pub id: Uuid,
    /// Login name.
    pub username: String,
}

/// Looks a user up by name.
pub async fn find_by_username(
    pool: &PgPool,
    username: &str,
) -> Result<Option<UserRecord>, sqlx::Error> {
    sqlx::query_as("SELECT id, username, password_hash FROM users WHERE username = $1")
        .bind(username)
        .fetch_optional(pool)
        .await
}

/// Inserts the first user, but only when the table is still empty. Returns
/// whether a row was created (several servers may race on first start).
pub async fn create_if_none(
    pool: &PgPool,
    id: Uuid,
    username: &str,
    password_hash: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO users (id, username, password_hash)
         SELECT $1, $2, $3 WHERE NOT EXISTS (SELECT 1 FROM users)
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(username)
    .bind(password_hash)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Stores a new session for a user whose password was just verified against
/// `password_hash`. Returns `false`, storing nothing, when the password has
/// changed since: the row lock makes a login and a password change take turns,
/// so a login with the old password cannot outlive the change.
pub async fn create_session(
    pool: &PgPool,
    token_hash: &[u8],
    user_id: Uuid,
    password_hash: &str,
    expires_at: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, expires_at)
         SELECT $1, id, $4 FROM users WHERE id = $2 AND password_hash = $3 FOR SHARE",
    )
    .bind(token_hash)
    .bind(user_id)
    .bind(password_hash)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Replaces the password hash of a user and ends all of the user's sessions.
/// Returns the token hashes of the ended sessions, or `None`, changing
/// nothing, when the stored hash is no longer `old_hash`.
pub async fn change_password(
    pool: &PgPool,
    user_id: Uuid,
    old_hash: &str,
    new_hash: &str,
) -> Result<Option<Vec<Vec<u8>>>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let updated =
        sqlx::query("UPDATE users SET password_hash = $3 WHERE id = $1 AND password_hash = $2")
            .bind(user_id)
            .bind(old_hash)
            .bind(new_hash)
            .execute(&mut *tx)
            .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    let ended = sqlx::query_scalar("DELETE FROM sessions WHERE user_id = $1 RETURNING token_hash")
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(ended))
}

/// Replaces the password hash of `username` whatever it was, and ends all of
/// the user's sessions. Returns how many, or `None` when there is no such user.
pub async fn reset_password(
    pool: &PgPool,
    username: &str,
    new_hash: &str,
) -> Result<Option<u64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let user_id: Option<Uuid> =
        sqlx::query_scalar("UPDATE users SET password_hash = $2 WHERE username = $1 RETURNING id")
            .bind(username)
            .bind(new_hash)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(user_id) = user_id else {
        return Ok(None);
    };
    let ended = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(Some(ended))
}

/// Resolves a session token hash to its user if the session has not expired.
pub async fn session_user(
    pool: &PgPool,
    token_hash: &[u8],
) -> Result<Option<SessionUser>, sqlx::Error> {
    sqlx::query_as(
        "SELECT u.id, u.username FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND s.expires_at > now()",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

/// Deletes one session (logout).
pub async fn delete_session(pool: &PgPool, token_hash: &[u8]) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes expired sessions; returns how many.
pub async fn delete_expired_sessions(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM sessions WHERE expires_at <= now()")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}
