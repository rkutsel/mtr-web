//! In-memory live state: connected agent sessions, in-flight queries,
//! ad-hoc MTR sessions and the UI event bus.
//!
//! The hub never touches the database; callers combine it with the data
//! layer. All locks are plain `std` mutexes held only for short, non-async
//! critical sections.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mtr_proto::v1 as pb;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tonic::Status;
use uuid::Uuid;

use crate::api::types::HopStatJson;
use crate::events::{AdhocUpdateJson, UiEvent};
use crate::grpc::ingest::{MAX_ADDR_LEN, MAX_HOPS, MAX_TEXT_LEN, truncate_chars};

/// Sender half of an agent's outgoing Session stream.
pub type OutTx = mpsc::Sender<Result<pb::ServerMessage, Status>>;

/// How long a send waits for room in a slow agent's stream before giving up.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Capacity of the fleet event bus.
const EVENT_BUS_CAPACITY: usize = 1024;
/// Capacity of one ad-hoc update channel.
const ADHOC_BUS_CAPACITY: usize = 64;
/// Finished ad-hoc sessions stay readable for this long.
pub const ADHOC_RETENTION: Duration = Duration::from_secs(300);
/// An ad-hoc session that never finishes is failed after this long.
pub const ADHOC_MAX_AGE: Duration = Duration::from_secs(900);

/// Why a message could not be delivered to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// No live session.
    #[error("agent is offline")]
    Offline,
    /// The session is closing or too slow to accept the message.
    #[error("agent session is not accepting messages")]
    Unavailable,
}

/// Why a query to an agent failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// No live session (or it ended while waiting).
    #[error("agent is offline")]
    Offline,
    /// No answer within the deadline.
    #[error("agent did not answer in time")]
    Timeout,
    /// The agent answered with an error.
    #[error("agent error: {0}")]
    Agent(String),
}

/// Why an ad-hoc session could not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdhocError {
    /// The agent already runs the maximum number of concurrent sessions.
    #[error("the agent already runs the maximum number of ad-hoc sessions")]
    TooMany,
}

/// One live agent Session.
#[derive(Debug)]
pub struct Conn {
    id: Uuid,
    agent_id: Uuid,
    tx: OutTx,
    cancel: CancellationToken,
    pending: Mutex<HashMap<String, oneshot::Sender<pb::QueryResponse>>>,
}

impl Conn {
    /// Unique id of this connection (not the agent id).
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The agent behind the connection.
    pub fn agent_id(&self) -> Uuid {
        self.agent_id
    }

    /// Cancelled when the connection must end (replaced, disabled, shutdown).
    pub fn cancelled(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Queues a message for the agent.
    ///
    /// # Errors
    /// [`SendError::Unavailable`] when the stream is closed or full for too
    /// long.
    pub async fn send(&self, msg: pb::server_message::Msg) -> Result<(), SendError> {
        self.tx
            .send_timeout(Ok(pb::ServerMessage { msg: Some(msg) }), SEND_TIMEOUT)
            .await
            .map_err(|_| SendError::Unavailable)
    }

    /// Ends the stream with an error status.
    pub async fn fail(&self, status: Status) {
        // Best effort: the receiver may already be gone.
        let _ = self.tx.send_timeout(Err(status), SEND_TIMEOUT).await;
        self.cancel.cancel();
    }

    /// Hands a query response to its waiting request. Returns whether anyone
    /// was waiting.
    pub fn complete_query(&self, resp: pb::QueryResponse) -> bool {
        let waiter = lock(&self.pending).remove(&resp.request_id);
        match waiter {
            Some(tx) => tx.send(resp).is_ok(),
            None => false,
        }
    }

    fn close(&self) {
        self.cancel.cancel();
        lock(&self.pending).clear();
    }
}

struct AdhocSession {
    agent_id: Uuid,
    latest: AdhocUpdateJson,
    tx: broadcast::Sender<AdhocUpdateJson>,
    started: Instant,
    done_at: Option<Instant>,
}

impl AdhocSession {
    fn finish(&mut self, error: Option<String>, now: Instant) {
        if self.done_at.is_some() {
            return;
        }
        self.latest.done = true;
        if error.is_some() {
            self.latest.error = error;
        }
        self.done_at = Some(now);
        // No receivers is fine: the update is still kept as `latest`.
        let _ = self.tx.send(self.latest.clone());
    }
}

#[derive(Default)]
struct Inner {
    conns: HashMap<Uuid, Arc<Conn>>,
    adhoc: HashMap<Uuid, AdhocSession>,
}

/// Live state shared by the gRPC and HTTP sides.
pub struct Hub {
    inner: Mutex<Inner>,
    events: broadcast::Sender<Arc<SerializedEvent>>,
    serializations: AtomicU64,
    /// Last published `(online, backlog bucket)` per agent.
    status_gate: Mutex<HashMap<Uuid, (bool, u8)>>,
}

/// A UI event serialised once at publish time; subscribers share it.
#[derive(Debug)]
pub struct SerializedEvent {
    /// The SSE `event:` name.
    pub name: &'static str,
    /// The JSON payload.
    pub data: String,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding the lock cannot leave these maps in a state that
    // is unsafe to read, so keep serving.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hub {
    /// An empty hub.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            events: broadcast::channel(EVENT_BUS_CAPACITY).0,
            serializations: AtomicU64::new(0),
            status_gate: Mutex::new(HashMap::new()),
        }
    }

    // --- connections -------------------------------------------------------

    /// Registers a new session for an agent. A previous session of the same
    /// agent is cancelled: the newest connection wins, and the ad-hoc sessions
    /// that ran over the old connection are failed (the agent will never
    /// report on them again) so they neither hold the concurrency slots nor
    /// leave SSE clients hanging.
    pub fn register(&self, agent_id: Uuid, tx: OutTx) -> Arc<Conn> {
        let conn = Arc::new(Conn {
            id: Uuid::new_v4(),
            agent_id,
            tx,
            cancel: CancellationToken::new(),
            pending: Mutex::new(HashMap::new()),
        });
        let previous = {
            let mut inner = lock(&self.inner);
            let previous = inner.conns.insert(agent_id, Arc::clone(&conn));
            if previous.is_some() {
                // Same critical section as the swap: no ad-hoc session of the
                // new connection can exist yet.
                let now = Instant::now();
                for s in inner.adhoc.values_mut().filter(|s| s.agent_id == agent_id) {
                    s.finish(Some("agent reconnected".to_owned()), now);
                }
            }
            previous
        };
        if let Some(old) = previous {
            old.close();
        }
        conn
    }

    /// Removes a session. Returns `false` when it was already replaced by a
    /// newer one, in which case the caller must not mark the agent offline.
    pub fn unregister(&self, agent_id: Uuid, conn_id: Uuid) -> bool {
        let removed = {
            let mut inner = lock(&self.inner);
            match inner.conns.get(&agent_id) {
                Some(c) if c.id == conn_id => inner.conns.remove(&agent_id),
                _ => None,
            }
        };
        match removed {
            Some(conn) => {
                conn.close();
                true
            }
            None => false,
        }
    }

    /// The live session of an agent.
    pub fn conn(&self, agent_id: Uuid) -> Option<Arc<Conn>> {
        lock(&self.inner).conns.get(&agent_id).cloned()
    }

    /// Whether the agent has a live session.
    pub fn is_online(&self, agent_id: Uuid) -> bool {
        lock(&self.inner).conns.contains_key(&agent_id)
    }

    /// Ids of all agents with a live session.
    pub fn online_ids(&self) -> HashSet<Uuid> {
        lock(&self.inner).conns.keys().copied().collect()
    }

    /// Sends a message to an agent.
    ///
    /// # Errors
    /// [`SendError::Offline`] without a live session.
    pub async fn send(
        &self,
        agent_id: Uuid,
        msg: pb::server_message::Msg,
    ) -> Result<(), SendError> {
        let conn = self.conn(agent_id).ok_or(SendError::Offline)?;
        conn.send(msg).await
    }

    /// Asks the agent's session to end (disabled or deleted agents).
    pub fn disconnect(&self, agent_id: Uuid) {
        if let Some(conn) = self.conn(agent_id) {
            conn.cancel.cancel();
        }
    }

    /// Ends every session (server shutdown).
    pub fn disconnect_all(&self) {
        let conns: Vec<_> = lock(&self.inner).conns.values().cloned().collect();
        for c in conns {
            c.cancel.cancel();
        }
    }

    // --- queries -----------------------------------------------------------

    /// Fetches run details from an agent's local database.
    ///
    /// # Errors
    /// [`QueryError::Offline`], [`QueryError::Timeout`] or the agent's error.
    pub async fn query_runs(
        &self,
        agent_id: Uuid,
        query: pb::RunsQuery,
        timeout: Duration,
    ) -> Result<Vec<pb::RunDetail>, QueryError> {
        let conn = self.conn(agent_id).ok_or(QueryError::Offline)?;
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        lock(&conn.pending).insert(request_id.clone(), tx);
        let msg = pb::server_message::Msg::QueryRequest(pb::QueryRequest {
            request_id: request_id.clone(),
            query: Some(pb::query_request::Query::Runs(query)),
        });
        if conn.send(msg).await.is_err() {
            lock(&conn.pending).remove(&request_id);
            return Err(QueryError::Offline);
        }
        let answer = tokio::time::timeout(timeout, rx).await;
        match answer {
            Ok(Ok(resp)) if resp.error.is_empty() => Ok(resp.runs),
            Ok(Ok(resp)) => Err(QueryError::Agent(resp.error)),
            // The sender was dropped: the session ended while we waited.
            Ok(Err(_)) => Err(QueryError::Offline),
            Err(_) => {
                lock(&conn.pending).remove(&request_id);
                Err(QueryError::Timeout)
            }
        }
    }

    // --- UI events ---------------------------------------------------------

    /// Publishes an event to every UI subscriber.
    ///
    /// The event is serialised once here, however many subscribers there are.
    pub fn publish(&self, event: UiEvent) {
        if self.events.receiver_count() == 0 {
            return;
        }
        self.serializations.fetch_add(1, Ordering::Relaxed);
        let serialized = Arc::new(SerializedEvent {
            name: event.name(),
            data: event.data(),
        });
        // Nobody listening is fine.
        let _ = self.events.send(serialized);
    }

    /// Subscribes to the fleet event stream.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<SerializedEvent>> {
        self.events.subscribe()
    }

    /// How many events have been serialised so far (tests).
    pub fn serialization_count(&self) -> u64 {
        self.serializations.load(Ordering::Relaxed)
    }

    /// Records the status about to be published for `agent_id` and returns
    /// whether it differs from the last published one: the online state
    /// flipped or the backlog moved to a different bucket.
    pub fn status_changed(&self, agent_id: Uuid, online: bool, backlog: i64) -> bool {
        let bucket = match backlog {
            ..=0 => 0u8,
            1..=99 => 1,
            100..=999 => 2,
            _ => 3,
        };
        let mut gate = lock(&self.status_gate);
        let next = (online, bucket);
        if gate.get(&agent_id) == Some(&next) {
            return false;
        }
        gate.insert(agent_id, next);
        true
    }

    // --- ad-hoc sessions ---------------------------------------------------

    /// Registers a new ad-hoc session for an agent, enforcing the concurrency
    /// limit atomically.
    ///
    /// # Errors
    /// [`AdhocError::TooMany`] at the limit.
    pub fn start_adhoc(
        &self,
        agent_id: Uuid,
        session_id: Uuid,
        total_rounds: u32,
    ) -> Result<(), AdhocError> {
        let mut inner = lock(&self.inner);
        let running = inner
            .adhoc
            .values()
            .filter(|s| s.agent_id == agent_id && s.done_at.is_none())
            .count();
        if running >= mtr_core::safety::limits::MAX_ADHOC_CONCURRENT_PER_AGENT {
            return Err(AdhocError::TooMany);
        }
        inner.adhoc.insert(
            session_id,
            AdhocSession {
                agent_id,
                latest: AdhocUpdateJson {
                    session_id,
                    agent_id,
                    round: 0,
                    total_rounds,
                    resolved_ip: None,
                    hops: Vec::new(),
                    done: false,
                    error: None,
                },
                tx: broadcast::channel(ADHOC_BUS_CAPACITY).0,
                started: Instant::now(),
                done_at: None,
            },
        );
        Ok(())
    }

    /// Applies an update reported by an agent. Updates for unknown sessions,
    /// sessions of other agents and finished sessions are ignored.
    pub fn adhoc_update(&self, agent_id: Uuid, update: &pb::AdhocUpdate) {
        let Ok(session_id) = update.session_id.parse::<Uuid>() else {
            return;
        };
        let mut inner = lock(&self.inner);
        let Some(s) = inner.adhoc.get_mut(&session_id) else {
            return;
        };
        if s.agent_id != agent_id || s.done_at.is_some() {
            return;
        }
        let error = (!update.error.is_empty()).then(|| truncate_chars(&update.error, MAX_TEXT_LEN));
        let resolved_ip = if update.resolved_ip.is_empty() {
            s.latest.resolved_ip.take()
        } else {
            Some(truncate_chars(&update.resolved_ip, MAX_ADDR_LEN))
        };
        s.latest = AdhocUpdateJson {
            session_id,
            agent_id,
            round: update.round,
            total_rounds: s.latest.total_rounds,
            resolved_ip,
            hops: update
                .hops
                .iter()
                .take(MAX_HOPS)
                .map(HopStatJson::from)
                .collect(),
            done: update.done || error.is_some(),
            error,
        };
        if s.latest.done {
            s.done_at = Some(Instant::now());
        }
        let _ = s.tx.send(s.latest.clone());
    }

    /// The latest update of a session plus a receiver for the following ones,
    /// obtained atomically so no update is missed.
    pub fn subscribe_adhoc(
        &self,
        session_id: Uuid,
    ) -> Option<(AdhocUpdateJson, broadcast::Receiver<AdhocUpdateJson>)> {
        let inner = lock(&self.inner);
        let s = inner.adhoc.get(&session_id)?;
        Some((s.latest.clone(), s.tx.subscribe()))
    }

    /// The agent running a session, and whether it is still running.
    pub fn adhoc_info(&self, session_id: Uuid) -> Option<(Uuid, bool)> {
        let inner = lock(&self.inner);
        let s = inner.adhoc.get(&session_id)?;
        Some((s.agent_id, s.done_at.is_none()))
    }

    /// Marks a session done (user cancellation). Returns the agent and whether
    /// the session was still running, or `None` for unknown sessions.
    pub fn cancel_adhoc(&self, session_id: Uuid) -> Option<(Uuid, bool)> {
        let mut inner = lock(&self.inner);
        let s = inner.adhoc.get_mut(&session_id)?;
        let was_running = s.done_at.is_none();
        s.finish(None, Instant::now());
        Some((s.agent_id, was_running))
    }

    /// Fails one session (e.g. the request never reached the agent).
    pub fn fail_adhoc(&self, session_id: Uuid, error: &str) {
        if let Some(s) = lock(&self.inner).adhoc.get_mut(&session_id) {
            s.finish(Some(error.to_owned()), Instant::now());
        }
    }

    /// Fails every running session of an agent (its connection ended).
    pub fn finish_agent_adhoc(&self, agent_id: Uuid, error: &str) {
        let now = Instant::now();
        for s in lock(&self.inner)
            .adhoc
            .values_mut()
            .filter(|s| s.agent_id == agent_id)
        {
            s.finish(Some(error.to_owned()), now);
        }
    }

    /// Housekeeping: fails sessions stuck for [`ADHOC_MAX_AGE`] and forgets
    /// finished ones after [`ADHOC_RETENTION`].
    pub fn sweep_adhoc(&self, now: Instant) {
        let mut inner = lock(&self.inner);
        for s in inner.adhoc.values_mut() {
            if s.done_at.is_none() && now.saturating_duration_since(s.started) >= ADHOC_MAX_AGE {
                s.finish(Some("timed out".to_owned()), now);
            }
        }
        inner.adhoc.retain(|_, s| {
            s.done_at
                .is_none_or(|t| now.saturating_duration_since(t) < ADHOC_RETENTION)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn_pair(
        hub: &Hub,
        agent: Uuid,
    ) -> (Arc<Conn>, mpsc::Receiver<Result<pb::ServerMessage, Status>>) {
        let (tx, rx) = mpsc::channel(8);
        (hub.register(agent, tx), rx)
    }

    #[tokio::test]
    async fn newest_connection_replaces_the_previous_one() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let (first, _rx1) = conn_pair(&hub, agent);
        let (second, _rx2) = conn_pair(&hub, agent);
        assert!(first.cancelled().is_cancelled());
        assert!(!second.cancelled().is_cancelled());
        // The replaced session must not mark the agent offline.
        assert!(!hub.unregister(agent, first.id()));
        assert!(hub.is_online(agent));
        assert!(hub.unregister(agent, second.id()));
        assert!(!hub.is_online(agent));
    }

    #[tokio::test]
    async fn reconnect_fails_running_adhoc_sessions_and_frees_the_slots() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let (_first, _rx1) = conn_pair(&hub, agent);
        let (s1, s2) = (Uuid::new_v4(), Uuid::new_v4());
        hub.start_adhoc(agent, s1, 5).expect("first");
        hub.start_adhoc(agent, s2, 5).expect("second");
        assert!(matches!(
            hub.start_adhoc(agent, Uuid::new_v4(), 5),
            Err(AdhocError::TooMany)
        ));

        let (_second, _rx2) = conn_pair(&hub, agent);
        let s3 = Uuid::new_v4();
        hub.start_adhoc(agent, s3, 5)
            .expect("slots are free after the reconnect");
        for id in [s1, s2] {
            let latest = hub.subscribe_adhoc(id).expect("kept for late readers").0;
            assert!(latest.done);
            assert_eq!(latest.error.as_deref(), Some("agent reconnected"));
        }
        let fresh = hub.subscribe_adhoc(s3).expect("new session").0;
        assert!(!fresh.done);
    }

    #[tokio::test]
    async fn send_reaches_the_agent_or_reports_offline() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let msg = || pb::server_message::Msg::OutboxAck(pb::OutboxAck { up_to_seq: 7 });
        assert_eq!(hub.send(agent, msg()).await, Err(SendError::Offline));
        let (_conn, mut rx) = conn_pair(&hub, agent);
        hub.send(agent, msg()).await.expect("sent");
        let got = rx.recv().await.expect("message").expect("not an error");
        assert!(matches!(
            got.msg,
            Some(pb::server_message::Msg::OutboxAck(pb::OutboxAck {
                up_to_seq: 7
            }))
        ));
    }

    #[tokio::test]
    async fn query_roundtrip_offline_timeout_and_error() {
        let hub = Arc::new(Hub::new());
        let agent = Uuid::new_v4();
        let q = || pb::RunsQuery {
            target_id: Uuid::nil().to_string(),
            ..Default::default()
        };
        assert_eq!(
            hub.query_runs(agent, q(), Duration::from_secs(1)).await,
            Err(QueryError::Offline)
        );

        let (conn, mut rx) = conn_pair(&hub, agent);
        // Answer one request with a result, the next with an error.
        let responder = tokio::spawn({
            let conn = Arc::clone(&conn);
            async move {
                for error in ["", "boom"] {
                    let Some(Ok(m)) = rx.recv().await else { return };
                    let Some(pb::server_message::Msg::QueryRequest(req)) = m.msg else {
                        return;
                    };
                    conn.complete_query(pb::QueryResponse {
                        request_id: req.request_id,
                        error: error.to_owned(),
                        runs: if error.is_empty() {
                            vec![pb::RunDetail::default()]
                        } else {
                            vec![]
                        },
                    });
                }
                // Swallow the third request to provoke a timeout.
                let _ = rx.recv().await;
                std::future::pending::<()>().await;
            }
        });
        let runs = hub
            .query_runs(agent, q(), Duration::from_secs(2))
            .await
            .expect("answer");
        assert_eq!(runs.len(), 1);
        assert_eq!(
            hub.query_runs(agent, q(), Duration::from_secs(2)).await,
            Err(QueryError::Agent("boom".into()))
        );
        assert_eq!(
            hub.query_runs(agent, q(), Duration::from_millis(50)).await,
            Err(QueryError::Timeout)
        );
        assert!(
            lock(&conn.pending).is_empty(),
            "timed-out query is forgotten"
        );
        responder.abort();
    }

    #[tokio::test]
    async fn query_fails_when_the_session_ends_while_waiting() {
        let hub = Arc::new(Hub::new());
        let agent = Uuid::new_v4();
        let (conn, _rx) = conn_pair(&hub, agent);
        let waiter = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move {
                hub.query_runs(agent, pb::RunsQuery::default(), Duration::from_secs(5))
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(hub.unregister(agent, conn.id()));
        assert_eq!(waiter.await.expect("join"), Err(QueryError::Offline));
    }

    fn update(session: Uuid, round: u32, done: bool, error: &str) -> pb::AdhocUpdate {
        pb::AdhocUpdate {
            session_id: session.to_string(),
            round,
            hops: vec![pb::HopStat {
                ttl: 1,
                sent: round,
                recv: round,
                ..Default::default()
            }],
            done,
            error: error.to_owned(),
            resolved_ip: "192.0.2.9".to_owned(),
        }
    }

    #[test]
    fn adhoc_concurrency_limit_is_two_per_agent() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        hub.start_adhoc(agent, a, 10).expect("first");
        hub.start_adhoc(agent, b, 10).expect("second");
        assert_eq!(hub.start_adhoc(agent, c, 10), Err(AdhocError::TooMany));
        // Another agent is unaffected.
        hub.start_adhoc(Uuid::new_v4(), c, 10).expect("other agent");
        // Finishing one frees a slot.
        hub.adhoc_update(agent, &update(a, 10, true, ""));
        hub.start_adhoc(agent, Uuid::new_v4(), 10)
            .expect("slot freed");
    }

    #[tokio::test]
    async fn adhoc_updates_stream_and_latest_is_replayed() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let sid = Uuid::new_v4();
        hub.start_adhoc(agent, sid, 3).expect("start");
        hub.adhoc_update(agent, &update(sid, 1, false, ""));

        let (latest, mut rx) = hub.subscribe_adhoc(sid).expect("session");
        assert_eq!(latest.round, 1);
        assert_eq!(latest.total_rounds, 3);
        assert_eq!(latest.resolved_ip.as_deref(), Some("192.0.2.9"));
        assert_eq!(latest.hops.len(), 1);

        hub.adhoc_update(agent, &update(sid, 2, true, ""));
        let next = rx.recv().await.expect("update");
        assert!(next.done);
        assert_eq!(next.round, 2);
        assert_eq!(next.error, None);

        // Updates after done and from other agents are ignored.
        hub.adhoc_update(agent, &update(sid, 3, false, ""));
        hub.adhoc_update(Uuid::new_v4(), &update(sid, 3, false, ""));
        let (latest, _) = hub.subscribe_adhoc(sid).expect("session");
        assert_eq!(latest.round, 2);
    }

    #[test]
    fn an_error_implies_done() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let sid = Uuid::new_v4();
        hub.start_adhoc(agent, sid, 3).expect("start");
        hub.adhoc_update(agent, &update(sid, 0, false, "resolve failed"));
        let (latest, _) = hub.subscribe_adhoc(sid).expect("session");
        assert!(latest.done);
        assert_eq!(latest.error.as_deref(), Some("resolve failed"));
    }

    #[test]
    fn cancel_and_agent_loss_finish_sessions() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        hub.start_adhoc(agent, a, 5).expect("a");
        hub.start_adhoc(agent, b, 5).expect("b");
        assert_eq!(hub.cancel_adhoc(a), Some((agent, true)));
        assert_eq!(hub.cancel_adhoc(a), Some((agent, false)), "idempotent");
        assert_eq!(hub.cancel_adhoc(Uuid::new_v4()), None);
        let (cancelled, _) = hub.subscribe_adhoc(a).expect("a");
        assert!(cancelled.done);
        assert_eq!(cancelled.error, None);

        hub.finish_agent_adhoc(agent, "agent disconnected");
        let (lost, _) = hub.subscribe_adhoc(b).expect("b");
        assert!(lost.done);
        assert_eq!(lost.error.as_deref(), Some("agent disconnected"));
    }

    #[test]
    fn sweep_expires_stuck_sessions_and_forgets_finished_ones() {
        let hub = Hub::new();
        let agent = Uuid::new_v4();
        let (stuck, finished) = (Uuid::new_v4(), Uuid::new_v4());
        hub.start_adhoc(agent, stuck, 5).expect("stuck");
        hub.start_adhoc(agent, finished, 5).expect("finished");
        hub.adhoc_update(agent, &update(finished, 5, true, ""));

        let now = Instant::now();
        hub.sweep_adhoc(now + Duration::from_secs(60));
        assert!(
            hub.subscribe_adhoc(finished).is_some(),
            "kept for 5 minutes"
        );

        hub.sweep_adhoc(now + ADHOC_RETENTION + Duration::from_secs(1));
        assert!(
            hub.subscribe_adhoc(finished).is_none(),
            "forgotten after 5 minutes"
        );
        assert!(hub.subscribe_adhoc(stuck).is_some());

        hub.sweep_adhoc(now + ADHOC_MAX_AGE + Duration::from_secs(1));
        let (latest, _) = hub
            .subscribe_adhoc(stuck)
            .expect("stuck is kept after timing out");
        assert!(latest.done);
        assert_eq!(latest.error.as_deref(), Some("timed out"));
    }

    #[tokio::test]
    async fn event_bus_delivers_to_subscribers() {
        let hub = Hub::new();
        let mut rx = hub.subscribe();
        hub.publish(UiEvent::ConfigChanged { reason: "x".into() });
        let ev = rx.recv().await.expect("event");
        assert_eq!(ev.name, "config_changed");
    }

    #[tokio::test]
    async fn an_event_is_serialised_once_for_all_subscribers() {
        let hub = Hub::new();
        let mut rxs = [hub.subscribe(), hub.subscribe(), hub.subscribe()];
        hub.publish(UiEvent::ConfigChanged { reason: "x".into() });
        assert_eq!(hub.serialization_count(), 1);
        let mut first: Option<Arc<SerializedEvent>> = None;
        for rx in &mut rxs {
            let ev = rx.recv().await.expect("event");
            assert_eq!(ev.data, r#"{"reason":"x"}"#);
            if let Some(f) = &first {
                assert!(Arc::ptr_eq(f, &ev), "subscribers share one allocation");
            } else {
                first = Some(ev);
            }
        }
        hub.publish(UiEvent::ConfigChanged { reason: "y".into() });
        assert_eq!(hub.serialization_count(), 2);
    }

    #[test]
    fn status_gate_passes_flips_and_bucket_moves_only() {
        let hub = Hub::new();
        let a = Uuid::new_v4();
        assert!(hub.status_changed(a, true, 0));
        assert!(!hub.status_changed(a, true, 0));
        assert!(hub.status_changed(a, true, 5));
        assert!(!hub.status_changed(a, true, 50));
        assert!(hub.status_changed(a, true, 100));
        assert!(hub.status_changed(a, true, 1000));
        assert!(!hub.status_changed(a, true, 5000));
        assert!(hub.status_changed(a, false, 5000));
        assert!(hub.status_changed(a, true, 0));
    }
}
