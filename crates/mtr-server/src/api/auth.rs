//! Login, logout, `me` and the session middleware.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ClientIp, ForwardedHttps, J};
use crate::db::users::{self, SessionUser};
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

#[derive(Serialize)]
pub(super) struct UserBody {
    username: String,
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

/// `POST /auth/login`.
pub(super) async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ForwardedHttps(https): ForwardedHttps,
    jar: CookieJar,
    J(req): J<LoginRequest>,
) -> ApiResult<(CookieJar, Json<UserBody>)> {
    // Counts the attempt right away; a success clears it again.
    if let Err(retry_after) = state.login_limiter.try_begin(ip) {
        return Err(ApiError::RateLimited(format!(
            "too many login attempts, retry in {} s",
            retry_after.as_secs().max(1)
        )));
    }
    let user = users::find_by_username(&state.pool, req.username.trim()).await?;
    // Always verify against some hash so timing does not reveal whether the
    // user exists.
    let hash = user
        .as_ref()
        .map_or_else(|| state.dummy_hash.clone(), |u| u.password_hash.clone());
    let valid = password::verify(req.password, hash)
        .await
        .ok_or(ApiError::Busy)?;
    let Some(user) = user.filter(|_| valid) else {
        return Err(ApiError::InvalidCredentials);
    };
    state.login_limiter.clear(ip);

    let token = password::random_token(32);
    let expires = Utc::now() + chrono::Duration::hours(i64::from(state.config.session_ttl_hours));
    users::create_session(&state.pool, &token_hash(&token), user.id, expires).await?;
    let jar = jar.add(session_cookie(&state, token, https));
    Ok((
        jar,
        Json(UserBody {
            username: user.username,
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

/// `GET /auth/me`.
pub(super) async fn me(axum::Extension(user): axum::Extension<SessionUser>) -> Json<UserBody> {
    Json(UserBody {
        username: user.username,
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
