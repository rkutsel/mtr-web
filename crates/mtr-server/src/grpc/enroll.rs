//! The `Enroll` RPC: exchanges a one-time token and a CSR for a client
//! certificate.

use mtr_proto::v1 as pb;
use tonic::{Request, Response, Status};
use uuid::Uuid;

use crate::ca::CaError;
use crate::db::agents::{self, NewAgent};
use crate::db::audit::{self, Action, Actor};
use crate::db::tokens;
use crate::state::AppState;

/// Largest accepted CSR; real ones are a few hundred bytes.
pub(crate) const MAX_CSR_BYTES: usize = 8 * 1024;
const MAX_TOKEN_BYTES: usize = 256;

/// Truncates `s` to at most `max` characters.
fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// Display name for a new agent: its hostname, or a short id.
fn agent_name(hostname: &str, id: Uuid) -> String {
    if hostname.is_empty() {
        format!("agent-{}", &id.simple().to_string()[..8])
    } else {
        hostname.to_owned()
    }
}

pub(super) async fn enroll(
    state: &AppState,
    request: Request<pb::EnrollRequest>,
) -> Result<Response<pb::EnrollResponse>, Status> {
    let peer_ip = request.remote_addr().map(|a| a.ip());
    if let Some(Err(retry_after)) = peer_ip.map(|ip| state.enroll_limiter.check(ip)) {
        return Err(Status::resource_exhausted(format!(
            "too many failed enrollments, retry in {} s",
            retry_after.as_secs().max(1)
        )));
    }
    let req = request.into_inner();
    if req.token.is_empty() || req.token.len() > MAX_TOKEN_BYTES {
        return Err(Status::unauthenticated("invalid enrollment token"));
    }
    if req.csr_pem.is_empty() || req.csr_pem.len() > MAX_CSR_BYTES {
        return Err(Status::invalid_argument("missing or oversized CSR"));
    }
    let info = req.info.unwrap_or_default();
    if [
        &info.hostname,
        &info.version,
        &info.os,
        &info.arch,
        &info.region_hint,
    ]
    .iter()
    .any(|s| s.contains('\0'))
    {
        return Err(Status::invalid_argument("NUL byte in agent info"));
    }
    let hostname = clip(&info.hostname, 253);
    let version = clip(&info.version, 64);
    let os = clip(&info.os, 64);
    let arch = clip(&info.arch, 64);
    let region = clip(&info.region_hint, 100);

    let agent_id = Uuid::new_v4();
    let db_err = |err: sqlx::Error| {
        tracing::error!(error = %err, "enrollment database error");
        Status::internal("internal error")
    };

    // One transaction: a failed CSR must not burn a token use.
    let mut tx = state.ingest_pool.begin().await.map_err(db_err)?;
    let Some((token_id, token_name)) = tokens::consume(&mut tx, &tokens::hash_secret(&req.token))
        .await
        .map_err(db_err)?
    else {
        if let Some(ip) = peer_ip {
            state.enroll_limiter.record(ip);
        }
        tracing::warn!(
            ?peer_ip,
            "enrollment with an unknown, expired, revoked or used-up token"
        );
        return Err(Status::unauthenticated("invalid enrollment token"));
    };
    let issued = state
        .ca
        .issue_agent_cert(agent_id, &req.csr_pem, state.config.agent_cert_days)
        .map_err(|err| match err {
            CaError::InvalidCsr(msg) => Status::invalid_argument(format!("invalid CSR: {msg}")),
            other => {
                tracing::error!(error = %other, "issuing agent certificate failed");
                Status::internal("internal error")
            }
        })?;
    let name = agent_name(&hostname, agent_id);
    agents::insert(
        &mut tx,
        &NewAgent {
            id: agent_id,
            name: &name,
            hostname: &hostname,
            region: &region,
            version: &version,
            os: &os,
            arch: &arch,
            enrolled_with: token_id,
            cert_serial: &issued.serial,
            cert_not_after: issued.not_after,
        },
    )
    .await
    .map_err(db_err)?;
    audit::commit(
        tx,
        &Actor::other("enrolling agent", peer_ip),
        Action::AgentEnrolled,
        Some((agent_id, &name)),
        serde_json::json!({"token": token_name}),
    )
    .await
    .map_err(db_err)?;

    if let Err(err) = state.config_changed("agent_enrolled").await {
        tracing::warn!(error = %err, "propagating enrollment failed");
    }
    Ok(Response::new(pb::EnrollResponse {
        agent_id: agent_id.to_string(),
        cert_pem: issued.cert_pem,
        ca_pem: state.ca.cert_pem().to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fall_back_to_a_short_id() {
        let id = Uuid::parse_str("12345678-1234-1234-1234-123456789abc").expect("uuid");
        assert_eq!(agent_name("vm-1", id), "vm-1");
        assert_eq!(agent_name("", id), "agent-12345678");
    }

    #[test]
    fn clip_trims_and_truncates_by_chars() {
        assert_eq!(clip("  abc  ", 10), "abc");
        assert_eq!(clip("ééééé", 3), "ééé");
    }
}
