//! Target CRUD and the probe-parameter validation shared with ad-hoc runs.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use mtr_core::safety;
use mtr_core::safety::limits::MAX_TARGETS_PER_AGENT;
use serde_json::json;
use uuid::Uuid;

use super::{J, P};
use crate::api::types::{TargetInput, TargetJson};
use crate::db::agents;
use crate::db::audit::{self, Action, Actor};
use crate::db::targets::{self, TargetRow, TargetValues};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const MAX_NAME: usize = 200;

/// Probe parameters after defaults and validation.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Probe {
    pub protocol: String,
    pub port: Option<u16>,
    pub rounds: u32,
    pub max_ttl: u32,
    pub multipath: String,
    pub address_family: String,
}

/// Applies the contract defaults and validates the probe settings that
/// targets and ad-hoc runs have in common. `interval_s` is `None` for ad-hoc.
pub(super) fn probe(
    protocol: Option<&str>,
    port: Option<u16>,
    rounds: Option<u32>,
    max_ttl: Option<u32>,
    multipath: Option<&str>,
    address_family: Option<&str>,
    interval_s: Option<u32>,
) -> ApiResult<Probe> {
    let protocol = protocol.unwrap_or("icmp");
    if !matches!(protocol, "icmp" | "udp" | "tcp") {
        return Err(ApiError::invalid("protocol must be icmp, udp or tcp"));
    }
    match port {
        Some(0) => return Err(ApiError::invalid("port must be within 1..=65535")),
        Some(_) if protocol == "icmp" => {
            return Err(ApiError::invalid("port is not allowed for icmp"));
        }
        _ => {}
    }
    let multipath = multipath.unwrap_or("paris");
    if !matches!(multipath, "classic" | "paris" | "dublin") {
        return Err(ApiError::invalid(
            "multipath must be classic, paris or dublin",
        ));
    }
    let address_family = address_family.unwrap_or("any");
    if !matches!(address_family, "any" | "ipv4" | "ipv6") {
        return Err(ApiError::invalid(
            "address_family must be any, ipv4 or ipv6",
        ));
    }
    let rounds = rounds.unwrap_or(10);
    let max_ttl = max_ttl.unwrap_or(30);
    safety::validate_params(interval_s, rounds, max_ttl)?;
    Ok(Probe {
        protocol: protocol.to_owned(),
        port,
        rounds,
        max_ttl,
        multipath: multipath.to_owned(),
        address_family: address_family.to_owned(),
    })
}

/// Validates a target body and resolves defaults. Does not touch the
/// database; assignments are checked by [`check_agents`].
fn validate(state: &AppState, input: TargetInput) -> ApiResult<TargetValues> {
    let host = input.host.trim().to_owned();
    safety::validate_host(&host, &state.config.safety_policy())?;
    let name = match input.name.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => n.to_owned(),
        _ => host.clone(),
    };
    if name.chars().count() > MAX_NAME {
        return Err(ApiError::invalid("name must be at most 200 characters"));
    }
    let interval_s = input.interval_s.unwrap_or(60);
    let p = probe(
        input.protocol.as_deref(),
        input.port,
        input.rounds,
        input.max_ttl,
        input.multipath.as_deref(),
        input.address_family.as_deref(),
        Some(interval_s),
    )?;
    let mut agent_ids = input.agent_ids.unwrap_or_default();
    agent_ids.sort_unstable();
    agent_ids.dedup();
    let to_i32 = |v: u32| i32::try_from(v).map_err(ApiError::internal);
    Ok(TargetValues {
        name,
        host,
        protocol: p.protocol,
        port: p.port.map(i32::from),
        interval_s: to_i32(interval_s)?,
        rounds: to_i32(p.rounds)?,
        max_ttl: to_i32(p.max_ttl)?,
        multipath: p.multipath,
        address_family: p.address_family,
        all_agents: input.all_agents.unwrap_or(true),
        enabled: input.enabled.unwrap_or(true),
        agent_ids,
    })
}

/// Fails unless every assigned agent exists.
async fn check_agents(state: &AppState, ids: &[Uuid]) -> ApiResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let existing = agents::existing_ids(&state.pool, ids).await?;
    match ids.iter().find(|id| !existing.contains(id)) {
        Some(missing) => Err(ApiError::invalid(format!("unknown agent {missing}"))),
        None => Ok(()),
    }
}

/// Fails with `409 conflict` when writing the target would give an agent more
/// than [`MAX_TARGETS_PER_AGENT`] enabled targets. Disabled targets do not
/// count, so disabling one frees a slot.
async fn check_target_limit(state: &AppState, id: Uuid, v: &TargetValues) -> ApiResult<()> {
    if !v.enabled {
        return Ok(());
    }
    let limit = i64::try_from(MAX_TARGETS_PER_AGENT).unwrap_or(i64::MAX);
    match targets::first_over_limit(&state.pool, id, v.all_agents, &v.agent_ids, limit).await? {
        Some(over) => Err(ApiError::Conflict(format!(
            "agent {} would exceed {limit} targets (target_limit)",
            over.name
        ))),
        None => Ok(()),
    }
}

/// `GET /targets`.
pub(super) async fn list(State(state): State<AppState>) -> ApiResult<Json<Vec<TargetJson>>> {
    let rows = targets::list(&state.pool).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `GET /targets/{id}`.
pub(super) async fn get(
    State(state): State<AppState>,
    P(id): P<Uuid>,
) -> ApiResult<Json<TargetJson>> {
    let row = targets::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("target"))?;
    Ok(Json(row.into()))
}

async fn reload(state: &AppState, id: Uuid) -> ApiResult<TargetJson> {
    targets::get(&state.pool, id)
        .await?
        .map(Into::into)
        .ok_or_else(|| ApiError::not_found("target"))
}

/// What the audit log keeps of a target that was created or deleted.
fn summary(host: &str, protocol: &str, port: Option<i32>) -> serde_json::Value {
    json!({"host": host, "protocol": protocol, "port": port})
}

/// Locks the target for the rest of the transaction.
async fn lock(conn: &mut sqlx::PgConnection, id: Uuid) -> ApiResult<TargetRow> {
    targets::lock(conn, id)
        .await?
        .ok_or_else(|| ApiError::not_found("target"))
}

/// `POST /targets`.
pub(super) async fn create(
    State(state): State<AppState>,
    actor: Actor,
    J(input): J<TargetInput>,
) -> ApiResult<(StatusCode, Json<TargetJson>)> {
    let values = validate(&state, input)?;
    check_agents(&state, &values.agent_ids).await?;
    let id = Uuid::new_v4();
    check_target_limit(&state, id, &values).await?;
    let mut tx = state.pool.begin().await?;
    targets::insert(&mut tx, id, &values).await?;
    let details = summary(&values.host, &values.protocol, values.port);
    let subject = Some((id, values.name.as_str()));
    audit::commit(tx, &actor, Action::TargetCreated, subject, details).await?;
    state.config_changed("target_created").await?;
    Ok((StatusCode::CREATED, Json(reload(&state, id).await?)))
}

/// `PUT /targets/{id}`: replaces the whole target.
pub(super) async fn replace(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
    J(input): J<TargetInput>,
) -> ApiResult<Json<TargetJson>> {
    let values = validate(&state, input)?;
    check_agents(&state, &values.agent_ids).await?;
    check_target_limit(&state, id, &values).await?;
    let mut tx = state.pool.begin().await?;
    let before: TargetJson = lock(&mut tx, id).await?.into();
    targets::replace(&mut tx, id, &values).await?;
    let after: TargetJson = lock(&mut tx, id).await?.into();
    let subject = Some((id, after.name.as_str()));
    audit::commit_change(tx, &actor, Action::TargetUpdated, subject, &before, &after).await?;
    state.config_changed("target_updated").await?;
    Ok(Json(reload(&state, id).await?))
}

/// `DELETE /targets/{id}`.
pub(super) async fn delete(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
) -> ApiResult<StatusCode> {
    targets::delete_runs(&state.pool, id).await?;
    let mut tx = state.pool.begin().await?;
    let target = lock(&mut tx, id).await?;
    targets::delete(&mut tx, id).await?;
    let details = summary(&target.host, &target.protocol, target.port);
    let subject = Some((id, target.name.as_str()));
    audit::commit(tx, &actor, Action::TargetDeleted, subject, details).await?;
    state.config_changed("target_deleted").await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_defaults_follow_the_contract() {
        let p = probe(None, None, None, None, None, None, Some(60)).expect("defaults");
        assert_eq!(
            p,
            Probe {
                protocol: "icmp".into(),
                port: None,
                rounds: 10,
                max_ttl: 30,
                multipath: "paris".into(),
                address_family: "any".into(),
            }
        );
    }

    #[test]
    fn probe_rejects_invalid_combinations() {
        let bad = |protocol, port, rounds, ttl, mp, af, interval| {
            probe(protocol, port, rounds, ttl, mp, af, interval).is_err()
        };
        assert!(bad(Some("sctp"), None, None, None, None, None, None));
        assert!(bad(Some("icmp"), Some(80), None, None, None, None, None));
        assert!(bad(Some("tcp"), Some(0), None, None, None, None, None));
        assert!(bad(None, None, None, None, Some("weird"), None, None));
        assert!(bad(None, None, None, None, None, Some("ipx"), None));
        assert!(bad(None, None, Some(0), None, None, None, None));
        assert!(bad(None, None, Some(101), None, None, None, None));
        assert!(bad(None, None, None, Some(65), None, None, None));
        assert!(bad(None, None, None, None, None, None, Some(9)));
        assert!(!bad(
            Some("tcp"),
            Some(443),
            None,
            None,
            None,
            None,
            Some(10)
        ));
        // Ad-hoc runs have no interval.
        assert!(!bad(None, None, Some(100), Some(64), None, None, None));
    }
}
