//! REST + SSE API under `/api/v1`, plus the static UI as the router fallback.
//!
//! Layering, outermost first: request tracing, security headers, compression,
//! body size limit, the CSRF header check (all unsafe methods), the session
//! check (every route except login, `ca.pem` and health checks), and the role
//! check.

mod adhoc;
mod agents;
mod audit;
mod auth;
mod meta;
mod sse;
mod targets;
mod telemetry;
mod tokens;
pub mod types;
mod users;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use tower_http::compression::CompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::db::audit::Actor;
use crate::db::users::{Role, SessionUser};
use crate::error::ApiError;
use crate::state::AppState;
use crate::web::{self, WebSource};

/// Request header every unsafe request must carry (CSRF defence: browsers
/// cannot add custom headers cross-site without a CORS preflight).
pub const CLIENT_HEADER: &str = "x-mtr-client";
/// Required value of [`CLIENT_HEADER`].
pub const CLIENT_HEADER_VALUE: &str = "web";

const MAX_BODY_BYTES: usize = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// JSON body extractor whose rejections use the error envelope.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
pub(crate) struct J<T>(pub T);

/// Query string extractor whose rejections use the error envelope.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Query), rejection(ApiError))]
pub(crate) struct Q<T>(pub T);

/// Path extractor whose rejections use the error envelope.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(ApiError))]
pub(crate) struct P<T>(pub T);

impl From<JsonRejection> for ApiError {
    fn from(r: JsonRejection) -> Self {
        Self::InvalidInput(r.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(r: QueryRejection) -> Self {
        Self::InvalidInput(r.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(r: PathRejection) -> Self {
        Self::InvalidInput(r.body_text())
    }
}

/// The TCP peer of the connection; unspecified when the router is driven
/// without a socket (unit tests).
fn peer_ip(parts: &Parts) -> IpAddr {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip())
}

/// The client address: the TCP peer, unless the peer is a trusted proxy, in
/// which case it is the right-most untrusted `X-Forwarded-For` entry.
pub(crate) struct ClientIp(pub IpAddr);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = peer_ip(parts);
        Ok(Self(state.trusted_proxies.client_ip(peer, &parts.headers)))
    }
}

/// The signed-in user as the audit log names them. Only behind the session check.
impl FromRequestParts<AppState> for Actor {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = parts
            .extensions
            .get::<SessionUser>()
            .ok_or_else(|| ApiError::internal("no session user on this route"))?;
        let peer = peer_ip(parts);
        Ok(Self {
            id: Some(user.id),
            name: user.username.clone(),
            ip: Some(state.trusted_proxies.client_ip(peer, &parts.headers)),
        })
    }
}

/// Whether a trusted proxy says the client spoke HTTPS
/// (`X-Forwarded-Proto: https`).
pub(crate) struct ForwardedHttps(pub bool);

impl FromRequestParts<AppState> for ForwardedHttps {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = peer_ip(parts);
        Ok(Self(
            state.trusted_proxies.forwarded_https(peer, &parts.headers),
        ))
    }
}

/// Answers of `/paths` kept for a few seconds, keyed by
/// `(agent, target, since bucket in minutes, limit)`.
pub type PathsCache =
    crate::cache::TtlCache<(uuid::Uuid, uuid::Uuid, i64, u32), Arc<Vec<types::PathInfoJson>>>;

/// How long a `/paths` answer stays cached.
pub const PATHS_CACHE_TTL: Duration = Duration::from_secs(10);
/// How many `/paths` answers are cached at most.
pub const PATHS_CACHE_ENTRIES: usize = 1000;

/// An empty `/paths` cache.
pub fn new_paths_cache() -> PathsCache {
    PathsCache::new(PATHS_CACHE_TTL, PATHS_CACHE_ENTRIES)
}

/// The `Content-Security-Policy` of every response. The map style and its
/// tiles and glyphs come from `https://demotiles.maplibre.org`.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data: blob: https://demotiles.maplibre.org; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self' https://demotiles.maplibre.org; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// Builds the complete HTTP application: API, health checks and the UI.
pub fn router(state: AppState, web: WebSource) -> Router {
    let web = Arc::new(web);

    // Everything below is behind the session cookie, grouped by the lowest role
    // that may use it. A new route goes into the group of its role.
    let viewer = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/auth/password", post(auth::change_password))
        .route("/settings", get(meta::settings))
        .route("/overview", get(meta::overview))
        .route("/agents", get(agents::list))
        .route("/agents/{id}", get(agents::get))
        .route("/agents/{id}/runs", get(telemetry::agent_runs))
        .route("/targets", get(targets::list))
        .route("/targets/{id}", get(targets::get))
        .route("/route-changes", get(telemetry::route_changes))
        .route("/series", get(telemetry::series))
        .route("/paths", get(telemetry::paths));

    let operator = Router::new()
        .route("/targets", post(targets::create))
        .route(
            "/targets/{id}",
            put(targets::replace).delete(targets::delete),
        )
        .route("/mtr", post(adhoc::start))
        .route("/mtr/{sid}", delete(adhoc::cancel))
        .route_layer(middleware::from_fn_with_state(
            Role::Operator,
            auth::require_role,
        ));

    let admin = Router::new()
        .route("/agents/{id}", patch(agents::patch).delete(agents::delete))
        .route("/enrollment-tokens", get(tokens::list).post(tokens::create))
        .route("/enrollment-tokens/{id}", delete(tokens::revoke))
        .route("/audit", get(audit::list))
        .route("/users", get(users::list).post(users::create))
        .route("/users/{id}", patch(users::patch))
        .route("/users/{id}/password", post(users::reset_password))
        .route_layer(middleware::from_fn_with_state(
            Role::Admin,
            auth::require_role,
        ));

    // SSE routes are added after the timeout layer so long-lived streams are
    // not cut off.
    let timed = viewer
        .merge(operator)
        .merge(admin)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::GATEWAY_TIMEOUT,
            REQUEST_TIMEOUT,
        ));

    let streaming = Router::new()
        .route("/mtr/{sid}/events", get(sse::adhoc_events))
        .route("/events", get(sse::fleet_events));

    let protected = timed.merge(streaming).layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_session,
    ));

    let public = Router::new()
        .route("/auth/login", post(auth::login))
        .route("/ca.pem", get(meta::ca_pem))
        .route("/healthz", get(meta::healthz));

    let api = public
        .merge(protected)
        .layer(middleware::from_fn(require_client_header));

    let web_for_fallback = Arc::clone(&web);
    Router::new()
        .route("/healthz", get(meta::healthz))
        .nest("/api/v1", api)
        .fallback(move |method: Method, uri: axum::http::Uri| {
            let web = Arc::clone(&web_for_fallback);
            async move { web::serve(State(web), method, uri).await }
        })
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
        .layer(CompressionLayer::new().gzip(true))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Rejects unsafe-method requests that lack `x-mtr-client: web`.
async fn require_client_header(
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, ApiError> {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        let ok = req
            .headers()
            .get(HeaderName::from_static(CLIENT_HEADER))
            .is_some_and(|v| v == CLIENT_HEADER_VALUE);
        if !ok {
            return Err(ApiError::Forbidden(format!(
                "missing required header {CLIENT_HEADER}: {CLIENT_HEADER_VALUE}"
            )));
        }
    }
    Ok(next.run(req).await)
}

/// Longest window `/series` serves; older data is cut off by moving `since`
/// forward.
pub(crate) const MAX_SERIES_WINDOW_DAYS: i64 = 30;

/// Parses a `since`/`until` window; `until` defaults to now and `since` to
/// `default_window` before it.
pub(crate) fn window(
    since: Option<chrono::DateTime<chrono::Utc>>,
    until: Option<chrono::DateTime<chrono::Utc>>,
    default_window: chrono::Duration,
) -> Result<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>), ApiError> {
    let until = until.unwrap_or_else(chrono::Utc::now);
    let since = since.unwrap_or(until - default_window);
    if since >= until {
        return Err(ApiError::invalid("since must be earlier than until"));
    }
    Ok((since, until))
}

/// The externally visible base URL of the HTTP API: the configured
/// `MTR_PUBLIC_URL`, else derived from the request's `Host` header.
pub(crate) fn public_base(state: &AppState, headers: &axum::http::HeaderMap) -> String {
    if let Some(url) = state.config.public_url.as_deref() {
        let url = url.trim_end_matches('/');
        if !url.is_empty() {
            return url.to_owned();
        }
    }
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .filter(|v| matches!(*v, "http" | "https"))
        .unwrap_or(if state.config.cookie_secure == Some(true) {
            "https"
        } else {
            "http"
        });
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        })
        .map_or_else(|| state.config.http_addr.to_string(), str::to_owned);
    format!("{scheme}://{host}")
}
