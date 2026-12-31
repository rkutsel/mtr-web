//! Shared application state handed to every HTTP handler and gRPC method.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex};

use mtr_core::safety::limits::MAX_TARGETS_PER_AGENT;
use mtr_proto::v1 as pb;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::ca::CertAuthority;
use crate::config::Config;
use crate::db;
use crate::events::{AgentStatusEvent, UiEvent};
use crate::grpc::convert;
use crate::hub::Hub;
use crate::proxy::TrustedProxies;
use crate::ratelimit::{FailureLimiter, KeyedBuckets};

/// Everything the server shares between tasks.
pub struct Shared {
    /// Postgres pool of the REST API and SSE (statement timeout, short
    /// acquire timeout). Distinct from [`Shared::ingest_pool`].
    pub pool: PgPool,
    /// Postgres pool of the agent gRPC endpoint (sessions, ingest, enrol).
    pub ingest_pool: PgPool,
    /// Bounds the concurrently running heavy queries (`/series`, `/paths`).
    pub heavy: Semaphore,
    /// Short-lived cache of `/paths` answers.
    pub paths_cache: crate::api::PathsCache,
    /// Proxies whose `X-Forwarded-*` headers are believed.
    pub trusted_proxies: TrustedProxies,
    /// `Renew` requests per agent (1 per minute).
    pub renew_limiter: KeyedBuckets<Uuid>,
    /// Session messages per agent (sustained 200/s, burst 400).
    pub message_limiter: KeyedBuckets<Uuid>,
    /// Lets logout end the SSE streams of that session at once.
    pub session_watch: Arc<SessionWatch>,
    /// Effective configuration.
    pub config: Config,
    /// The internal CA.
    pub ca: CertAuthority,
    /// Live sessions, ad-hoc runs and the UI event bus.
    pub hub: Hub,
    /// Cancelled on shutdown; ends SSE streams and gRPC sessions.
    pub shutdown: CancellationToken,
    /// Per-IP limiter of login attempts.
    pub login_limiter: FailureLimiter,
    /// Bounds how many failed sign-ins the audit table takes in total.
    pub audit_failures: KeyedBuckets<()>,
    /// Per-IP limiter of enrollments with an invalid token.
    pub enroll_limiter: FailureLimiter,
    /// A valid hash verified for unknown users, so that login timing does not
    /// reveal whether a username exists.
    pub dummy_hash: String,
}

/// Cheaply clonable handle to [`Shared`].
#[derive(Clone)]
pub struct AppState(Arc<Shared>);

impl AppState {
    /// Wraps the shared state.
    pub fn new(shared: Shared) -> Self {
        Self(Arc::new(shared))
    }

    /// Called after any change to agents or targets: bumps every agent's
    /// config version, tells the UIs to refetch and pushes the new full
    /// config to each connected agent.
    ///
    /// # Errors
    /// Database failures while bumping versions. Delivery failures to
    /// individual agents are logged, not returned: the agent receives the
    /// config on its next connect anyway.
    pub async fn config_changed(&self, reason: &str) -> Result<(), sqlx::Error> {
        db::agents::bump_all_config_versions(&self.ingest_pool).await?;
        self.hub.publish(UiEvent::ConfigChanged {
            reason: reason.to_owned(),
        });
        let online: Vec<Uuid> = self.hub.online_ids().into_iter().collect();
        let pushes = online.into_iter().map(|id| async move {
            if let Err(err) = self.push_config(id).await {
                tracing::warn!(agent_id = %id, error = %err, "pushing config update failed");
            }
        });
        futures::future::join_all(pushes).await;
        Ok(())
    }

    /// Sends the agent its full desired state.
    ///
    /// # Errors
    /// A database failure or a closed session.
    pub async fn push_config(&self, agent_id: Uuid) -> anyhow::Result<()> {
        let update = self.build_config_update(agent_id).await?;
        self.hub
            .send(agent_id, pb::server_message::Msg::ConfigUpdate(update))
            .await?;
        Ok(())
    }

    /// Builds the full [`pb::ConfigUpdate`] for an agent.
    ///
    /// # Errors
    /// A database failure, or the agent no longer exists.
    pub async fn build_config_update(&self, agent_id: Uuid) -> anyhow::Result<pb::ConfigUpdate> {
        let version = db::agents::config_version(&self.ingest_pool, agent_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("agent {agent_id} does not exist"))?;
        let limit = i64::try_from(MAX_TARGETS_PER_AGENT).unwrap_or(i64::MAX);
        // One extra row tells whether the safety-net truncation kicks in.
        let mut targets = db::targets::for_agent(&self.ingest_pool, agent_id, limit + 1).await?;
        if targets.len() > MAX_TARGETS_PER_AGENT {
            tracing::warn!(
                %agent_id,
                limit = MAX_TARGETS_PER_AGENT,
                "agent has more enabled targets than the limit; the config update was truncated"
            );
            targets.truncate(MAX_TARGETS_PER_AGENT);
        }
        Ok(pb::ConfigUpdate {
            version: u64::try_from(version).unwrap_or_default(),
            targets: targets.iter().map(convert::target_to_proto).collect(),
            settings: Some(pb::AgentSettings {
                retention_days: self.config.agent_retention_days,
                confirm_runs: self.config.confirm_runs,
                allow_private_targets: self.config.allow_private_targets,
            }),
        })
    }

    /// Publishes the agent's current online status to UI subscribers.
    pub async fn publish_agent_status(&self, agent_id: Uuid) {
        match db::agents::status(&self.ingest_pool, agent_id).await {
            Ok(Some(row)) => {
                let online = self.hub.is_online(agent_id);
                // Only real changes reach the UIs.
                if self
                    .hub
                    .status_changed(agent_id, online, row.outbox_backlog)
                {
                    self.hub.publish(UiEvent::AgentStatus(AgentStatusEvent {
                        agent_id,
                        online,
                        last_seen_at: row.last_seen_at,
                        version: row.version,
                        outbox_backlog: row.outbox_backlog,
                    }));
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(%agent_id, error = %err, "reading agent status failed");
            }
        }
    }
}

/// Per-session cancellation tokens: SSE streams subscribe with the hash of
/// their session token; logout, a password change and disabling cancel it.
#[derive(Debug, Default)]
pub struct SessionWatch {
    tokens: Mutex<HashMap<Vec<u8>, (CancellationToken, usize)>>,
}

/// Held by an SSE stream while it watches its session.
#[derive(Debug)]
pub struct SessionGuard {
    watch: Arc<SessionWatch>,
    hash: Vec<u8>,
    /// Cancelled when the session ends.
    pub token: CancellationToken,
}

impl SessionWatch {
    /// Starts watching the session with this token hash.
    pub fn subscribe(self: &Arc<Self>, hash: &[u8]) -> SessionGuard {
        let mut map = self.lock();
        let entry = map
            .entry(hash.to_vec())
            .or_insert_with(|| (CancellationToken::new(), 0));
        entry.1 += 1;
        SessionGuard {
            watch: Arc::clone(self),
            hash: hash.to_vec(),
            token: entry.0.clone(),
        }
    }

    /// Ends every stream of the session (logout, password change, disabled user).
    pub fn end(&self, hash: &[u8]) {
        if let Some((token, _)) = self.lock().remove(hash) {
            token.cancel();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<u8>, (CancellationToken, usize)>> {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.token.is_cancelled() {
            return; // `end` already dropped the entry
        }
        let mut map = self.watch.lock();
        if let Some(entry) = map.get_mut(&self.hash) {
            entry.1 = entry.1.saturating_sub(1);
            if entry.1 == 0 {
                map.remove(&self.hash);
            }
        }
    }
}

impl Deref for AppState {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.0
    }
}
