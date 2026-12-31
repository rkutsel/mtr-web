//! Agent management endpoints.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

use super::{J, P};
use crate::api::types::{AgentJson, AgentPatch};
use crate::db::agents::{self, AgentUpdate};
use crate::db::audit::{self, Action, Actor};
use crate::error::{ApiError, ApiResult};
use crate::events::UiEvent;
use crate::state::AppState;

const MAX_NAME: usize = 100;
const MAX_LABELS: usize = 32;
const MAX_LABEL_LEN: usize = 128;

async fn load(state: &AppState, id: Uuid) -> ApiResult<AgentJson> {
    let row = agents::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("agent"))?;
    let online = state.hub.is_online(id);
    Ok(row.into_json(online))
}

/// `GET /agents`.
pub(super) async fn list(State(state): State<AppState>) -> ApiResult<Json<Vec<AgentJson>>> {
    let rows = agents::list(&state.pool).await?;
    let online = state.hub.online_ids();
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                let is_online = online.contains(&r.id);
                r.into_json(is_online)
            })
            .collect(),
    ))
}

/// `GET /agents/{id}`.
pub(super) async fn get(
    State(state): State<AppState>,
    P(id): P<Uuid>,
) -> ApiResult<Json<AgentJson>> {
    Ok(Json(load(&state, id).await?))
}

/// Validates a patch and converts it to a database update.
fn validate(patch: AgentPatch) -> ApiResult<AgentUpdate> {
    let name = match patch.name {
        Some(n) => {
            let n = n.trim().to_owned();
            if n.is_empty() || n.chars().count() > MAX_NAME {
                return Err(ApiError::invalid("name must be 1..=100 characters"));
            }
            Some(n)
        }
        None => None,
    };
    let region = match patch.region {
        Some(r) => {
            let r = r.trim().to_owned();
            if r.chars().count() > MAX_NAME {
                return Err(ApiError::invalid("region must be at most 100 characters"));
            }
            Some(r)
        }
        None => None,
    };
    let in_range = |v: Option<Option<f64>>, lo: f64, hi: f64, what: &str| match v {
        Some(Some(x)) if !(lo..=hi).contains(&x) => Err(ApiError::invalid(format!(
            "{what} must be within {lo}..={hi}"
        ))),
        other => Ok(other),
    };
    let lat = in_range(patch.lat, -90.0, 90.0, "lat")?;
    let lon = in_range(patch.lon, -180.0, 180.0, "lon")?;
    if let Some(labels) = &patch.labels {
        if labels.len() > MAX_LABELS {
            return Err(ApiError::invalid("at most 32 labels are allowed"));
        }
        if labels
            .iter()
            .any(|(k, v)| k.is_empty() || k.len() > MAX_LABEL_LEN || v.len() > MAX_LABEL_LEN)
        {
            return Err(ApiError::invalid(
                "label keys must be 1..=128 and values at most 128 bytes",
            ));
        }
    }
    if let Some(status) = &patch.status
        && !matches!(status.as_str(), "active" | "disabled")
    {
        return Err(ApiError::invalid("status must be 'active' or 'disabled'"));
    }
    Ok(AgentUpdate {
        name,
        region,
        lat,
        lon,
        labels: patch.labels,
        status: patch.status,
    })
}

/// `PATCH /agents/{id}`. Disabling an agent closes its session.
pub(super) async fn patch(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
    J(patch): J<AgentPatch>,
) -> ApiResult<Json<AgentJson>> {
    let update = validate(patch)?;
    let missing = || ApiError::not_found("agent");
    let mut tx = state.pool.begin().await?;
    let before = agents::lock_settings(&mut tx, id)
        .await?
        .ok_or_else(missing)?;
    agents::update(&mut tx, id, &update).await?;
    let after = agents::lock_settings(&mut tx, id)
        .await?
        .ok_or_else(missing)?;
    let subject = Some((id, after.name.as_str()));
    audit::commit_change(tx, &actor, Action::AgentUpdated, subject, &before, &after).await?;
    if update.status.as_deref() == Some("disabled") {
        state.hub.disconnect(id);
        state.publish_agent_status(id).await;
    }
    state.hub.publish(UiEvent::ConfigChanged {
        reason: "agent_updated".to_owned(),
    });
    Ok(Json(load(&state, id).await?))
}

/// `DELETE /agents/{id}`. Closes the session; data cascades.
pub(super) async fn delete(
    State(state): State<AppState>,
    actor: Actor,
    P(id): P<Uuid>,
) -> ApiResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    let agent = agents::lock_settings(&mut tx, id)
        .await?
        .ok_or_else(|| ApiError::not_found("agent"))?;
    agents::delete(&mut tx, id).await?;
    let subject = Some((id, agent.name.as_str()));
    audit::commit(tx, &actor, Action::AgentDeleted, subject, json!({})).await?;
    state.hub.disconnect(id);
    state.hub.publish(UiEvent::ConfigChanged {
        reason: "agent_deleted".to_owned(),
    });
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(f: impl FnOnce(&mut AgentPatch)) -> ApiResult<AgentUpdate> {
        let mut p = AgentPatch::default();
        f(&mut p);
        validate(p)
    }

    #[test]
    fn accepts_a_reasonable_patch() {
        let u = patch(|p| {
            p.name = Some("  fra-1 ".into());
            p.lat = Some(Some(50.1));
            p.lon = Some(None);
            p.status = Some("disabled".into());
        })
        .expect("valid");
        assert_eq!(u.name.as_deref(), Some("fra-1"));
        assert_eq!(u.lon, Some(None));
    }

    #[test]
    fn rejects_bad_values() {
        assert!(patch(|p| p.name = Some("  ".into())).is_err());
        assert!(patch(|p| p.name = Some("x".repeat(101))).is_err());
        assert!(patch(|p| p.lat = Some(Some(91.0))).is_err());
        assert!(patch(|p| p.lon = Some(Some(-181.0))).is_err());
        assert!(patch(|p| p.lat = Some(Some(f64::NAN))).is_err());
        assert!(patch(|p| p.status = Some("paused".into())).is_err());
        assert!(
            patch(|p| {
                p.labels = Some((0..33).map(|i| (format!("k{i}"), String::new())).collect());
            })
            .is_err()
        );
        assert!(
            patch(|p| {
                p.labels = Some([(String::new(), "v".to_owned())].into());
            })
            .is_err()
        );
    }
}
