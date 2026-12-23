//! The control-plane link: reconnect loop plus the session protocol.
//!
//! A session is: `Hello` -> `Welcome`, then a duplex exchange of outbox
//! batches/acks, heartbeats, configuration, ad-hoc traces, queries and
//! certificate renewal. All state that must survive a connection (outbox,
//! configuration) lives in SQLite, so a dropped connection only costs a
//! reconnect.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use mtr_proto as pb;
use mtr_proto::agent_service_client::AgentServiceClient;
use rand::Rng;
use tokio::sync::{Notify, mpsc};
use tokio::time::MissedTickBehavior;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::Request;
use tonic::transport::Channel;

use crate::adhoc::AdhocManager;
use crate::config::{DataDir, now_ms};
use crate::identity::{self, Identity};
use crate::scheduler::Scheduler;
use crate::store::queries::query_runs;
use crate::store::{Store, config_store, outbox};

/// Events per `OutboxBatch`.
pub const BATCH_SIZE: usize = 256;
/// Unacked batches allowed in flight.
pub const MAX_IN_FLIGHT: usize = 4;
/// Heartbeat period.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// How long to wait for `Welcome` after `Hello`.
pub const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);
/// First reconnect delay.
pub const MIN_BACKOFF: Duration = Duration::from_secs(1);
/// Longest reconnect delay.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Delay before retrying a failed or rejected certificate renewal, and
/// before asking again after a renewal succeeded (a server that keeps issuing
/// certificates that are still due must not cause a renew/reconnect loop).
const RENEW_RETRY: Duration = Duration::from_secs(3600);
/// Minimum time between two renewal requests, whatever happened to the first
/// (a session that dies with a request outstanding must not be retried on
/// every reconnect).
const RENEW_COOLDOWN: Duration = Duration::from_secs(300);
/// Largest `Welcome.last_seq` that may raise the local sequence counter;
/// anything above would exhaust the sequence space.
const MAX_PLAUSIBLE_SEQ: u64 = (i64::MAX as u64) / 2;
/// Depth of the queue towards the server.
const OUT_QUEUE: usize = 64;

/// Everything the link needs.
pub struct Link {
    /// Data directory (identity files).
    pub data_dir: DataDir,
    /// Local database.
    pub store: Store,
    /// Target scheduler (configuration, heartbeat numbers, policy).
    pub scheduler: Arc<Scheduler>,
    /// Ad-hoc session manager.
    pub adhoc: Arc<AdhocManager>,
    /// Woken when new outbox rows exist.
    pub outbox_notify: Arc<Notify>,
    /// Process start, for `uptime_s`.
    pub started: Instant,
    /// First reconnect delay.
    pub min_backoff: Duration,
    /// Longest reconnect delay.
    pub max_backoff: Duration,
}

/// What to do about a TLS failure, when the error chain shows one. The
/// transport error alone ("transport error") hides the cause, which is
/// the most common mistake: a server certificate that the enrolled CA did
/// not sign (a rotated CA, an HTTPS terminator in front of the gRPC port, or
/// the wrong server URL).
fn tls_hint(err: &anyhow::Error) -> Option<&'static str> {
    let chain = err
        .chain()
        .map(|e| format!("{e} {e:?}"))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| chain.contains(n));
    if has(&[
        "invalid peer certificate",
        "invalidcertificate",
        "unknownissuer",
        "notvalidforname",
        "certificate verify failed",
    ]) {
        Some(
            "the server certificate is not signed by the CA this agent enrolled with, or is \
             not valid for the server URL; check the server URL, and if the server CA was \
             replaced re-enroll with `mtr-agent enroll --force`",
        )
    } else if has(&[
        "badcertificate",
        "unknownca",
        "certificateunknown",
        "certificateexpired",
    ]) {
        Some(
            "the server rejected this agent's client certificate; if the agent was removed or \
             its certificate expired, re-enroll with `mtr-agent enroll --force`",
        )
    } else {
        None
    }
}

/// Why a session ended without an error.
#[derive(Debug, PartialEq, Eq)]
enum SessionEnd {
    /// The server closed the stream.
    Closed,
    /// A renewed certificate was installed; reconnect to use it.
    Renewed,
}

/// Exponential backoff with jitter.
#[derive(Debug, Clone)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    current: Duration,
}

impl Backoff {
    /// Creates a backoff starting at `min`.
    pub fn new(min: Duration, max: Duration) -> Self {
        Self {
            min,
            max,
            current: min,
        }
    }

    /// The next delay: the current step plus up to 50% jitter; doubles the step.
    pub fn next_delay(&mut self) -> Duration {
        let base = self.current;
        self.current = (self.current * 2).min(self.max);
        let jitter_ms = u64::try_from(base.as_millis() / 2).unwrap_or(0);
        let jitter = if jitter_ms == 0 {
            0
        } else {
            rand::rng().random_range(0..=jitter_ms)
        };
        base + Duration::from_millis(jitter)
    }

    /// Starts over after a healthy session.
    pub fn reset(&mut self) {
        self.current = self.min;
    }
}

/// When the next certificate renewal may be requested. It lives across
/// sessions (owned by [`Link::run`]), so reconnecting does not reset it.
#[derive(Debug, Default)]
struct RenewGate {
    not_before: Option<Instant>,
}

impl RenewGate {
    /// Whether a renewal may be requested at `now`.
    fn is_open(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|t| now >= t)
    }

    /// Keeps the gate closed until `delay` after `now` (never shortens it).
    fn close_for(&mut self, now: Instant, delay: Duration) {
        let until = now + delay;
        if self.not_before.is_none_or(|t| until > t) {
            self.not_before = Some(until);
        }
    }
}

impl Link {
    /// Runs until `cancel` fires, reconnecting forever.
    pub async fn run(&self, cancel: CancellationToken) {
        let mut backoff = Backoff::new(self.min_backoff, self.max_backoff);
        let mut renew_gate = RenewGate::default();
        loop {
            let mut welcomed = false;
            let outcome = tokio::select! {
                () = cancel.cancelled() => return,
                r = self.session(&mut welcomed, &mut renew_gate) => r,
            };
            self.adhoc.cancel_all();
            match outcome {
                Ok(SessionEnd::Renewed) => {
                    tracing::info!("certificate renewed, reconnecting");
                    backoff.reset();
                    continue;
                }
                Ok(SessionEnd::Closed) => tracing::info!("server closed the session"),
                Err(e) => {
                    let hint = tls_hint(&e).unwrap_or_default();
                    tracing::warn!(error = %format!("{e:#}"), hint, "session ended");
                }
            }
            if welcomed {
                backoff.reset();
            }
            let delay = backoff.next_delay();
            tracing::info!(delay_ms = delay.as_millis() as u64, "reconnecting");
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn connect(&self, identity: &Identity) -> Result<Channel> {
        let endpoint = identity.endpoint()?;
        endpoint
            .connect()
            .await
            .with_context(|| format!("connecting to {}", identity.server_url))
    }

    /// One connection, from dial to teardown. `welcomed` is set once the
    /// handshake succeeded.
    async fn session(&self, welcomed: &mut bool, renew_gate: &mut RenewGate) -> Result<SessionEnd> {
        let identity = Identity::load(&self.data_dir)?;
        let channel = self.connect(&identity).await?;
        let mut client = AgentServiceClient::new(channel);

        let (tx, rx) = mpsc::channel::<pb::AgentMessage>(OUT_QUEUE);
        let (config_version, next_seq) = self
            .store
            .run(|c| {
                let version = config_store::load_config(c)?.version;
                Ok((version, outbox::next_seq(c)?))
            })
            .await?;
        tx.send(msg(pb::agent_message::Msg::Hello(pb::Hello {
            info: Some(identity::agent_info(&identity.region)),
            config_version,
            next_seq,
        })))
        .await
        .map_err(|_| anyhow!("outgoing queue closed"))?;

        // A peer that accepts the connection but never answers must not
        // hang the agent forever.
        let response = tokio::time::timeout(
            WELCOME_TIMEOUT,
            client.session(Request::new(ReceiverStream::new(rx))),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "no response opening the session within {}s",
                WELCOME_TIMEOUT.as_secs()
            )
        })?
        .context("opening session stream")?;
        let mut inbound = response.into_inner();

        let welcome = match tokio::time::timeout(WELCOME_TIMEOUT, inbound.next()).await {
            Err(_) => bail!("no Welcome within {}s", WELCOME_TIMEOUT.as_secs()),
            Ok(None) => bail!("server closed the stream before Welcome"),
            Ok(Some(Err(status))) => return Err(anyhow!(status)).context("waiting for Welcome"),
            Ok(Some(Ok(m))) => match m.msg {
                Some(pb::server_message::Msg::Welcome(w)) => w,
                other => bail!("expected Welcome, got {other:?}"),
            },
        };
        *welcomed = true;
        tracing::info!(agent_id = %welcome.agent_id, last_seq = welcome.last_seq, "connected");

        // Everything up to last_seq is already stored on the server. New
        // events must be numbered above it, or the server would treat them
        // as duplicates of events it already has.
        let last_seq = welcome.last_seq;
        // "Everything is stored" may be expressed as a huge number; that is
        // honoured for deletion, but must not drive the counter to overflow.
        let raise = last_seq <= MAX_PLAUSIBLE_SEQ;
        if !raise {
            tracing::warn!(last_seq, "implausible last_seq; not raising the counter");
        }
        self.store
            .run(move |c| {
                if raise && outbox::ensure_next_seq_above(c, last_seq)? {
                    tracing::warn!(
                        last_seq,
                        "server is ahead of the local sequence counter; raised it"
                    );
                }
                outbox::delete_upto(c, last_seq)
            })
            .await?;

        let mut s = SessionState {
            link: self,
            tx,
            identity,
            sent_up_to: last_seq,
            in_flight: VecDeque::new(),
            pending_renewal: None,
            renew_gate,
        };
        s.pump().await?;
        s.maybe_renew().await?;

        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let notify = Arc::clone(&self.outbox_notify);
        loop {
            tokio::select! {
                incoming = inbound.next() => match incoming {
                    None => return Ok(SessionEnd::Closed),
                    Some(Err(status)) => return Err(anyhow!(status)).context("session stream failed"),
                    Some(Ok(m)) => {
                        if let Some(end) = s.handle(m).await? {
                            return Ok(end);
                        }
                    }
                },
                () = notify.notified() => s.pump().await?,
                _ = heartbeat.tick() => {
                    s.heartbeat().await?;
                    s.pump().await?;
                    s.maybe_renew().await?;
                }
            }
        }
    }
}

fn msg(m: pb::agent_message::Msg) -> pb::AgentMessage {
    pb::AgentMessage { msg: Some(m) }
}

/// A freshly generated key waiting for its certificate.
struct PendingRenewal {
    key_pem: String,
}

struct SessionState<'a> {
    link: &'a Link,
    tx: mpsc::Sender<pb::AgentMessage>,
    identity: Identity,
    /// Highest seq handed to the stream.
    sent_up_to: u64,
    /// Last seq of every batch not yet acked, oldest first.
    in_flight: VecDeque<u64>,
    pending_renewal: Option<PendingRenewal>,
    renew_gate: &'a mut RenewGate,
}

impl SessionState<'_> {
    async fn send(&self, m: pb::agent_message::Msg) -> Result<()> {
        self.tx
            .send(msg(m))
            .await
            .map_err(|_| anyhow!("session stream closed"))
    }

    /// Sends outbox batches while the in-flight window has room.
    async fn pump(&mut self) -> Result<()> {
        while self.in_flight.len() < MAX_IN_FLIGHT {
            let after = self.sent_up_to;
            let events = self
                .link
                .store
                .run(move |c| outbox::after(c, after, BATCH_SIZE))
                .await?;
            let Some(last) = events.last().map(|e| e.seq) else {
                break;
            };
            self.send(pb::agent_message::Msg::Outbox(pb::OutboxBatch { events }))
                .await?;
            self.sent_up_to = last;
            self.in_flight.push_back(last);
        }
        Ok(())
    }

    async fn heartbeat(&self) -> Result<()> {
        let backlog = self.link.store.run(|c| outbox::count(c)).await?;
        self.send(pb::agent_message::Msg::Heartbeat(pb::Heartbeat {
            sent_at_ms: now_ms(),
            uptime_s: self.link.started.elapsed().as_secs(),
            active_targets: u32::try_from(self.link.scheduler.active_targets()).unwrap_or(u32::MAX),
            outbox_backlog: backlog,
            cert_not_after_ms: self.identity.not_after_ms().unwrap_or(0),
        }))
        .await
    }

    /// Starts a certificate renewal when the certificate is close to expiry.
    async fn maybe_renew(&mut self) -> Result<()> {
        if self.pending_renewal.is_some()
            || !self.renew_gate.is_open(Instant::now())
            || !self.identity.needs_renewal(now_ms())
        {
            return Ok(());
        }
        let (key_pem, csr_pem) = identity::new_key_and_csr()?;
        tracing::info!("certificate expires soon, requesting renewal");
        self.renew_gate.close_for(Instant::now(), RENEW_COOLDOWN);
        self.send(pb::agent_message::Msg::RenewRequest(pb::RenewRequest {
            csr_pem,
        }))
        .await?;
        self.pending_renewal = Some(PendingRenewal { key_pem });
        Ok(())
    }

    async fn handle(&mut self, m: pb::ServerMessage) -> Result<Option<SessionEnd>> {
        use pb::server_message::Msg;
        let Some(m) = m.msg else {
            return Ok(None);
        };
        match m {
            Msg::Welcome(_) => tracing::warn!("ignoring unexpected Welcome"),
            Msg::ConfigUpdate(update) => self.on_config(update).await?,
            Msg::OutboxAck(ack) => self.on_ack(ack.up_to_seq).await?,
            Msg::AdhocRequest(req) => {
                let policy = self.link.scheduler.current_policy();
                self.link.adhoc.start(req, policy, self.tx.clone());
            }
            Msg::AdhocCancel(c) => self.link.adhoc.cancel(&c.session_id),
            Msg::QueryRequest(q) => self.on_query(q),
            Msg::RenewResponse(r) => return self.on_renew(r),
        }
        Ok(None)
    }

    async fn on_config(&self, update: pb::ConfigUpdate) -> Result<()> {
        let version = update.version;
        match self.link.scheduler.apply_config(&update).await {
            Ok(rejected) => {
                self.send(pb::agent_message::Msg::ConfigAck(pb::ConfigAck {
                    version,
                    rejected,
                }))
                .await
            }
            Err(e) => {
                // The agent cannot run what the server believes it runs.
                // Ending the session (instead of silently skipping the ack)
                // makes the server resend the configuration on reconnect.
                Err(e.context(format!("cannot apply configuration v{version}")))
            }
        }
    }

    async fn on_ack(&mut self, up_to_seq: u64) -> Result<()> {
        // An ack can only cover what was sent; trusting a larger number would
        // delete events the server never saw.
        let up_to_seq = if up_to_seq > self.sent_up_to {
            tracing::warn!(
                up_to_seq,
                sent_up_to = self.sent_up_to,
                "ignoring the part of an ack beyond what was sent"
            );
            self.sent_up_to
        } else {
            up_to_seq
        };
        self.link
            .store
            .run(move |c| outbox::delete_upto(c, up_to_seq))
            .await?;
        while self
            .in_flight
            .front()
            .is_some_and(|last| *last <= up_to_seq)
        {
            self.in_flight.pop_front();
        }
        self.pump().await
    }

    fn on_query(&self, q: pb::QueryRequest) {
        let store = self.link.store.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let response = answer_query(&store, q).await;
            let _ = tx
                .send(msg(pb::agent_message::Msg::QueryResponse(response)))
                .await;
        });
    }

    fn on_renew(&mut self, r: pb::RenewResponse) -> Result<Option<SessionEnd>> {
        let Some(pending) = self.pending_renewal.take() else {
            tracing::warn!("ignoring RenewResponse without a pending request");
            return Ok(None);
        };
        if !r.error.is_empty() {
            tracing::warn!(error = %r.error, "certificate renewal rejected");
            self.renew_gate.close_for(Instant::now(), RENEW_RETRY);
            return Ok(None);
        }
        match identity::install_renewed(&self.link.data_dir, &pending.key_pem, &r.cert_pem) {
            Ok(()) => {
                self.renew_gate.close_for(Instant::now(), RENEW_RETRY);
                Ok(Some(SessionEnd::Renewed))
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "cannot install renewed certificate");
                self.renew_gate.close_for(Instant::now(), RENEW_RETRY);
                Ok(None)
            }
        }
    }
}

/// Answers a `QueryRequest` from the local database.
pub async fn answer_query(store: &Store, q: pb::QueryRequest) -> pb::QueryResponse {
    let request_id = q.request_id;
    match q.query {
        Some(pb::query_request::Query::Runs(runs)) => {
            let result = store
                .run(move |c| {
                    query_runs(
                        c,
                        &runs.target_id,
                        runs.since_ms,
                        runs.until_ms,
                        runs.limit,
                        runs.include_hops,
                    )
                })
                .await;
            match result {
                Ok(runs) => pb::QueryResponse {
                    request_id,
                    error: String::new(),
                    runs,
                },
                Err(e) => pb::QueryResponse {
                    request_id,
                    error: format!("query failed: {e:#}"),
                    runs: Vec::new(),
                },
            }
        }
        None => pb::QueryResponse {
            request_id,
            error: "unsupported query".to_string(),
            runs: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_with_jitter_and_caps() {
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
        let mut prev_base = Duration::from_secs(1);
        for _ in 0..10 {
            let d = b.next_delay();
            assert!(
                d >= prev_base && d <= prev_base + prev_base / 2,
                "{d:?} vs {prev_base:?}"
            );
            prev_base = (prev_base * 2).min(Duration::from_secs(60));
        }
        assert_eq!(b.current, Duration::from_secs(60));
        b.reset();
        let d = b.next_delay();
        assert!(d >= Duration::from_secs(1) && d <= Duration::from_millis(1500));
    }

    #[test]
    fn renew_gate_only_ever_extends() {
        let now = Instant::now();
        let mut g = RenewGate::default();
        assert!(g.is_open(now));
        g.close_for(now, Duration::from_secs(3600));
        assert!(!g.is_open(now + Duration::from_secs(3599)));
        assert!(g.is_open(now + Duration::from_secs(3600)));
        // A shorter cooldown must not reopen a longer hold.
        g.close_for(now, Duration::from_secs(300));
        assert!(!g.is_open(now + Duration::from_secs(600)));
    }

    #[test]
    fn tls_failures_get_an_actionable_hint() {
        use rustls::{CertificateError, Error as TlsError};
        let wrap = |e: TlsError| {
            anyhow::Error::new(std::io::Error::other(e))
                .context("transport error")
                .context("connecting to https://mtr.example.com:8443")
        };
        let hint = tls_hint(&wrap(TlsError::InvalidCertificate(
            CertificateError::UnknownIssuer,
        )))
        .expect("hint");
        assert!(hint.contains("not signed by the CA"), "{hint}");
        assert!(hint.contains("enroll --force"), "{hint}");

        let hint = tls_hint(&wrap(TlsError::InvalidCertificate(
            CertificateError::NotValidForName,
        )))
        .expect("hint");
        assert!(hint.contains("server URL"), "{hint}");

        let hint = tls_hint(&wrap(TlsError::AlertReceived(
            rustls::AlertDescription::BadCertificate,
        )))
        .expect("hint");
        assert!(hint.contains("client certificate"), "{hint}");

        // Unrelated failures get no hint.
        assert!(tls_hint(&anyhow!("connection refused")).is_none());
    }
}
