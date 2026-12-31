//! Enrollment token management.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use super::{J, P, public_base};
use crate::api::types::{EnrollmentTokenJson, NewTokenRequest, NewTokenResponse};
use crate::db::audit::{self, Action, Actor};
use crate::db::tokens;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const DEFAULT_TTL_HOURS: u32 = 24;
const MAX_TTL_HOURS: u32 = 720;
const DEFAULT_MAX_USES: u32 = 1;
const MAX_MAX_USES: u32 = 1000;
const MAX_NAME: usize = 100;

/// `GET /enrollment-tokens`.
pub(super) async fn list(
    State(state): State<AppState>,
) -> ApiResult<Json<Vec<EnrollmentTokenJson>>> {
    Ok(Json(tokens::list(&state.pool).await?))
}

/// Validated token parameters: `(name, ttl_hours, max_uses)`.
fn validate(req: &NewTokenRequest) -> ApiResult<(String, u32, u32)> {
    let name = req.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(ApiError::invalid("name must be 1..=100 characters"));
    }
    let ttl = req.ttl_hours.unwrap_or(DEFAULT_TTL_HOURS);
    if !(1..=MAX_TTL_HOURS).contains(&ttl) {
        return Err(ApiError::invalid("ttl_hours must be within 1..=720"));
    }
    let uses = req.max_uses.unwrap_or(DEFAULT_MAX_USES);
    if !(1..=MAX_MAX_USES).contains(&uses) {
        return Err(ApiError::invalid("max_uses must be within 1..=1000"));
    }
    Ok((name, ttl, uses))
}

/// The command an operator runs on a VM to enroll an agent.
fn join_command(ca_url: &str, grpc_url: &str, ca_sha256: &str, secret: &str) -> String {
    format!(
        "mtr-agent enroll --server {grpc_url} --ca-url {ca_url}/api/v1/ca.pem \
         --ca-sha256 {ca_sha256} --token {secret}"
    )
}

/// `POST /enrollment-tokens`. The secret is returned exactly once.
pub(super) async fn create(
    State(state): State<AppState>,
    actor: Actor,
    headers: HeaderMap,
    J(req): J<NewTokenRequest>,
) -> ApiResult<(StatusCode, Json<NewTokenResponse>)> {
    let (name, ttl, max_uses) = validate(&req)?;
    let secret = tokens::generate_secret();
    let expires_at = Utc::now() + chrono::Duration::hours(i64::from(ttl));
    let mut tx = state.pool.begin().await?;
    let token = tokens::insert(
        &mut tx,
        Uuid::new_v4(),
        &name,
        &tokens::hash_secret(&secret),
        actor.id,
        expires_at,
        i32::try_from(max_uses).map_err(ApiError::internal)?,
    )
    .await?;
    let details = json!({"expires_at": token.expires_at, "max_uses": token.max_uses});
    let subject = Some((token.id, token.name.as_str()));
    audit::commit(tx, &actor, Action::TokenCreated, subject, details).await?;
    let join_command = join_command(
        &public_base(&state, &headers),
        &state.config.grpc_public_url,
        state.ca.sha256_hex(),
        &secret,
    );
    Ok((
        StatusCode::CREATED,
        Json(NewTokenResponse {
            token,
            secret,
            join_command,
        }),
    ))
}

/// `DELETE /enrollment-tokens/{id}`: revokes the token.
pub(super) async fn revoke(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
) -> ApiResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    let name = tokens::revoke(&mut tx, id)
        .await?
        .ok_or_else(|| ApiError::not_found("enrollment token"))?;
    let subject = Some((id, name.as_str()));
    audit::commit(tx, &actor, Action::TokenRevoked, subject, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(name: &str, ttl: Option<u32>, uses: Option<u32>) -> NewTokenRequest {
        NewTokenRequest {
            name: name.into(),
            ttl_hours: ttl,
            max_uses: uses,
        }
    }

    #[test]
    fn defaults_and_bounds() {
        assert_eq!(
            validate(&req(" vm ", None, None)).expect("ok"),
            ("vm".into(), 24, 1)
        );
        assert!(validate(&req("", None, None)).is_err());
        assert!(validate(&req("a", Some(0), None)).is_err());
        assert!(validate(&req("a", Some(721), None)).is_err());
        assert!(validate(&req("a", Some(720), Some(1000))).is_ok());
        assert!(validate(&req("a", None, Some(0))).is_err());
        assert!(validate(&req("a", None, Some(1001))).is_err());
    }

    #[test]
    fn join_command_has_every_argument() {
        let cmd = join_command(
            "https://mtr.example",
            "https://mtr.example:8443",
            "ab12",
            "mtr_et_x",
        );
        assert_eq!(
            cmd,
            "mtr-agent enroll --server https://mtr.example:8443 \
             --ca-url https://mtr.example/api/v1/ca.pem --ca-sha256 ab12 --token mtr_et_x"
        );
    }
}
