//! Ad-hoc MTR sessions started from the UI.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use mtr_core::safety;
use mtr_proto::v1 as pb;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::targets::{Probe, probe};
use super::{J, P};
use crate::db::{agents, targets};
use crate::error::{ApiError, ApiResult};
use crate::grpc::convert::{family_to_proto, multipath_to_proto, protocol_to_proto};
use crate::hub::AdhocError;
use crate::state::AppState;

/// Most agents one request may address.
const MAX_AGENTS_PER_REQUEST: usize = 100;

/// Body of `POST /mtr`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartRequest {
    agent_ids: Vec<Uuid>,
    host: String,
    protocol: Option<String>,
    port: Option<u16>,
    rounds: Option<u32>,
    max_ttl: Option<u32>,
    multipath: Option<String>,
    address_family: Option<String>,
}

/// Outcome for one agent.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct SessionResult {
    agent_id: Uuid,
    session_id: Option<Uuid>,
    error: Option<String>,
}

/// Response of `POST /mtr`.
#[derive(Debug, Serialize)]
pub(super) struct StartResponse {
    sessions: Vec<SessionResult>,
}

impl SessionResult {
    fn started(agent_id: Uuid, session_id: Uuid) -> Self {
        Self {
            agent_id,
            session_id: Some(session_id),
            error: None,
        }
    }

    fn failed(agent_id: Uuid, error: impl Into<String>) -> Self {
        Self {
            agent_id,
            session_id: None,
            error: Some(error.into()),
        }
    }
}

/// Builds the wire request for an agent. `target` is the scheduled target whose
/// flow the trace should follow.
fn adhoc_request(
    session_id: Uuid,
    host: &str,
    p: &Probe,
    target: Option<Uuid>,
) -> pb::AdhocRequest {
    pb::AdhocRequest {
        session_id: session_id.to_string(),
        host: host.to_owned(),
        protocol: protocol_to_proto(&p.protocol).into(),
        port: p.port.map_or(0, u32::from),
        rounds: p.rounds,
        max_ttl: p.max_ttl,
        multipath: multipath_to_proto(&p.multipath).into(),
        address_family: family_to_proto(&p.address_family).into(),
        flow_key: target.map(|id| id.to_string()).unwrap_or_default(),
    }
}

/// Starts one session on one agent.
async fn start_one(state: &AppState, agent_id: Uuid, host: &str, p: &Probe) -> SessionResult {
    match agents::is_active(&state.pool, agent_id).await {
        Ok(Some(true)) => {}
        Ok(Some(false)) => return SessionResult::failed(agent_id, "agent is disabled"),
        Ok(None) => return SessionResult::failed(agent_id, "agent not found"),
        Err(err) => {
            tracing::error!(%agent_id, error = %err, "checking agent for ad-hoc run failed");
            return SessionResult::failed(agent_id, "internal error");
        }
    }
    if !state.hub.is_online(agent_id) {
        return SessionResult::failed(agent_id, "agent is offline");
    }
    // Probe the flow of the matching scheduled target, so that the live trace
    // shows the path its history describes. Without one the trace still runs.
    let target = targets::matching(
        &state.pool,
        agent_id,
        host,
        &p.protocol,
        p.port.map(i32::from),
        &p.multipath,
        &p.address_family,
    )
    .await
    .unwrap_or_else(|err| {
        tracing::warn!(%agent_id, error = %err, "looking up the target of an ad-hoc run failed");
        None
    });
    let session_id = Uuid::new_v4();
    if let Err(AdhocError::TooMany) = state.hub.start_adhoc(agent_id, session_id, p.rounds) {
        return SessionResult::failed(agent_id, AdhocError::TooMany.to_string());
    }
    let msg = pb::server_message::Msg::AdhocRequest(adhoc_request(session_id, host, p, target));
    if let Err(err) = state.hub.send(agent_id, msg).await {
        state.hub.fail_adhoc(session_id, &err.to_string());
        return SessionResult::failed(agent_id, err.to_string());
    }
    SessionResult::started(agent_id, session_id)
}

/// `POST /mtr`: starts a session on each requested agent. Failures for single
/// agents are reported in the body; the status is `429` only when every
/// agent is at its concurrency limit.
pub(super) async fn start(
    State(state): State<AppState>,
    J(req): J<StartRequest>,
) -> ApiResult<Response> {
    let mut agent_ids = req.agent_ids;
    agent_ids.sort_unstable();
    agent_ids.dedup();
    if agent_ids.is_empty() || agent_ids.len() > MAX_AGENTS_PER_REQUEST {
        return Err(ApiError::invalid(format!(
            "agent_ids must contain 1..={MAX_AGENTS_PER_REQUEST} agents"
        )));
    }
    let host = req.host.trim().to_owned();
    safety::validate_host(&host, &state.config.safety_policy())?;
    let p = probe(
        req.protocol.as_deref(),
        req.port,
        req.rounds,
        req.max_ttl,
        req.multipath.as_deref(),
        req.address_family.as_deref(),
        None,
    )?;

    let mut sessions = Vec::with_capacity(agent_ids.len());
    for agent_id in agent_ids {
        sessions.push(start_one(&state, agent_id, &host, &p).await);
    }
    let limit_msg = AdhocError::TooMany.to_string();
    let all_limited = sessions
        .iter()
        .all(|s| s.error.as_deref() == Some(limit_msg.as_str()));
    let status = if all_limited {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(StartResponse { sessions })).into_response())
}

/// `DELETE /mtr/{sid}`: cancels a session.
pub(super) async fn cancel(
    State(state): State<AppState>,
    P(session_id): P<Uuid>,
) -> ApiResult<StatusCode> {
    let (agent_id, was_running) = state
        .hub
        .cancel_adhoc(session_id)
        .ok_or_else(|| ApiError::not_found("session"))?;
    if was_running {
        let msg = pb::server_message::Msg::AdhocCancel(pb::AdhocCancel {
            session_id: session_id.to_string(),
        });
        // The agent may be gone already; the session is cancelled either way.
        if let Err(err) = state.hub.send(agent_id, msg).await {
            tracing::debug!(%agent_id, %session_id, error = %err, "ad-hoc cancel not delivered");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_request_carries_every_parameter() {
        let sid = Uuid::new_v4();
        let p = probe(
            Some("tcp"),
            Some(443),
            Some(5),
            Some(20),
            Some("dublin"),
            Some("ipv6"),
            None,
        )
        .expect("valid");
        let target = Uuid::new_v4();
        let r = adhoc_request(sid, "example.com", &p, Some(target));
        assert_eq!(r.flow_key, target.to_string());
        assert_eq!(adhoc_request(sid, "example.com", &p, None).flow_key, "");
        assert_eq!(r.session_id, sid.to_string());
        assert_eq!(r.host, "example.com");
        assert_eq!(r.protocol, pb::Protocol::Tcp as i32);
        assert_eq!(r.port, 443);
        assert_eq!(r.rounds, 5);
        assert_eq!(r.max_ttl, 20);
        assert_eq!(r.multipath, pb::MultipathStrategy::Dublin as i32);
        assert_eq!(r.address_family, pb::AddressFamily::Ipv6 as i32);
    }

    #[test]
    fn session_results_serialise_nulls() {
        let id = Uuid::nil();
        let v = serde_json::to_value(SessionResult::failed(id, "agent is offline")).expect("json");
        assert!(v["session_id"].is_null());
        assert_eq!(v["error"], "agent is offline");
        let v = serde_json::to_value(SessionResult::started(id, id)).expect("json");
        assert!(v["error"].is_null());
    }
}
