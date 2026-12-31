//! Ad-hoc (live) traces started from the UI.
//!
//! Each session streams one [`pb::AdhocUpdate`] per completed round and ends
//! with an update whose `done` flag is set (carrying an `error` when it
//! failed). A cancelled session stops sending immediately.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use mtr_core::HopObservation;
use mtr_core::safety::{self, SafetyPolicy};
use mtr_proto as pb;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::asn::AsnResolver;
use crate::convert::hop_stat;
use crate::probe::{
    ProbeError, ProbeRequest, Prober, RoundCallback, adhoc_first_sequence, can_share_flow,
};
use crate::resolve::resolve_host;

/// Outgoing half of the current session stream.
pub type Outgoing = mpsc::Sender<pb::AgentMessage>;

/// A running session.
struct Running {
    cancel: CancellationToken,
    /// Selects the sequence range, unique among running sessions.
    slot: u16,
}

/// Tracks running ad-hoc sessions and enforces the concurrency limit.
pub struct AdhocManager {
    prober: Arc<dyn Prober>,
    asn: Arc<AsnResolver>,
    sessions: Arc<Mutex<HashMap<String, Running>>>,
}

fn lock(m: &Mutex<HashMap<String, Running>>) -> MutexGuard<'_, HashMap<String, Running>> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl AdhocManager {
    /// Creates a manager using the given prober and ASN/DNS resolver.
    pub fn new(prober: Arc<dyn Prober>, asn: Arc<AsnResolver>) -> Self {
        Self {
            prober,
            asn,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[cfg(test)]
    /// Number of sessions currently running.
    pub fn active(&self) -> usize {
        lock(&self.sessions).len()
    }

    /// Starts a session. Problems (limit reached, invalid parameters, ...)
    /// are reported to the server as a final `AdhocUpdate` with `error` set.
    pub fn start(&self, req: pb::AdhocRequest, policy: SafetyPolicy, out: Outgoing) {
        let session_id = req.session_id.clone();
        let cancel = CancellationToken::new();
        let slot;
        {
            let mut sessions = lock(&self.sessions);
            let refusal = if sessions.contains_key(&session_id) {
                Some("session id already in use".to_string())
            } else if sessions.len() >= safety::limits::MAX_ADHOC_CONCURRENT_PER_AGENT {
                Some(format!(
                    "too many concurrent ad-hoc traces (limit {})",
                    safety::limits::MAX_ADHOC_CONCURRENT_PER_AGENT
                ))
            } else {
                None
            };
            if let Some(error) = refusal {
                drop(sessions);
                tokio::spawn(async move {
                    let _ = out.send(final_update(&session_id, 0, error, "")).await;
                });
                return;
            }
            slot = (0..)
                .find(|s| sessions.values().all(|r| r.slot != *s))
                .unwrap_or_default();
            sessions.insert(
                session_id.clone(),
                Running {
                    cancel: cancel.clone(),
                    slot,
                },
            );
        }
        let prober = Arc::clone(&self.prober);
        let asn = Arc::clone(&self.asn);
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            run_session(req, policy, out, prober, asn, cancel, slot).await;
            lock(&sessions).remove(&session_id);
        });
    }

    /// Cancels one session; no further updates are sent for it.
    pub fn cancel(&self, session_id: &str) {
        if let Some(running) = lock(&self.sessions).get(session_id) {
            running.cancel.cancel();
        }
    }

    /// Cancels every session (the stream they report on is gone).
    pub fn cancel_all(&self) {
        for running in lock(&self.sessions).values() {
            running.cancel.cancel();
        }
    }
}

fn final_update(
    session_id: &str,
    round: u32,
    error: String,
    resolved_ip: &str,
) -> pb::AgentMessage {
    update_message(pb::AdhocUpdate {
        session_id: session_id.to_string(),
        round,
        hops: Vec::new(),
        done: true,
        error,
        resolved_ip: resolved_ip.to_string(),
    })
}

fn update_message(u: pb::AdhocUpdate) -> pb::AgentMessage {
    pb::AgentMessage {
        msg: Some(pb::agent_message::Msg::AdhocUpdate(u)),
    }
}

/// Validates the request and resolves its host.
async fn prepare(
    req: &pb::AdhocRequest,
    policy: &SafetyPolicy,
) -> Result<(crate::config::ProbeParams, IpAddr), String> {
    let params = crate::config::parse_probe_params(
        req.protocol,
        req.port,
        req.rounds,
        req.max_ttl,
        req.multipath,
        req.address_family,
    )?;
    safety::validate_host(&req.host, policy).map_err(|e| e.to_string())?;
    let ip = resolve_host(&req.host, params.family, policy).await?;
    Ok((params, ip))
}

async fn run_session(
    req: pb::AdhocRequest,
    policy: SafetyPolicy,
    out: Outgoing,
    prober: Arc<dyn Prober>,
    asn: Arc<AsnResolver>,
    cancel: CancellationToken,
    slot: u16,
) {
    let session_id = req.session_id.clone();
    let prepared = tokio::select! {
        () = cancel.cancelled() => return,
        r = prepare(&req, &policy) => r,
    };
    let (params, ip) = match prepared {
        Ok(p) => p,
        Err(error) => {
            send(&out, &cancel, final_update(&session_id, 0, error, "")).await;
            return;
        }
    };
    let resolved_ip = ip.to_string();
    let share = can_share_flow(params.protocol, params.multipath, ip);
    let flow_key = if share && !req.flow_key.is_empty() {
        req.flow_key.clone()
    } else {
        session_id.clone()
    };

    let (round_tx, mut round_rx) = mpsc::unbounded_channel::<(u32, Vec<HopObservation>)>();
    let on_round: RoundCallback = Arc::new(move |round, hops| {
        let _ = round_tx.send((round, hops.to_vec()));
    });
    let trace = tokio::spawn(prober.trace(ProbeRequest {
        target_id: session_id.clone(),
        flow_key,
        first_sequence: share.then(|| adhoc_first_sequence(slot)),
        ip,
        protocol: params.protocol,
        port: params.port,
        rounds: params.rounds,
        max_ttl: params.max_ttl,
        multipath: params.multipath,
        cancel: cancel.clone(),
        on_round: Some(on_round),
        hold: None,
    }));
    tokio::pin!(trace);

    let mut names: HashMap<IpAddr, Option<String>> = HashMap::new();
    let mut done_sent = false;
    let mut result = None;
    loop {
        tokio::select! {
            Some((round, hops)) = round_rx.recv() => {
                done_sent |= send_round(&out, &cancel, &asn, &mut names, &session_id, &resolved_ip, params.rounds, round, hops).await;
            }
            joined = &mut trace, if result.is_none() => {
                result = Some(joined);
                // Drain rounds reported just before the trace finished.
                while let Ok((round, hops)) = round_rx.try_recv() {
                    done_sent |= send_round(&out, &cancel, &asn, &mut names, &session_id, &resolved_ip, params.rounds, round, hops).await;
                }
                break;
            }
        }
    }
    if cancel.is_cancelled() {
        return;
    }
    match result {
        Some(Ok(Ok(obs))) => {
            if !done_sent {
                let mut hops = obs.hops;
                asn.enrich(&mut hops).await;
                asn.enrich_hostnames(&mut hops, &mut names).await;
                let msg = update_message(pb::AdhocUpdate {
                    session_id,
                    round: params.rounds,
                    hops: hops.iter().map(hop_stat).collect(),
                    done: true,
                    error: String::new(),
                    resolved_ip,
                });
                send(&out, &cancel, msg).await;
            }
        }
        Some(Ok(Err(ProbeError::Cancelled))) => {}
        Some(Ok(Err(ProbeError::Failed(error)))) => {
            send(
                &out,
                &cancel,
                final_update(&session_id, 0, error, &resolved_ip),
            )
            .await;
        }
        Some(Err(join_error)) => {
            let error = format!("trace task failed: {join_error}");
            send(
                &out,
                &cancel,
                final_update(&session_id, 0, error, &resolved_ip),
            )
            .await;
        }
        None => {}
    }
}

/// Enriches and sends the update of one round. Returns whether it was the
/// final (`done`) update.
#[allow(clippy::too_many_arguments)]
async fn send_round(
    out: &Outgoing,
    cancel: &CancellationToken,
    asn: &AsnResolver,
    names: &mut HashMap<IpAddr, Option<String>>,
    session_id: &str,
    resolved_ip: &str,
    rounds: u32,
    round: u32,
    mut hops: Vec<HopObservation>,
) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    asn.enrich(&mut hops).await;
    asn.enrich_hostnames(&mut hops, names).await;
    let done = round >= rounds;
    let msg = update_message(pb::AdhocUpdate {
        session_id: session_id.to_string(),
        round,
        hops: hops.iter().map(hop_stat).collect(),
        done,
        error: String::new(),
        resolved_ip: resolved_ip.to_string(),
    });
    send(out, cancel, msg).await;
    done
}

/// Sends unless the session was cancelled meanwhile.
async fn send(out: &Outgoing, cancel: &CancellationToken, msg: pb::AgentMessage) {
    if cancel.is_cancelled() {
        return;
    }
    tokio::select! {
        () = cancel.cancelled() => {}
        _ = out.send(msg) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::probe::fake::FakeProber;

    fn request(id: &str, host: &str, rounds: u32) -> pb::AdhocRequest {
        pb::AdhocRequest {
            session_id: id.into(),
            host: host.into(),
            protocol: pb::Protocol::Icmp as i32,
            port: 0,
            rounds,
            max_ttl: 30,
            multipath: pb::MultipathStrategy::Paris as i32,
            address_family: pb::AddressFamily::Unspecified as i32,
            flow_key: String::new(),
        }
    }

    fn manager(prober: Arc<FakeProber>) -> AdhocManager {
        AdhocManager::new(prober, Arc::new(AsnResolver::disabled()))
    }

    async fn next_update(rx: &mut mpsc::Receiver<pb::AgentMessage>) -> pb::AdhocUpdate {
        let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timely update")
            .expect("open channel");
        match msg.msg {
            Some(pb::agent_message::Msg::AdhocUpdate(u)) => u,
            other => panic!("unexpected message {other:?}"),
        }
    }

    const PUBLIC: SafetyPolicy = SafetyPolicy {
        allow_private: false,
    };
    const LAB: SafetyPolicy = SafetyPolicy {
        allow_private: true,
    };

    #[tokio::test]
    async fn streams_one_update_per_round_and_ends_done() {
        let m = manager(FakeProber::new());
        let (tx, mut rx) = mpsc::channel(16);
        m.start(request("s1", "10.1.2.3", 3), LAB, tx);
        for round in 1..=3 {
            let u = next_update(&mut rx).await;
            assert_eq!((u.session_id.as_str(), u.round), ("s1", round));
            assert_eq!(u.done, round == 3);
            assert!(u.error.is_empty());
            assert_eq!(u.resolved_ip, "10.1.2.3");
            assert_eq!(u.hops.len(), 3);
            assert_eq!(u.hops[2].addrs[0].ip, "10.1.2.3");
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while m.active() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("session cleaned up");
        assert!(rx.try_recv().is_err(), "nothing after the done update");
    }

    #[tokio::test]
    async fn follows_the_flow_of_its_target_with_a_separate_sequence_range() {
        let prober = FakeProber::with_delay(Duration::from_millis(100));
        let m = manager(prober.clone());
        let (tx, mut rx) = mpsc::channel(64);
        let with_key = |id: &str, protocol: pb::Protocol| pb::AdhocRequest {
            flow_key: "target-1".into(),
            protocol: protocol as i32,
            ..request(id, "10.1.2.3", 1)
        };
        m.start(with_key("a", pb::Protocol::Icmp), LAB, tx.clone());
        m.start(with_key("b", pb::Protocol::Icmp), LAB, tx.clone());
        for _ in 0..2 {
            assert!(next_update(&mut rx).await.done);
        }
        {
            let requests = prober.requests.lock().expect("lock");
            assert!(requests.iter().all(|r| r.flow_key == "target-1"));
            let mut first: Vec<_> = requests.iter().map(|r| r.first_sequence).collect();
            first.sort_unstable();
            assert_eq!(first, [Some(1024), Some(1024 + 8192)]);
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while m.active() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("sessions cleaned up");

        // No flow to share: TCP, or no matching target.
        m.start(with_key("c", pb::Protocol::Tcp), LAB, tx.clone());
        m.start(request("d", "10.1.2.3", 1), LAB, tx);
        for _ in 0..2 {
            assert!(next_update(&mut rx).await.done);
        }
        let requests = prober.requests.lock().expect("lock");
        let by_id = |id: &str| requests.iter().find(|r| r.target_id == id).expect("traced");
        assert_eq!(by_id("c").flow_key, "c");
        assert_eq!(by_id("c").first_sequence, None);
        assert_eq!(by_id("d").flow_key, "d");
    }

    #[tokio::test]
    async fn rejects_private_targets_without_permission() {
        let m = manager(FakeProber::new());
        let (tx, mut rx) = mpsc::channel(4);
        m.start(request("s", "10.1.2.3", 2), PUBLIC, tx);
        let u = next_update(&mut rx).await;
        assert!(u.done && !u.error.is_empty(), "{u:?}");
    }

    #[tokio::test]
    async fn rejects_bad_parameters() {
        let m = manager(FakeProber::new());
        let (tx, mut rx) = mpsc::channel(4);
        m.start(request("s", "10.1.2.3", 500), LAB, tx);
        let u = next_update(&mut rx).await;
        assert!(u.done && !u.error.is_empty());
    }

    #[tokio::test]
    async fn trace_failure_ends_with_error() {
        let prober = FakeProber::new();
        *prober.fail_with.lock().expect("lock") = Some("socket exploded".into());
        let m = manager(prober);
        let (tx, mut rx) = mpsc::channel(4);
        m.start(request("s", "10.1.2.3", 2), LAB, tx);
        let u = next_update(&mut rx).await;
        assert!(u.done);
        assert_eq!(u.error, "socket exploded");
    }

    #[tokio::test]
    async fn limits_concurrency_and_cancel_stops_updates() {
        let m = manager(FakeProber::with_delay(Duration::from_millis(100)));
        let (tx, mut rx) = mpsc::channel(64);
        m.start(request("a", "10.1.2.3", 50), LAB, tx.clone());
        m.start(request("b", "10.1.2.4", 50), LAB, tx.clone());
        m.start(request("c", "10.1.2.5", 50), LAB, tx.clone());
        // The third one is refused right away.
        loop {
            let u = next_update(&mut rx).await;
            if u.session_id == "c" {
                assert!(u.done && u.error.contains("too many"), "{u:?}");
                break;
            }
        }
        m.cancel("a");
        m.cancel("b");
        tokio::time::timeout(Duration::from_secs(2), async {
            while m.active() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("sessions end after cancel");
        while rx.try_recv().is_ok() {}
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(rx.try_recv().is_err(), "no updates after cancel");
    }

    #[tokio::test]
    async fn duplicate_session_ids_are_refused() {
        let m = manager(FakeProber::with_delay(Duration::from_millis(100)));
        let (tx, mut rx) = mpsc::channel(64);
        m.start(request("a", "10.1.2.3", 50), LAB, tx.clone());
        m.start(request("a", "10.1.2.3", 50), LAB, tx);
        loop {
            let u = next_update(&mut rx).await;
            if u.done {
                assert!(u.error.contains("already in use"));
                break;
            }
        }
        m.cancel_all();
    }
}
