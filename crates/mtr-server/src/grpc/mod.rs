//! The agent-facing gRPC service.
//!
//! `Enroll` works over server-side TLS only; `Session` additionally requires
//! a client certificate issued by the internal CA, whose URI SAN identifies
//! the agent and whose serial must match the one stored for it.

pub mod convert;
mod enroll;
pub mod ingest;
mod session;

use mtr_proto::v1 as pb;
use mtr_proto::v1::agent_service_server::AgentService;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};
use uuid::Uuid;

use crate::db::agents;
use crate::state::AppState;

pub use pb::agent_service_server::AgentServiceServer;

/// Largest inbound gRPC message the server decodes.
pub const MAX_DECODING_MESSAGE_SIZE: usize = 4 * 1024 * 1024;
/// Token-bucket burst of Session messages per agent.
pub const MESSAGE_BURST: u32 = 400;
/// Sustained Session messages per second per agent.
pub const MESSAGE_RATE_PER_S: u32 = 200;

/// Implementation of the `AgentService` RPCs.
#[derive(Clone)]
pub struct AgentApi {
    state: AppState,
}

impl AgentApi {
    /// Creates the service over the shared state.
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    /// Establishes who is calling from the peer certificate. Every failure
    /// is reported identically so that callers learn nothing about why.
    async fn authenticate<T>(&self, request: &Request<T>) -> Result<Uuid, Status> {
        let denied = || Status::permission_denied("client certificate rejected");
        let certs = request.peer_certs().ok_or_else(|| {
            tracing::warn!(peer = ?request.remote_addr(), "session without client certificate");
            denied()
        })?;
        let leaf = certs.first().ok_or_else(denied)?;
        let identity = self.state.ca.verify_client_cert(leaf.as_ref()).map_err(|err| {
            tracing::warn!(peer = ?request.remote_addr(), error = %err, "client certificate rejected");
            denied()
        })?;
        let info = agents::auth_info(&self.state.ingest_pool, identity.agent_id)
            .await
            .map_err(|err| {
                tracing::error!(error = %err, "agent lookup failed");
                Status::unavailable("database unavailable")
            })?
            .ok_or_else(denied)?;
        if info.cert_serial != identity.serial || info.status != "active" {
            tracing::warn!(agent_id = %identity.agent_id, "stale certificate or inactive agent");
            return Err(denied());
        }
        Ok(identity.agent_id)
    }
}

#[tonic::async_trait]
impl AgentService for AgentApi {
    async fn enroll(
        &self,
        request: Request<pb::EnrollRequest>,
    ) -> Result<Response<pb::EnrollResponse>, Status> {
        enroll::enroll(&self.state, request).await
    }

    type SessionStream = ReceiverStream<Result<pb::ServerMessage, Status>>;

    async fn session(
        &self,
        request: Request<Streaming<pb::AgentMessage>>,
    ) -> Result<Response<Self::SessionStream>, Status> {
        let agent_id = self.authenticate(&request).await?;
        let peer_ip = request.remote_addr().map(|a| a.ip());
        let inbound = request.into_inner();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(session::run(
            self.state.clone(),
            agent_id,
            peer_ip,
            inbound,
            tx,
        ));
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
