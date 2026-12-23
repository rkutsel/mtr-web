//! Settings, overview, CA download and health check.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::public_base;
use crate::api::types::RouteChangeJson;
use crate::db::{agents, targets, telemetry};
use crate::error::ApiResult;
use crate::state::AppState;

#[derive(Serialize)]
pub(super) struct Settings {
    version: &'static str,
    public_url: String,
    grpc_public_url: String,
    ca_sha256: String,
    allow_private_targets: bool,
    retention_days: u32,
    agent_retention_days: u32,
}

/// `GET /settings`.
pub(super) async fn settings(State(state): State<AppState>, headers: HeaderMap) -> Json<Settings> {
    Json(Settings {
        version: env!("CARGO_PKG_VERSION"),
        public_url: public_base(&state, &headers),
        grpc_public_url: state.config.grpc_public_url.clone(),
        ca_sha256: state.ca.sha256_hex().to_owned(),
        allow_private_targets: state.config.allow_private_targets,
        retention_days: state.config.retention_days,
        agent_retention_days: state.config.agent_retention_days,
    })
}

#[derive(Serialize)]
pub(super) struct Overview {
    agents_total: i64,
    agents_online: usize,
    agents_disabled: i64,
    targets_total: i64,
    targets_enabled: i64,
    route_changes_24h: i64,
    flapping_24h: i64,
    recent_changes: Vec<RouteChangeJson>,
}

/// `GET /overview`.
pub(super) async fn overview(State(state): State<AppState>) -> ApiResult<Json<Overview>> {
    let pool = &state.pool;
    let recent_filter = telemetry::RouteChangeFilter {
        limit: 10,
        ..Default::default()
    };
    let (
        agents_total,
        agents_disabled,
        (targets_total, targets_enabled),
        (route_changes_24h, flapping_24h),
        recent,
    ) = tokio::try_join!(
        agents::count(pool),
        agents::count_disabled(pool),
        targets::counts(pool),
        telemetry::change_counts_24h(pool),
        telemetry::list_route_changes(pool, &recent_filter),
    )?;
    // A disabled agent is never counted as online, even while its session is
    // still shutting down.
    let online_active = state.hub.online_ids().len();
    let online_active = online_active.saturating_sub(
        usize::try_from(agents::count_disabled_online(pool, &state.hub.online_ids()).await?)
            .unwrap_or_default(),
    );
    Ok(Json(Overview {
        agents_total,
        agents_online: online_active,
        agents_disabled,
        targets_total,
        targets_enabled,
        route_changes_24h,
        flapping_24h,
        recent_changes: recent,
    }))
}

/// `GET /ca.pem` (public): the internal CA certificate.
pub(super) async fn ca_pem(State(state): State<AppState>) -> Response {
    let mut resp = state.ca.cert_pem().to_owned().into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-pem-file"),
    );
    resp
}

/// How long `/healthz` waits for the database.
const HEALTH_DB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// `GET /healthz`: `ok`, or 503 when the database does not answer
/// `SELECT 1` on the REST pool within 2 s.
pub(super) async fn healthz(State(state): State<AppState>) -> Response {
    let probe = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.pool);
    match tokio::time::timeout(HEALTH_DB_TIMEOUT, probe).await {
        Ok(Ok(_)) => "ok".into_response(),
        _ => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, HeaderValue::from_static("5"))],
            "database unavailable",
        )
            .into_response(),
    }
}
