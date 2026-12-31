//! In-process integration tests: the real [`Link`] talks to a fake
//! `AgentService` over genuine mutual TLS.
//!
//! A throwaway PKI (CA, server certificate, agent certificate with the
//! `urn:mtrapp:agent:<uuid>` URI SAN) is generated with rcgen. The fake
//! server hands every accepted `Session` stream to the test, which then plays
//! the control plane by hand. Probing uses the scriptable `FakeProber`, so no
//! network access or privileges are needed.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Datelike;
use mtr_proto as pb;
use mtr_proto::agent_service_server::{AgentService, AgentServiceServer};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, ExtendedKeyUsagePurpose,
    IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Certificate, Identity as TlsIdentity, ServerTlsConfig};
use tonic::{Request, Response, Status, Streaming};

use crate::adhoc::AdhocManager;
use crate::asn::AsnResolver;
use crate::config::{DataDir, now_ms};
use crate::identity::{self, Identity};
use crate::link::Link;
use crate::probe::fake::FakeProber;
use crate::scheduler::{Scheduler, SchedulerOptions};
use crate::store::{Store, outbox};

use pb::agent_message::Msg;

// ---------------------------------------------------------------------------
// PKI
// ---------------------------------------------------------------------------

/// Sets the validity window of `params` to `from_days ..= to_days` relative to
/// today (day granularity).
fn set_validity(params: &mut CertificateParams, from_days: i64, to_days: i64) {
    let day = |offset: i64| {
        let d = chrono::Utc::now().date_naive() + chrono::Duration::days(offset);
        rcgen::date_time_ymd(
            d.year(),
            u8::try_from(d.month()).unwrap(),
            u8::try_from(d.day()).unwrap(),
        )
    };
    params.not_before = day(from_days);
    params.not_after = day(to_days);
}

fn agent_urn(agent_id: &str) -> String {
    format!("urn:mtrapp:agent:{agent_id}")
}

/// A CA able to sign more certificates.
struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

impl Ca {
    fn new() -> Ca {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "mtrapp test CA");
        set_validity(&mut params, -1, 365);
        let pem = params.self_signed(&key).unwrap().pem();
        Ca {
            pem,
            issuer: Issuer::new(params, key),
        }
    }

    /// Server certificate for `localhost` / `127.0.0.1`: `(cert, key)` PEMs.
    fn server_cert(&self) -> (String, String) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params =
            CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        set_validity(&mut params, -1, 365);
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        (cert.pem(), key.serialize_pem())
    }

    fn agent_params(agent_id: &str, valid_days: i64) -> CertificateParams {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.subject_alt_names = vec![SanType::URI(
            rcgen::string::Ia5String::try_from(agent_urn(agent_id)).unwrap(),
        )];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        set_validity(&mut params, -1, valid_days);
        params
    }

    /// Agent certificate valid for `valid_days`: `(cert, key)` PEMs.
    fn agent_cert(&self, agent_id: &str, valid_days: i64) -> (String, String) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = Self::agent_params(agent_id, valid_days)
            .signed_by(&key, &self.issuer)
            .unwrap();
        (cert.pem(), key.serialize_pem())
    }

    /// Signs the public key of `csr_pem` as a fresh agent certificate (the
    /// way the real server does: CSR subject and SANs are ignored).
    fn renew(&self, agent_id: &str, csr_pem: &str, valid_days: i64) -> rcgen::Certificate {
        let csr = CertificateSigningRequestParams::from_pem(csr_pem).unwrap();
        Self::agent_params(agent_id, valid_days)
            .signed_by(&csr.public_key, &self.issuer)
            .unwrap()
    }
}

/// The agent id carried in the certificate's URI SAN.
fn agent_id_from_cert(der: &[u8]) -> Option<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(der).ok()?;
    let san = cert.subject_alternative_name().ok()??;
    san.value.general_names.iter().find_map(|g| match g {
        x509_parser::extensions::GeneralName::URI(u) => {
            u.strip_prefix("urn:mtrapp:agent:").map(str::to_string)
        }
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Fake control plane
// ---------------------------------------------------------------------------

/// One accepted `Session` stream, as seen by the test.
struct Conn {
    agent_id: String,
    cert_der: Vec<u8>,
    rx: Streaming<pb::AgentMessage>,
    tx: mpsc::Sender<Result<pb::ServerMessage, Status>>,
    heartbeats: Vec<pb::Heartbeat>,
    events: Vec<pb::OutboxEvent>,
}

const STEP_TIMEOUT: Duration = Duration::from_secs(15);

impl Conn {
    /// Receives messages until `f` accepts one. Heartbeats and outbox events
    /// seen on the way are recorded.
    async fn wait<T>(&mut self, what: &str, mut f: impl FnMut(&Msg) -> Option<T>) -> T {
        let fut = async {
            loop {
                let m = self
                    .rx
                    .message()
                    .await
                    .unwrap_or_else(|e| panic!("stream error while waiting for {what}: {e}"))
                    .unwrap_or_else(|| panic!("stream closed while waiting for {what}"));
                let msg = m.msg.expect("message without body");
                match &msg {
                    Msg::Heartbeat(h) => self.heartbeats.push(*h),
                    Msg::Outbox(b) => self.events.extend(b.events.clone()),
                    _ => {}
                }
                if let Some(t) = f(&msg) {
                    return t;
                }
            }
        };
        tokio::time::timeout(STEP_TIMEOUT, fut)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }

    async fn hello(&mut self) -> pb::Hello {
        self.wait("Hello", |m| match m {
            Msg::Hello(h) => Some(h.clone()),
            _ => None,
        })
        .await
    }

    async fn outbox(&mut self) -> pb::OutboxBatch {
        self.wait("an outbox batch", |m| match m {
            Msg::Outbox(b) => Some(b.clone()),
            _ => None,
        })
        .await
    }

    async fn send(&self, m: pb::server_message::Msg) {
        self.tx
            .send(Ok(pb::ServerMessage { msg: Some(m) }))
            .await
            .expect("agent went away");
    }

    async fn welcome(&self, last_seq: u64) {
        self.send(pb::server_message::Msg::Welcome(pb::Welcome {
            agent_id: self.agent_id.clone(),
            server_time_ms: now_ms(),
            last_seq,
        }))
        .await;
    }

    async fn ack(&self, up_to_seq: u64) {
        self.send(pb::server_message::Msg::OutboxAck(pb::OutboxAck {
            up_to_seq,
        }))
        .await;
    }

    async fn query(&mut self, id: &str, q: Option<pb::query_request::Query>) -> pb::QueryResponse {
        self.send(pb::server_message::Msg::QueryRequest(pb::QueryRequest {
            request_id: id.to_string(),
            query: q,
        }))
        .await;
        let id = id.to_string();
        self.wait("QueryResponse", move |m| match m {
            Msg::QueryResponse(r) if r.request_id == id => Some(r.clone()),
            _ => None,
        })
        .await
    }

    /// Collects ad-hoc updates of `session` until one is `done`.
    async fn adhoc_updates(&mut self, session: &str) -> Vec<pb::AdhocUpdate> {
        let mut updates = Vec::new();
        loop {
            let session = session.to_string();
            let u = self
                .wait("AdhocUpdate", move |m| match m {
                    Msg::AdhocUpdate(u) if u.session_id == session => Some(u.clone()),
                    _ => None,
                })
                .await;
            let done = u.done;
            updates.push(u);
            if done {
                return updates;
            }
        }
    }
}

struct FakeServer {
    conns: mpsc::UnboundedSender<Conn>,
}

#[tonic::async_trait]
impl AgentService for FakeServer {
    async fn enroll(
        &self,
        _request: Request<pb::EnrollRequest>,
    ) -> Result<Response<pb::EnrollResponse>, Status> {
        Err(Status::unimplemented("not part of these tests"))
    }

    type SessionStream = ReceiverStream<Result<pb::ServerMessage, Status>>;

    async fn session(
        &self,
        request: Request<Streaming<pb::AgentMessage>>,
    ) -> Result<Response<Self::SessionStream>, Status> {
        let certs = request
            .peer_certs()
            .ok_or_else(|| Status::unauthenticated("client certificate required"))?;
        let der = certs
            .first()
            .ok_or_else(|| Status::unauthenticated("client certificate required"))?
            .as_ref()
            .to_vec();
        let agent_id = agent_id_from_cert(&der)
            .ok_or_else(|| Status::permission_denied("certificate has no agent id"))?;
        let (tx, out_rx) = mpsc::channel(64);
        self.conns
            .send(Conn {
                agent_id,
                cert_der: der,
                rx: request.into_inner(),
                tx,
                heartbeats: Vec::new(),
                events: Vec::new(),
            })
            .map_err(|_| Status::internal("test finished"))?;
        Ok(Response::new(ReceiverStream::new(out_rx)))
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Options {
    /// Validity of the agent certificate in days from now.
    agent_cert_days: i64,
    /// Sign the agent certificate with a CA the server does not trust.
    foreign_agent_ca: bool,
    /// Delay of the fake prober per round.
    round_delay: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            agent_cert_days: 90,
            foreign_agent_ca: false,
            round_delay: Duration::ZERO,
        }
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    data_dir: DataDir,
    store: Store,
    agent_id: String,
    ca: Ca,
    conns: mpsc::UnboundedReceiver<Conn>,
    cancel: CancellationToken,
    link_task: JoinHandle<()>,
    server_task: JoinHandle<()>,
}

impl Harness {
    /// Builds the PKI, the fake server and the agent state. The link is not
    /// running yet: tests can seed the database first.
    async fn prepare(opts: &Options) -> (Harness, Link) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let agent_id = uuid::Uuid::new_v4().to_string();

        let ca = Ca::new();
        let (server_cert, server_key) = ca.server_cert();
        let (agent_cert, agent_key) = if opts.foreign_agent_ca {
            Ca::new().agent_cert(&agent_id, opts.agent_cert_days)
        } else {
            ca.agent_cert(&agent_id, opts.agent_cert_days)
        };

        let incoming = TcpIncoming::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let port = incoming.local_addr().unwrap().port();
        let (conns_tx, conns) = mpsc::unbounded_channel();
        // Like the real server: client certificates are optional at the TLS
        // layer (Enroll has none) but an invalid one fails the handshake.
        let tls = ServerTlsConfig::new()
            .identity(TlsIdentity::from_pem(server_cert, server_key))
            .client_ca_root(Certificate::from_pem(&ca.pem))
            .client_auth_optional(true);
        let router = tonic::transport::Server::builder()
            .tls_config(tls)
            .unwrap()
            .add_service(AgentServiceServer::new(FakeServer { conns: conns_tx }));
        let server_task = tokio::spawn(async move {
            let _ = router.serve_with_incoming(incoming).await;
        });

        identity::write_atomic(&data_dir.key_path(), agent_key.as_bytes(), 0o600).unwrap();
        identity::write_atomic(&data_dir.cert_path(), agent_cert.as_bytes(), 0o644).unwrap();
        identity::write_atomic(&data_dir.ca_path(), ca.pem.as_bytes(), 0o644).unwrap();
        let server_json = serde_json::json!({
            "server_url": format!("https://localhost:{port}"),
            "agent_id": agent_id,
            "region": "test-region",
        });
        identity::write_atomic(
            &data_dir.server_json_path(),
            server_json.to_string().as_bytes(),
            0o644,
        )
        .unwrap();

        let store = Store::open(&data_dir.db_path()).unwrap();
        let prober = FakeProber::with_delay(opts.round_delay);
        let scheduler = Arc::new(Scheduler::new(
            store.clone(),
            prober.clone(),
            Arc::new(AsnResolver::disabled()),
            &SchedulerOptions {
                max_concurrent_traces: 2,
                local_allow_private: false,
                stagger: false,
            },
        ));
        let link = Link {
            data_dir: data_dir.clone(),
            store: store.clone(),
            scheduler: Arc::clone(&scheduler),
            adhoc: Arc::new(AdhocManager::new(prober, Arc::new(AsnResolver::disabled()))),
            outbox_notify: scheduler.outbox_notify(),
            started: Instant::now(),
            min_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(200),
        };
        let harness = Harness {
            _dir: dir,
            data_dir,
            store,
            agent_id,
            ca,
            conns,
            cancel: CancellationToken::new(),
            link_task: tokio::spawn(async {}),
            server_task,
        };
        (harness, link)
    }

    /// Prepares everything and starts the link.
    async fn start(opts: Options) -> Harness {
        let (mut h, link) = Harness::prepare(&opts).await;
        h.run(link);
        h
    }

    fn run(&mut self, link: Link) {
        let cancel = self.cancel.clone();
        self.link_task = tokio::spawn(async move { link.run(cancel).await });
    }

    /// Waits for the agent to open the next session.
    async fn accept(&mut self) -> Conn {
        let conn = tokio::time::timeout(STEP_TIMEOUT, self.conns.recv())
            .await
            .expect("timed out waiting for the agent to connect")
            .expect("server stopped");
        assert_eq!(conn.agent_id, self.agent_id, "agent id comes from the cert");
        conn
    }

    async fn backlog(&self) -> u64 {
        self.store.run(|c| outbox::count(c)).await.unwrap()
    }

    /// Waits until the local outbox holds `n` events.
    async fn wait_backlog(&self, n: u64) {
        for _ in 0..200 {
            if self.backlog().await == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("outbox backlog is {}, expected {n}", self.backlog().await);
    }

    async fn shutdown(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.link_task).await;
        self.server_task.abort();
    }
}

/// Appends `n` synthetic run summaries to the outbox; returns their seqs.
async fn seed_outbox(store: &Store, n: usize) -> Vec<u64> {
    store
        .run(move |c| {
            c.execute_batch("BEGIN")?;
            let mut seqs = Vec::with_capacity(n);
            for i in 0..n {
                let summary = pb::RunSummary {
                    target_id: "seeded".to_string(),
                    started_at_ms: 1_000 + i64::try_from(i).unwrap_or(0),
                    resolved_ip: "192.0.2.1".to_string(),
                    ..Default::default()
                };
                seqs.push(outbox::append(
                    c,
                    now_ms(),
                    pb::outbox_event::Event::RunSummary(summary),
                )?);
            }
            c.execute_batch("COMMIT")?;
            Ok(seqs)
        })
        .await
        .unwrap()
}

fn target(id: &str, host: &str) -> pb::Target {
    pb::Target {
        id: id.to_string(),
        host: host.to_string(),
        protocol: pb::Protocol::Icmp as i32,
        port: 0,
        interval_s: 10,
        rounds: 2,
        max_ttl: 8,
        multipath: pb::MultipathStrategy::Paris as i32,
        address_family: pb::AddressFamily::Unspecified as i32,
    }
}

fn config(version: u64, targets: Vec<pb::Target>) -> pb::server_message::Msg {
    pb::server_message::Msg::ConfigUpdate(pb::ConfigUpdate {
        version,
        targets,
        settings: Some(pb::AgentSettings {
            retention_days: 7,
            confirm_runs: 2,
            allow_private_targets: false,
        }),
    })
}

fn adhoc(session: &str, host: &str, rounds: u32) -> pb::server_message::Msg {
    pb::server_message::Msg::AdhocRequest(pb::AdhocRequest {
        session_id: session.to_string(),
        host: host.to_string(),
        protocol: pb::Protocol::Icmp as i32,
        port: 0,
        rounds,
        max_ttl: 8,
        multipath: pb::MultipathStrategy::Paris as i32,
        address_family: pb::AddressFamily::Unspecified as i32,
        flow_key: String::new(),
    })
}

fn runs_query(target_id: &str, include_hops: bool) -> Option<pb::query_request::Query> {
    Some(pb::query_request::Query::Runs(pb::RunsQuery {
        target_id: target_id.to_string(),
        since_ms: 0,
        until_ms: 0,
        limit: 10,
        include_hops,
    }))
}

fn is_run_summary_for(e: &pb::OutboxEvent, target_id: &str) -> bool {
    matches!(&e.event, Some(pb::outbox_event::Event::RunSummary(r)) if r.target_id == target_id)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The whole session protocol in one connection plus a reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_protocol_end_to_end() {
    let (mut h, link) = Harness::prepare(&Options::default()).await;
    let seeded = seed_outbox(&h.store, 5).await;
    h.run(link);

    // --- Hello / Welcome -------------------------------------------------
    let mut c1 = h.accept().await;
    let hello = c1.hello().await;
    assert_eq!(hello.config_version, 0);
    assert!(
        hello.next_seq > seeded[4],
        "next_seq follows the seeded events"
    );
    let info = hello.info.expect("agent info");
    assert_eq!(info.region_hint, "test-region");
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert!(!info.hostname.is_empty());
    assert_eq!(info.os, std::env::consts::OS);

    // --- resend from last_seq ----------------------------------------------
    // The server already has the first three events: only the last two may
    // be sent, and the first three must be gone locally.
    c1.welcome(seeded[2]).await;
    let batch = c1.outbox().await;
    let sent: Vec<u64> = batch.events.iter().map(|e| e.seq).collect();
    assert_eq!(sent, vec![seeded[3], seeded[4]]);
    let local: Vec<u64> = h
        .store
        .run(|c| outbox::after(c, 0, 100))
        .await
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(
        local,
        vec![seeded[3], seeded[4]],
        "<= last_seq deleted on Welcome"
    );

    // --- ack deletes -------------------------------------------------------
    c1.ack(seeded[4]).await;
    h.wait_backlog(0).await;

    // --- ConfigUpdate -> ConfigAck with a rejected target -----------------
    c1.send(config(
        1,
        vec![target("t-good", "1.1.1.1"), target("t-bad", "10.1.2.3")],
    ))
    .await;
    let ack = c1
        .wait("ConfigAck", |m| match m {
            Msg::ConfigAck(a) => Some(a.clone()),
            _ => None,
        })
        .await;
    assert_eq!(ack.version, 1);
    assert_eq!(ack.rejected.len(), 1, "{ack:?}");
    assert_eq!(ack.rejected[0].target_id, "t-bad");
    assert!(!ack.rejected[0].reason.is_empty());

    // --- the accepted target runs and its summary reaches the server ------
    let run_event = c1
        .wait("run summary of t-good", |m| match m {
            Msg::Outbox(b) => b
                .events
                .iter()
                .find(|e| is_run_summary_for(e, "t-good"))
                .cloned(),
            _ => None,
        })
        .await;
    let Some(pb::outbox_event::Event::RunSummary(summary)) = &run_event.event else {
        panic!("not a run summary");
    };
    assert_eq!(summary.resolved_ip, "1.1.1.1");
    assert!(summary.dest_reached);
    assert_eq!(summary.hop_count, 3);
    assert!(
        c1.events
            .iter()
            .any(|e| matches!(e.event, Some(pb::outbox_event::Event::PathObserved(_)))),
        "the first path of a target is announced"
    );
    // Deliberately not acked: it must come again after the reconnect.

    // --- QueryRequest -> QueryResponse ------------------------------------
    let r = c1.query("q1", runs_query("t-good", true)).await;
    assert!(r.error.is_empty(), "{}", r.error);
    assert!(!r.runs.is_empty());
    let first = &r.runs[0];
    assert_eq!(first.summary.as_ref().expect("summary").target_id, "t-good");
    assert_eq!(first.hops.len(), 3);
    assert_eq!(first.hops[2].addrs[0].ip, "1.1.1.1");

    let r = c1.query("q2", runs_query("t-good", false)).await;
    assert!(r.error.is_empty());
    assert!(!r.runs.is_empty());
    assert!(
        r.runs.iter().all(|d| d.hops.is_empty()),
        "hops only on request"
    );

    let r = c1.query("q3", runs_query("nobody", true)).await;
    assert!(r.error.is_empty());
    assert!(r.runs.is_empty());

    let r = c1.query("q4", None).await;
    assert!(!r.error.is_empty(), "an empty query is an error");

    // --- ad-hoc flow ---------------------------------------------------------
    c1.send(adhoc("adhoc-1", "1.1.1.1", 3)).await;
    let updates = c1.adhoc_updates("adhoc-1").await;
    let rounds: Vec<u32> = updates.iter().map(|u| u.round).collect();
    assert_eq!(rounds, vec![1, 2, 3], "one update per round");
    assert!(updates[..2].iter().all(|u| !u.done));
    let last = updates.last().expect("updates");
    assert!(last.done && last.error.is_empty());
    assert_eq!(last.resolved_ip, "1.1.1.1");
    assert_eq!(last.hops.len(), 3);
    assert_eq!(last.hops[2].sent, 3, "stats are cumulative");

    // A private target is refused (server setting off) with a final error.
    c1.send(adhoc("adhoc-2", "10.1.2.3", 3)).await;
    let updates = c1.adhoc_updates("adhoc-2").await;
    assert_eq!(updates.len(), 1);
    assert!(updates[0].done && !updates[0].error.is_empty());

    // --- heartbeat (the first one is sent right after the Welcome) --------
    assert!(!c1.heartbeats.is_empty(), "heartbeat missing");
    let hb = c1.heartbeats.last().expect("heartbeat");
    assert!(hb.sent_at_ms > 0);
    assert!(hb.cert_not_after_ms > now_ms());

    // --- reconnect: config version is remembered, unacked events return ----
    let cert_before = c1.cert_der.clone();
    drop(c1);
    let mut c2 = h.accept().await;
    assert_eq!(c2.cert_der, cert_before);
    let hello2 = c2.hello().await;
    assert_eq!(
        hello2.config_version, 1,
        "applied config survives a reconnect"
    );
    c2.welcome(seeded[4]).await;
    let resent = c2
        .wait("resent run summary", |m| match m {
            Msg::Outbox(b) => b.events.iter().find(|e| e.seq == run_event.seq).cloned(),
            _ => None,
        })
        .await;
    assert_eq!(
        resent, run_event,
        "at-least-once: identical event, same seq"
    );
    let max_seq = c2.events.iter().map(|e| e.seq).max().expect("events");
    c2.ack(max_seq).await;
    h.wait_backlog(0).await;

    // A Welcome that already covers everything drains the outbox as well.
    drop(c2);
    let mut c3 = h.accept().await;
    c3.hello().await;
    c3.welcome(u64::MAX).await;
    c3.wait("a heartbeat", |m| {
        matches!(m, Msg::Heartbeat(_)).then_some(())
    })
    .await;
    h.wait_backlog(0).await;

    h.shutdown().await;
}

/// At most four unacked batches of 256 events are in flight.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outbox_window_is_four_batches_of_256() {
    let (mut h, link) = Harness::prepare(&Options::default()).await;
    let seeded = seed_outbox(&h.store, 5 * 256 + 10).await;
    h.run(link);

    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(0).await;

    let mut batches = Vec::new();
    for _ in 0..4 {
        batches.push(c.outbox().await);
    }
    assert!(batches.iter().all(|b| b.events.len() == 256));
    let flat: Vec<u64> = batches
        .iter()
        .flat_map(|b| b.events.iter().map(|e| e.seq))
        .collect();
    assert_eq!(flat, seeded[..1024], "sent in seq order without gaps");

    // The window is full: no fifth batch until something is acked.
    let quiet = tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            match c.rx.message().await {
                Ok(Some(m)) if matches!(m.msg, Some(Msg::Outbox(_))) => return,
                Ok(Some(_)) => {}
                _ => std::future::pending::<()>().await,
            }
        }
    })
    .await;
    assert!(
        quiet.is_err(),
        "a fifth batch was sent while four were unacked"
    );

    // Acking the first batch frees one slot.
    c.ack(seeded[255]).await;
    let fifth = c.outbox().await;
    assert_eq!(fifth.events.len(), 256);
    assert_eq!(fifth.events[0].seq, seeded[1024]);

    // Acking everything sent so far releases the remainder (10 events).
    c.ack(seeded[5 * 256 - 1]).await;
    let last = c.outbox().await;
    assert_eq!(last.events.len(), 10);
    assert_eq!(last.events[9].seq, seeded[5 * 256 + 9]);

    c.ack(seeded[5 * 256 + 9]).await;
    h.wait_backlog(0).await;
    h.shutdown().await;
}

/// A certificate that expires soon is renewed over the session and the agent
/// reconnects with the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_is_renewed_and_used_for_the_next_session() {
    let mut h = Harness::start(Options {
        agent_cert_days: 2,
        ..Options::default()
    })
    .await;
    let old_cert = std::fs::read_to_string(h.data_dir.cert_path()).unwrap();
    let old_key = std::fs::read_to_string(h.data_dir.key_path()).unwrap();
    assert!(Identity::load(&h.data_dir).unwrap().needs_renewal(now_ms()));

    let mut c1 = h.accept().await;
    c1.hello().await;
    c1.welcome(0).await;
    let req = c1
        .wait("RenewRequest", |m| match m {
            Msg::RenewRequest(r) => Some(r.clone()),
            _ => None,
        })
        .await;
    assert!(req.csr_pem.contains("CERTIFICATE REQUEST"));
    let new_cert = h.ca.renew(&h.agent_id, &req.csr_pem, 365);
    c1.send(pb::server_message::Msg::RenewResponse(pb::RenewResponse {
        cert_pem: new_cert.pem(),
        error: String::new(),
    }))
    .await;

    // The agent drops the session and dials again with the new certificate.
    let mut c2 = h.accept().await;
    assert_eq!(c2.cert_der, new_cert.der().to_vec());
    assert_ne!(c2.cert_der, c1.cert_der);
    c2.hello().await;
    c2.welcome(0).await;

    let on_disk = Identity::load(&h.data_dir).unwrap();
    assert_eq!(on_disk.cert_pem, new_cert.pem());
    assert_ne!(on_disk.cert_pem, old_cert);
    assert_ne!(
        on_disk.key_pem, old_key,
        "a fresh key accompanies the new cert"
    );
    assert!(!on_disk.needs_renewal(now_ms()));

    // The new session works and does not ask again.
    c2.send(config(7, vec![])).await;
    let ack = c2
        .wait("ConfigAck", |m| match m {
            Msg::ConfigAck(a) => Some(a.clone()),
            Msg::RenewRequest(_) => panic!("renewed twice"),
            _ => None,
        })
        .await;
    assert_eq!(ack.version, 7);
    h.shutdown().await;
}

/// A refused renewal leaves the session and the old certificate alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_renewal_keeps_the_session() {
    let mut h = Harness::start(Options {
        agent_cert_days: 2,
        ..Options::default()
    })
    .await;
    let old_cert = std::fs::read_to_string(h.data_dir.cert_path()).unwrap();

    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(0).await;
    c.wait("RenewRequest", |m| {
        matches!(m, Msg::RenewRequest(_)).then_some(())
    })
    .await;
    c.send(pb::server_message::Msg::RenewResponse(pb::RenewResponse {
        cert_pem: String::new(),
        error: "not now".to_string(),
    }))
    .await;

    c.send(config(3, vec![])).await;
    let ack = c
        .wait("ConfigAck", |m| match m {
            Msg::ConfigAck(a) => Some(a.clone()),
            _ => None,
        })
        .await;
    assert_eq!(ack.version, 3);
    assert_eq!(
        std::fs::read_to_string(h.data_dir.cert_path()).unwrap(),
        old_cert
    );
    h.shutdown().await;
}

/// A refused renewal is not retried on the next connection: the retry gate
/// outlives the session, so a flapping link cannot hammer the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_renewal_is_not_retried_after_reconnect() {
    let mut h = Harness::start(Options {
        agent_cert_days: 2,
        ..Options::default()
    })
    .await;
    let mut c1 = h.accept().await;
    c1.hello().await;
    c1.welcome(0).await;
    c1.wait("RenewRequest", |m| {
        matches!(m, Msg::RenewRequest(_)).then_some(())
    })
    .await;
    c1.send(pb::server_message::Msg::RenewResponse(pb::RenewResponse {
        cert_pem: String::new(),
        error: "not now".to_string(),
    }))
    .await;
    drop(c1);

    let mut c2 = h.accept().await;
    c2.hello().await;
    c2.welcome(0).await;
    c2.send(config(4, vec![])).await;
    let ack = c2
        .wait("ConfigAck", |m| match m {
            Msg::ConfigAck(a) => Some(a.clone()),
            Msg::RenewRequest(_) => panic!("renewal retried right after a refusal"),
            _ => None,
        })
        .await;
    assert_eq!(ack.version, 4);
    h.shutdown().await;
}

/// A renewal request that never got an answer (session died) is not repeated
/// immediately on the next connection either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unanswered_renewal_is_not_repeated_on_every_reconnect() {
    let mut h = Harness::start(Options {
        agent_cert_days: 2,
        ..Options::default()
    })
    .await;
    let mut c1 = h.accept().await;
    c1.hello().await;
    c1.welcome(0).await;
    c1.wait("RenewRequest", |m| {
        matches!(m, Msg::RenewRequest(_)).then_some(())
    })
    .await;
    drop(c1);

    let mut c2 = h.accept().await;
    c2.hello().await;
    c2.welcome(0).await;
    c2.send(config(5, vec![])).await;
    c2.wait("ConfigAck", |m| match m {
        Msg::ConfigAck(_) => Some(()),
        Msg::RenewRequest(_) => panic!("renewal repeated on reconnect"),
        _ => None,
    })
    .await;
    h.shutdown().await;
}

/// An ack can only cover what was sent: a bogus, larger number must not
/// delete events the server never saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ack_beyond_what_was_sent_is_clamped() {
    let mut h = Harness::start(Options::default()).await;
    let total = 1_100usize;
    let seqs = seed_outbox(&h.store, total).await;
    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(0).await;
    // The window is 4 x 256 events; the rest is not sent yet.
    while c.events.len() < 1_024 {
        c.outbox().await;
    }
    c.ack(u64::MAX).await;
    // After the (clamped) ack the remaining events are sent; none was lost.
    while c.events.len() < total {
        c.outbox().await;
    }
    let got: Vec<u64> = c.events.iter().map(|e| e.seq).collect();
    assert_eq!(got, seqs);
    h.wait_backlog(u64::try_from(total - 1_024).unwrap()).await;
    h.shutdown().await;
}

/// A Welcome that claims a sequence number the local counter has not reached
/// raises the counter, so new events never collide with stored ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn welcome_raises_the_sequence_counter() {
    let mut h = Harness::start(Options::default()).await;
    let ahead = u64::try_from(now_ms()).unwrap() + 1_000_000_000;
    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(ahead).await;
    let mut next = 0;
    for _ in 0..200 {
        next = h.store.run(|c| outbox::next_seq(c)).await.unwrap();
        if next > ahead {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(next > ahead, "next_seq {next} must exceed {ahead}");
    h.shutdown().await;
}

/// An absurd Welcome ("everything is stored") drains the outbox but does not
/// push the sequence counter anywhere near overflow.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn absurd_welcome_does_not_exhaust_the_sequence_counter() {
    let mut h = Harness::start(Options::default()).await;
    let before = h.store.run(|c| outbox::next_seq(c)).await.unwrap();
    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(u64::MAX).await;
    c.wait("a heartbeat", |m| {
        matches!(m, Msg::Heartbeat(_)).then_some(())
    })
    .await;
    let after = h.store.run(|c| outbox::next_seq(c)).await.unwrap();
    assert_eq!(after, before);
    assert_eq!(seed_outbox(&h.store, 1).await, vec![before]);
    h.shutdown().await;
}

/// Cancelling an ad-hoc session stops its updates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adhoc_cancel_stops_updates() {
    let mut h = Harness::start(Options {
        round_delay: Duration::from_millis(150),
        ..Options::default()
    })
    .await;
    let mut c = h.accept().await;
    c.hello().await;
    c.welcome(0).await;

    c.send(adhoc("slow", "1.1.1.1", 50)).await;
    let first = c
        .wait("first update", |m| match m {
            Msg::AdhocUpdate(u) if u.session_id == "slow" => Some(u.clone()),
            _ => None,
        })
        .await;
    assert_eq!(first.round, 1);
    assert!(!first.done);
    c.send(pb::server_message::Msg::AdhocCancel(pb::AdhocCancel {
        session_id: "slow".to_string(),
    }))
    .await;

    // After the cancel at most the update already in flight may still arrive.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut stray = 0;
    while let Ok(Ok(Some(m))) =
        tokio::time::timeout(Duration::from_millis(600), c.rx.message()).await
    {
        if matches!(m.msg, Some(Msg::AdhocUpdate(_))) {
            stray += 1;
        }
    }
    assert!(stray <= 2, "{stray} updates after the cancel");
    h.shutdown().await;
}

/// A client certificate from an unknown CA never gets a session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untrusted_client_certificate_is_refused() {
    let mut h = Harness::start(Options {
        foreign_agent_ca: true,
        ..Options::default()
    })
    .await;
    let got = tokio::time::timeout(Duration::from_millis(1500), h.conns.recv()).await;
    assert!(got.is_err(), "the server accepted an untrusted certificate");
    assert!(!h.link_task.is_finished(), "the agent keeps retrying");
    h.shutdown().await;
}

/// Messages queued for a dead session are not lost: events produced while
/// disconnected are sent after the next Welcome.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_created_while_offline_are_sent_after_reconnect() {
    let mut h = Harness::start(Options::default()).await;
    let mut c1 = h.accept().await;
    c1.hello().await;
    c1.welcome(0).await;
    drop(c1);

    // Offline: the agent keeps working (here: events are appended directly).
    let seeded = seed_outbox(&h.store, 3).await;
    let mut pending: VecDeque<u64> = seeded.iter().copied().collect();

    let mut c2 = h.accept().await;
    c2.hello().await;
    c2.welcome(0).await;
    while !pending.is_empty() {
        let b = c2.outbox().await;
        for e in b.events {
            if pending.front() == Some(&e.seq) {
                pending.pop_front();
            }
        }
    }
    c2.ack(seeded[2]).await;
    h.wait_backlog(0).await;
    h.shutdown().await;
}
