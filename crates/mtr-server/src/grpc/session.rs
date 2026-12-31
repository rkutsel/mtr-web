//! The `Session` stream: one long-lived bidirectional stream per agent.

use std::net::IpAddr;
use std::time::Duration;

use mtr_proto::v1 as pb;
use pb::agent_message::Msg;
use tonic::{Status, Streaming};
use uuid::Uuid;

use super::enroll::MAX_CSR_BYTES;
use super::ingest::{
    self, IngestError, MAX_REASON_CHARS, MAX_REJECTED, MAX_TEXT_LEN, truncate_chars,
};
use crate::api::types::RejectedTargetJson;
use crate::db::agents::{self, Connected};
use crate::events::{AgentStatusEvent, UiEvent};
use crate::hub::{Conn, OutTx};
use crate::state::AppState;

/// How long a new stream may take to send `Hello`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// A session without any message (agents heartbeat every 15 s or so) for this
/// long is considered dead.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs one agent session to completion. Authentication has already
/// happened; `agent_id` comes from the verified certificate.
pub(super) async fn run(
    state: AppState,
    agent_id: Uuid,
    peer_ip: Option<IpAddr>,
    mut inbound: Streaming<pb::AgentMessage>,
    tx: OutTx,
) {
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, inbound.message()).await {
        Ok(Ok(Some(pb::AgentMessage {
            msg: Some(Msg::Hello(hello)),
        }))) => hello,
        Ok(Ok(_)) => {
            let _ = tx
                .send(Err(Status::invalid_argument("first message must be Hello")))
                .await;
            return;
        }
        Ok(Err(err)) => {
            tracing::debug!(%agent_id, error = %err, "session ended before Hello");
            return;
        }
        Err(_) => {
            let _ = tx
                .send(Err(Status::deadline_exceeded("no Hello received")))
                .await;
            return;
        }
    };

    let Some(conn) = start(&state, agent_id, peer_ip, &hello, &tx).await else {
        return;
    };
    tracing::info!(%agent_id, ?peer_ip, "agent session started");

    event_loop(&state, &conn, &mut inbound).await;

    // Only the connection that is still registered owns the agent's status:
    // a replacement session has already marked it connected.
    if state.hub.unregister(agent_id, conn.id()) {
        if let Err(err) = agents::mark_disconnected(&state.ingest_pool, agent_id).await {
            tracing::warn!(%agent_id, error = %err, "marking agent disconnected failed");
        }
        state.publish_agent_status(agent_id).await;
        state.hub.finish_agent_adhoc(agent_id, "agent disconnected");
    }
    tracing::info!(%agent_id, "agent session ended");
}

/// Records the connection, registers it and sends `Welcome` plus the full
/// config. `None` when the session cannot proceed.
async fn start(
    state: &AppState,
    agent_id: Uuid,
    peer_ip: Option<IpAddr>,
    hello: &pb::Hello,
    tx: &OutTx,
) -> Option<std::sync::Arc<Conn>> {
    let mut info = hello.info.clone().unwrap_or_default();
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
        let _ = tx
            .send(Err(Status::invalid_argument("NUL byte in agent info")))
            .await;
        return None;
    }
    for field in [
        &mut info.hostname,
        &mut info.version,
        &mut info.os,
        &mut info.arch,
        &mut info.region_hint,
    ] {
        *field = truncate_chars(field, MAX_TEXT_LEN);
    }
    let ip = peer_ip.map(|ip| ip.to_string()).unwrap_or_default();
    let connected = Connected {
        ip: &ip,
        hostname: info.hostname.trim(),
        version: info.version.trim(),
        os: info.os.trim(),
        arch: info.arch.trim(),
        region_hint: info.region_hint.trim(),
        config_version: i64::try_from(hello.config_version).unwrap_or_default(),
    };
    let last_seq = match agents::mark_connected(&state.ingest_pool, agent_id, &connected).await {
        Ok(Some(seq)) => seq,
        Ok(None) => {
            let _ = tx
                .send(Err(Status::permission_denied("unknown or disabled agent")))
                .await;
            return None;
        }
        Err(err) => {
            tracing::error!(%agent_id, error = %err, "marking agent connected failed");
            let _ = tx
                .send(Err(Status::unavailable("database unavailable")))
                .await;
            return None;
        }
    };
    let conn = state.hub.register(agent_id, tx.clone());

    let welcome = pb::server_message::Msg::Welcome(pb::Welcome {
        agent_id: agent_id.to_string(),
        server_time_ms: chrono::Utc::now().timestamp_millis(),
        last_seq: u64::try_from(last_seq).unwrap_or_default(),
    });
    let config = match state.build_config_update(agent_id).await {
        Ok(c) => c,
        Err(err) => {
            tracing::error!(%agent_id, error = %err, "building initial config failed");
            conn.fail(Status::unavailable("cannot build config")).await;
            cleanup_failed_start(state, &conn).await;
            return None;
        }
    };
    if conn.send(welcome).await.is_err()
        || conn
            .send(pb::server_message::Msg::ConfigUpdate(config))
            .await
            .is_err()
    {
        cleanup_failed_start(state, &conn).await;
        return None;
    }
    state.publish_agent_status(agent_id).await;
    Some(conn)
}

async fn cleanup_failed_start(state: &AppState, conn: &Conn) {
    if state.hub.unregister(conn.agent_id(), conn.id()) {
        if let Err(err) = agents::mark_disconnected(&state.ingest_pool, conn.agent_id()).await {
            tracing::warn!(error = %err, "marking agent disconnected failed");
        }
        state.publish_agent_status(conn.agent_id()).await;
    }
}

async fn event_loop(state: &AppState, conn: &Conn, inbound: &mut Streaming<pb::AgentMessage>) {
    loop {
        let message = tokio::select! {
            () = conn.cancelled().cancelled() => {
                // Replaced, disabled or deleted; tell the agent why if we can.
                conn.fail(Status::aborted("session closed by server")).await;
                return;
            }
            () = state.shutdown.cancelled() => {
                conn.fail(Status::unavailable("server shutting down")).await;
                return;
            }
            r = tokio::time::timeout(IDLE_TIMEOUT, inbound.message()) => r,
        };
        let msg = match message {
            Ok(Ok(Some(m))) => m,
            Ok(Ok(None)) => return,
            Ok(Err(err)) => {
                tracing::debug!(agent_id = %conn.agent_id(), error = %err, "session stream error");
                return;
            }
            Err(_) => {
                tracing::warn!(agent_id = %conn.agent_id(), "session idle timeout");
                return;
            }
        };
        if !state.message_limiter.try_take(&conn.agent_id()) {
            tracing::warn!(agent_id = %conn.agent_id(), "agent exceeds the message rate limit");
            conn.fail(Status::resource_exhausted("too many messages"))
                .await;
            return;
        }
        if !handle(state, conn, msg).await {
            return;
        }
    }
}

/// Handles one message; `false` ends the session.
async fn handle(state: &AppState, conn: &Conn, message: pb::AgentMessage) -> bool {
    let agent_id = conn.agent_id();
    match message.msg {
        None => true,
        Some(Msg::Hello(_)) => {
            conn.fail(Status::invalid_argument("unexpected second Hello"))
                .await;
            false
        }
        Some(Msg::Heartbeat(hb)) => {
            let backlog = i64::try_from(hb.outbox_backlog).unwrap_or(i64::MAX);
            match agents::heartbeat(&state.ingest_pool, agent_id, backlog).await {
                Ok(Some(row)) => {
                    // Heartbeats only reach the UI when the backlog bucket moves.
                    if state.hub.status_changed(agent_id, true, row.outbox_backlog) {
                        state.hub.publish(UiEvent::AgentStatus(AgentStatusEvent {
                            agent_id,
                            online: true,
                            last_seen_at: row.last_seen_at,
                            version: row.version,
                            outbox_backlog: row.outbox_backlog,
                        }));
                    }
                }
                Ok(None) => {
                    conn.fail(Status::permission_denied("unknown or disabled agent"))
                        .await;
                    return false;
                }
                Err(err) => tracing::warn!(%agent_id, error = %err, "recording heartbeat failed"),
            }
            true
        }
        Some(Msg::ConfigAck(ack)) => {
            let rejected: Vec<RejectedTargetJson> = ack
                .rejected
                .into_iter()
                .take(MAX_REJECTED)
                .map(|r| RejectedTargetJson {
                    target_id: truncate_chars(&r.target_id, MAX_REASON_CHARS),
                    reason: truncate_chars(&r.reason, MAX_REASON_CHARS),
                })
                .filter(|r| !r.target_id.contains('\0') && !r.reason.contains('\0'))
                .collect();
            let version = i64::try_from(ack.version).unwrap_or_default();
            match agents::config_acked(&state.ingest_pool, agent_id, version, &rejected).await {
                Ok(()) => state.hub.publish(UiEvent::ConfigChanged {
                    reason: "agent_config_applied".to_owned(),
                }),
                Err(err) => tracing::warn!(%agent_id, error = %err, "recording config ack failed"),
            }
            true
        }
        Some(Msg::Outbox(batch)) => match ingest::ingest(state, agent_id, &batch.events).await {
            Ok(Some(done)) => conn
                .send(pb::server_message::Msg::OutboxAck(pb::OutboxAck {
                    up_to_seq: done.ack_seq,
                }))
                .await
                .is_ok(),
            Ok(None) => true,
            Err(IngestError::Invalid(status)) => {
                tracing::warn!(%agent_id, error = %status.message(), "rejecting invalid outbox batch");
                conn.fail(status).await;
                false
            }
            Err(IngestError::Db(err)) => {
                // Not acknowledging makes the agent resend after reconnecting.
                tracing::error!(%agent_id, error = %err, "ingesting outbox batch failed");
                conn.fail(Status::unavailable("could not store events"))
                    .await;
                false
            }
        },
        Some(Msg::AdhocUpdate(update)) => {
            state.hub.adhoc_update(agent_id, &update);
            true
        }
        Some(Msg::QueryResponse(resp)) => {
            if !conn.complete_query(resp) {
                tracing::debug!(%agent_id, "query response nobody waits for");
            }
            true
        }
        Some(Msg::RenewRequest(req)) => {
            if !state.renew_limiter.try_take(&agent_id) {
                tracing::warn!(%agent_id, "certificate renewal rate limit exceeded");
                conn.fail(Status::resource_exhausted("renewal requested too often"))
                    .await;
                return false;
            }
            let response = renew(state, agent_id, &req).await;
            conn.send(pb::server_message::Msg::RenewResponse(response))
                .await
                .is_ok()
        }
    }
}

async fn renew(state: &AppState, agent_id: Uuid, req: &pb::RenewRequest) -> pb::RenewResponse {
    let fail = |msg: &str| pb::RenewResponse {
        cert_pem: String::new(),
        error: msg.to_owned(),
    };
    if req.csr_pem.is_empty() || req.csr_pem.len() > MAX_CSR_BYTES {
        return fail("missing or oversized CSR");
    }
    match agents::is_active(&state.ingest_pool, agent_id).await {
        Ok(Some(true)) => {}
        Ok(_) => return fail("agent is not active"),
        Err(err) => {
            tracing::error!(%agent_id, error = %err, "renewal status check failed");
            return fail("internal error");
        }
    }
    let issued =
        match state
            .ca
            .issue_agent_cert(agent_id, &req.csr_pem, state.config.agent_cert_days)
        {
            Ok(c) => c,
            Err(crate::ca::CaError::InvalidCsr(msg)) => {
                return fail(&format!("invalid CSR: {msg}"));
            }
            Err(err) => {
                tracing::error!(%agent_id, error = %err, "renewing certificate failed");
                return fail("internal error");
            }
        };
    if let Err(err) = agents::set_pending_certificate(
        &state.ingest_pool,
        agent_id,
        &issued.serial,
        issued.not_after,
    )
    .await
    {
        tracing::error!(%agent_id, error = %err, "storing renewed certificate failed");
        return fail("internal error");
    }
    tracing::info!(%agent_id, serial = %issued.serial, "agent certificate issued, pending first use");
    pb::RenewResponse {
        cert_pem: issued.cert_pem,
        error: String::new(),
    }
}
