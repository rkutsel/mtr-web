//! Login, logout, `me`, password change and the session middleware.

use std::net::IpAddr;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{ClientIp, ForwardedHttps, J};
use crate::db::audit::{self, Action, Actor, Subject};
use crate::db::users::{self, Role, SessionUser};
use crate::error::{ApiError, ApiResult};
use crate::password;
use crate::state::AppState;

/// Name of the UI session cookie.
pub const COOKIE_NAME: &str = "mtr_session";

#[derive(Deserialize)]
pub(super) struct LoginRequest {
    username: String,
    password: String,
}

/// Shortest and longest accepted new password, in characters.
const PASSWORD_CHARS: std::ops::RangeInclusive<usize> = 12..=256;

#[derive(Deserialize)]
pub(super) struct PasswordChange {
    current_password: String,
    new_password: String,
}

#[derive(Serialize)]
pub(super) struct UserBody {
    id: Uuid,
    username: String,
    role: Role,
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Whether the session cookie is `Secure`: an explicit `MTR_COOKIE_SECURE`
/// wins; unset, it follows `X-Forwarded-Proto: https` from a trusted proxy.
fn cookie_secure(configured: Option<bool>, forwarded_https: bool) -> bool {
    configured.unwrap_or(forwarded_https)
}

fn session_cookie(state: &AppState, token: String, forwarded_https: bool) -> Cookie<'static> {
    build_session_cookie(
        token,
        state.config.session_ttl_hours,
        cookie_secure(state.config.cookie_secure, forwarded_https),
    )
}

/// `HttpOnly; SameSite=Strict; Path=/` (plus `Secure` when requested), as the
/// architecture contract requires.
fn build_session_cookie(token: String, ttl_hours: u32, secure: bool) -> Cookie<'static> {
    let ttl = i64::from(ttl_hours) * 3600;
    Cookie::build((COOKIE_NAME, token))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Strict)
        .path("/")
        .max_age(time::Duration::seconds(ttl))
        .build()
}

/// SHA-256 of the session token of the current request (extension set by
/// [`require_session`]).
#[derive(Debug, Clone)]
pub(super) struct SessionHash(pub Vec<u8>);

/// Counts a password attempt right away; a success clears it again.
fn begin_attempt(state: &AppState, ip: IpAddr) -> ApiResult<()> {
    state.login_limiter.try_begin(ip).map_err(|retry_after| {
        ApiError::RateLimited(format!(
            "too many login attempts, retry in {} s",
            retry_after.as_secs().max(1)
        ))
    })
}

/// Starts a session for a user whose password was verified against
/// `password_hash`; `None` when the password has changed since.
async fn start_session(
    state: &AppState,
    conn: &mut PgConnection,
    jar: CookieJar,
    user_id: Uuid,
    password_hash: &str,
    https: bool,
) -> ApiResult<Option<CookieJar>> {
    let token = password::random_token(32);
    let expires = Utc::now() + chrono::Duration::hours(i64::from(state.config.session_ttl_hours));
    let hash = token_hash(&token);
    let created = users::create_session(conn, &hash, user_id, password_hash, expires).await?;
    Ok(created.then(|| jar.add(session_cookie(state, token, https))))
}

/// Records a wrong password. A flood of attempts from many addresses must not
/// fill the database: past the limit only the server log gets the entry.
async fn record_failure(
    state: &AppState,
    actor: &Actor,
    action: Action,
    subject: Subject<'_>,
    reason: &str,
) -> ApiResult<()> {
    let details = json!({"reason": reason});
    if state.audit_failures.try_take(&()) {
        let tx = state.pool.begin().await?;
        audit::commit(tx, actor, action, subject, details).await?;
    } else {
        audit::log(None, actor, action, subject, &details);
    }
    Ok(())
}

/// Records a refused login and returns the answer, which never says why.
async fn refuse_login(
    state: &AppState,
    ip: IpAddr,
    subject: Subject<'_>,
    reason: &str,
) -> ApiError {
    let actor = Actor::other("not signed in", Some(ip));
    match record_failure(state, &actor, Action::SignInFailed, subject, reason).await {
        Ok(()) => ApiError::InvalidCredentials,
        Err(err) => err,
    }
}

/// `POST /auth/login`.
pub(super) async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ForwardedHttps(https): ForwardedHttps,
    jar: CookieJar,
    J(req): J<LoginRequest>,
) -> ApiResult<(CookieJar, Json<UserBody>)> {
    begin_attempt(&state, ip)?;
    let user = users::find_by_username(&state.pool, req.username.trim()).await?;
    // Always verify against some hash so timing does not reveal whether the
    // user exists.
    let hash = user
        .as_ref()
        .map_or_else(|| state.dummy_hash.clone(), |u| u.password_hash.clone());
    let valid = password::verify(req.password, hash)
        .await
        .ok_or(ApiError::Busy)?;
    let Some(user) = user else {
        // The name is not recorded: it may be a password typed into the wrong field.
        return Err(refuse_login(&state, ip, None, "unknown username").await);
    };
    let subject = Some((user.id, user.username.as_str()));
    if !valid {
        return Err(refuse_login(&state, ip, subject, "wrong password").await);
    }
    state.login_limiter.clear(ip);

    let mut tx = state.pool.begin().await?;
    let started = start_session(&state, &mut tx, jar, user.id, &user.password_hash, https).await?;
    let Some(jar) = started else {
        drop(tx);
        let reason = if user.disabled {
            "user is disabled"
        } else {
            "account changed during sign-in"
        };
        return Err(refuse_login(&state, ip, subject, reason).await);
    };
    let actor = Actor {
        id: Some(user.id),
        name: user.username.clone(),
        ip: Some(ip),
    };
    audit::commit(tx, &actor, Action::SignIn, None, json!({})).await?;
    Ok((
        jar,
        Json(UserBody {
            id: user.id,
            username: user.username,
            role: user.role,
        }),
    ))
}

/// `POST /auth/logout`.
pub(super) async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
) -> ApiResult<(CookieJar, StatusCode)> {
    if let Some(cookie) = jar.get(COOKIE_NAME) {
        let hash = token_hash(cookie.value());
        users::delete_session(&state.pool, &hash).await?;
        // End this session's open event streams right away.
        state.session_watch.end(&hash);
    }
    let removal = Cookie::build((COOKIE_NAME, "")).path("/").build();
    Ok((jar.remove(removal), StatusCode::NO_CONTENT))
}

/// `POST /auth/password`: changes the password of the signed-in user, ends all
/// of the user's sessions and starts a new one for the caller.
pub(super) async fn change_password(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ForwardedHttps(https): ForwardedHttps,
    actor: Actor,
    axum::Extension(SessionHash(own)): axum::Extension<SessionHash>,
    jar: CookieJar,
    J(req): J<PasswordChange>,
) -> ApiResult<(CookieJar, StatusCode)> {
    if !PASSWORD_CHARS.contains(&req.new_password.chars().count()) {
        return Err(ApiError::invalid(format!(
            "the new password must have {} to {} characters",
            PASSWORD_CHARS.start(),
            PASSWORD_CHARS.end()
        )));
    }
    if req.new_password == req.current_password {
        return Err(ApiError::invalid(
            "the new password must differ from the current one",
        ));
    }
    // A stolen session must not be a way to guess the password either.
    begin_attempt(&state, ip)?;
    let user = users::find_by_username(&state.pool, &actor.name)
        .await?
        .ok_or_else(|| ApiError::not_found("user"))?;
    let valid = password::verify(req.current_password, user.password_hash.clone())
        .await
        .ok_or(ApiError::Busy)?;
    if !valid {
        record_failure(
            &state,
            &actor,
            Action::PasswordChangeFailed,
            None,
            "wrong current password",
        )
        .await?;
        // Not a 401: the session itself is fine.
        return Err(ApiError::Forbidden(
            "the current password is wrong".to_owned(),
        ));
    }
    state.login_limiter.clear(ip);

    let conflict = || ApiError::Conflict("the password was changed meanwhile".to_owned());
    let new_hash = password::hash(req.new_password)
        .await
        .map_err(ApiError::internal)?;
    let mut tx = state.pool.begin().await?;
    let ended = users::change_password(&mut tx, user.id, &user.password_hash, &new_hash)
        .await?
        .ok_or_else(conflict)?;
    let jar = start_session(&state, &mut tx, jar, user.id, &new_hash, https)
        .await?
        .ok_or_else(conflict)?;
    audit::commit(tx, &actor, Action::PasswordChanged, None, json!({})).await?;
    // Close the other sessions' event streams right away. The caller's own
    // streams end at their next check, once the browser has the new cookie.
    for hash in ended.iter().filter(|h| **h != own) {
        state.session_watch.end(hash);
    }
    Ok((jar, StatusCode::NO_CONTENT))
}

/// `GET /auth/me`.
pub(super) async fn me(axum::Extension(user): axum::Extension<SessionUser>) -> Json<UserBody> {
    Json(UserBody {
        id: user.id,
        username: user.username,
        role: user.role,
    })
}

/// Resolves the session cookie to a user and stores it as a request
/// extension, or answers `401`.
pub(super) async fn require_session(
    State(state): State<AppState>,
    jar: CookieJar,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let unauthorized = || ApiError::Unauthorized("authentication required".to_owned());
    let cookie = jar.get(COOKIE_NAME).ok_or_else(unauthorized)?;
    let user = users::session_user(&state.pool, &token_hash(cookie.value()))
        .await?
        .ok_or_else(unauthorized)?;
    req.extensions_mut().insert(user);
    req.extensions_mut()
        .insert(SessionHash(token_hash(cookie.value())));
    Ok(next.run(req).await)
}

/// Answers `403` unless the user has at least the role `min`. Runs inside
/// [`require_session`], which reads the role from the database every time.
pub(super) async fn require_role(
    State(min): State<Role>,
    axum::Extension(user): axum::Extension<SessionUser>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if user.role < min {
        let needed = match min {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        };
        return Err(ApiError::Forbidden(format!("this needs the {needed} role")));
    }
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hash_is_stable_sha256() {
        assert_eq!(token_hash("a").len(), 32);
        assert_eq!(token_hash("a"), token_hash("a"));
        assert_ne!(token_hash("a"), token_hash("b"));
    }

    #[test]
    fn explicit_setting_wins_over_the_forwarded_scheme() {
        assert!(cookie_secure(Some(true), false));
        assert!(!cookie_secure(Some(false), true));
        assert!(cookie_secure(None, true));
        assert!(!cookie_secure(None, false));
    }

    #[test]
    fn session_cookie_attributes_follow_the_contract() {
        let c = build_session_cookie("tok".to_owned(), 2, false);
        assert_eq!(c.http_only(), Some(true));
        assert_eq!(c.same_site(), Some(SameSite::Strict));
        assert_eq!(c.path(), Some("/"));
        assert_eq!(c.secure(), Some(false));
        assert_eq!(c.max_age(), Some(time::Duration::hours(2)));
        let secure = build_session_cookie("tok".to_owned(), 2, true);
        assert_eq!(secure.secure(), Some(true));
        let header = secure.to_string();
        assert!(header.contains("SameSite=Strict"), "{header}");
        assert!(header.contains("HttpOnly"), "{header}");
    }
}
