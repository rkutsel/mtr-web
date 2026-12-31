//! UI users and their cookie sessions.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// What a user may do. Each role includes the ones before it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type,
)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Role {
    /// Sees everything except users and enrollment tokens.
    Viewer,
    /// Also edits targets and runs live MTRs.
    Operator,
    /// Also manages agents, enrollment tokens and users.
    Admin,
}

/// A user as the API shows it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct UserRow {
    /// User id.
    pub id: Uuid,
    /// Login name.
    pub username: String,
    /// Current role.
    pub role: Role,
    /// Whether the user is locked out.
    pub disabled: bool,
    /// When the user was created.
    pub created_at: DateTime<Utc>,
}

const USER_COLUMNS: &str = "id, username, role, disabled_at IS NOT NULL AS disabled, created_at";

/// A user with its password hash.
#[derive(Debug, sqlx::FromRow)]
pub struct UserRecord {
    /// User id.
    pub id: Uuid,
    /// Login name.
    pub username: String,
    /// Argon2 PHC string.
    pub password_hash: String,
    /// Current role.
    pub role: Role,
    /// Whether the user is locked out.
    pub disabled: bool,
}

/// The user behind a valid session cookie.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionUser {
    /// User id.
    pub id: Uuid,
    /// Login name.
    pub username: String,
    /// Role at the time of the request.
    pub role: Role,
}

/// Looks a user up by name.
pub async fn find_by_username(
    pool: &PgPool,
    username: &str,
) -> Result<Option<UserRecord>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, username, password_hash, role, disabled_at IS NOT NULL AS disabled
         FROM users WHERE username = $1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await
}

/// The name of a user.
pub async fn username(conn: &mut PgConnection, id: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// All users by name.
pub async fn list(pool: &PgPool) -> Result<Vec<UserRow>, sqlx::Error> {
    sqlx::query_as(sql!(
        "SELECT {USER_COLUMNS} FROM users ORDER BY lower(username), id"
    ))
    .fetch_all(pool)
    .await
}

/// Creates a user; `None` when the name is taken. Names that differ only in
/// case count as taken, so that nobody can pose as someone else.
pub async fn create(
    conn: &mut PgConnection,
    id: Uuid,
    username: &str,
    password_hash: &str,
    role: Role,
) -> Result<Option<UserRow>, sqlx::Error> {
    sqlx::query_as(sql!(
        "INSERT INTO users (id, username, password_hash, role)
         SELECT $1, $2, $3, $4
         WHERE NOT EXISTS (SELECT 1 FROM users WHERE lower(username) = lower($2))
         ON CONFLICT DO NOTHING
         RETURNING {USER_COLUMNS}"
    ))
    .bind(id)
    .bind(username)
    .bind(password_hash)
    .bind(role)
    .fetch_optional(conn)
    .await
}

/// Result of [`update`].
#[derive(Debug)]
pub enum UpdateOutcome {
    /// No such user.
    NotFound,
    /// Refused, nothing changed: no active admin would be left.
    LastAdmin,
    /// Done.
    Updated {
        /// The user before the change.
        before: UserRow,
        /// The user after the change.
        user: UserRow,
        /// Token hashes of the sessions that were ended.
        ended: Vec<Vec<u8>>,
    },
}

/// Changes the role and/or the disabled state. Disabling ends all sessions.
/// `conn` must be in a transaction, which the caller commits.
pub async fn update(
    conn: &mut PgConnection,
    id: Uuid,
    role: Option<Role>,
    disabled: Option<bool>,
) -> Result<UpdateOutcome, sqlx::Error> {
    // Locking every active admin makes concurrent changes take turns, so two
    // admins cannot remove each other at the same time.
    let admins: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users WHERE role = 'admin' AND disabled_at IS NULL
         ORDER BY id FOR UPDATE",
    )
    .fetch_all(&mut *conn)
    .await?;
    let loses_admin = disabled == Some(true) || role.is_some_and(|r| r != Role::Admin);
    if loses_admin && admins == [id] {
        return Ok(UpdateOutcome::LastAdmin);
    }
    let before: Option<UserRow> = sqlx::query_as(sql!(
        "SELECT {USER_COLUMNS} FROM users WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(before) = before else {
        return Ok(UpdateOutcome::NotFound);
    };
    let user: UserRow = sqlx::query_as(sql!(
        "UPDATE users SET
           role = COALESCE($2, role),
           disabled_at = CASE $3 WHEN true THEN COALESCE(disabled_at, now())
                                 WHEN false THEN NULL
                                 ELSE disabled_at END
         WHERE id = $1 RETURNING {USER_COLUMNS}"
    ))
    .bind(id)
    .bind(role)
    .bind(disabled)
    .fetch_one(&mut *conn)
    .await?;
    let ended = if user.disabled {
        end_sessions(conn, id).await?
    } else {
        Vec::new()
    };
    Ok(UpdateOutcome::Updated {
        before,
        user,
        ended,
    })
}

/// Deletes all sessions of a user; returns their token hashes.
async fn end_sessions(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Vec<u8>>, sqlx::Error> {
    sqlx::query_scalar("DELETE FROM sessions WHERE user_id = $1 RETURNING token_hash")
        .bind(user_id)
        .fetch_all(conn)
        .await
}

/// Inserts the first user, an admin, but only when the table is still empty. Returns
/// whether a row was created (several servers may race on first start).
pub async fn create_if_none(
    conn: &mut PgConnection,
    id: Uuid,
    username: &str,
    password_hash: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO users (id, username, password_hash, role)
         SELECT $1, $2, $3, 'admin' WHERE NOT EXISTS (SELECT 1 FROM users)
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(username)
    .bind(password_hash)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Stores a new session for a user whose password was just verified against
/// `password_hash`. Returns `false`, storing nothing, when the password has
/// changed since or the user is disabled: the row lock makes a login and such
/// a change take turns, so a login cannot outlive the change.
pub async fn create_session(
    conn: &mut PgConnection,
    token_hash: &[u8],
    user_id: Uuid,
    password_hash: &str,
    expires_at: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, expires_at)
         SELECT $1, id, $4 FROM users
         WHERE id = $2 AND password_hash = $3 AND disabled_at IS NULL FOR SHARE",
    )
    .bind(token_hash)
    .bind(user_id)
    .bind(password_hash)
    .bind(expires_at)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Replaces the password hash of a user and ends all of the user's sessions.
/// Returns the token hashes of the ended sessions, or `None`, changing
/// nothing, when the stored hash is no longer `old_hash`. `conn` must be in a
/// transaction, which the caller commits.
pub async fn change_password(
    conn: &mut PgConnection,
    user_id: Uuid,
    old_hash: &str,
    new_hash: &str,
) -> Result<Option<Vec<Vec<u8>>>, sqlx::Error> {
    let updated =
        sqlx::query("UPDATE users SET password_hash = $3 WHERE id = $1 AND password_hash = $2")
            .bind(user_id)
            .bind(old_hash)
            .bind(new_hash)
            .execute(&mut *conn)
            .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    let ended = end_sessions(conn, user_id).await?;
    Ok(Some(ended))
}

/// Replaces the password hash of a user whatever it was, and ends all of the
/// user's sessions. Returns their token hashes, or `None` when there is no
/// such user. `conn` must be in a transaction, which the caller commits.
pub async fn reset_password(
    conn: &mut PgConnection,
    user_id: Uuid,
    new_hash: &str,
) -> Result<Option<Vec<Vec<u8>>>, sqlx::Error> {
    let updated = sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
        .bind(user_id)
        .bind(new_hash)
        .execute(&mut *conn)
        .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    let ended = end_sessions(conn, user_id).await?;
    Ok(Some(ended))
}

/// Resolves a session token hash to its user if the session has not expired
/// and the user is not disabled.
pub async fn session_user(
    pool: &PgPool,
    token_hash: &[u8],
) -> Result<Option<SessionUser>, sqlx::Error> {
    sqlx::query_as(
        "SELECT u.id, u.username, u.role FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND s.expires_at > now() AND u.disabled_at IS NULL",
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
