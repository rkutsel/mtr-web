//! The probe engine: a [`Prober`] trait plus the Trippy-backed implementation.
//!
//! Trippy's tracer is blocking, so every trace runs on a blocking thread.
//! It has no cancel hook; cancellation is implemented by unwinding out of the
//! per-round callback with a private marker payload, which `catch_unwind`
//! turns into [`ProbeError::Cancelled`].

use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use mtr_core::{AddrObservation, HopObservation, RunObservation};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
use trippy_core::{
    Builder, Hop, MultipathStrategy as TMultipath, Port, PortDirection,
    PrivilegeMode as TPrivilege, Protocol as TProto, State,
};

use crate::config::{DEFAULT_TCP_PORT, DEFAULT_UDP_PORT, Multipath, PrivilegeMode, Proto, now_ms};

/// Called after each completed round with the 1-based round number and the
/// cumulative per-hop statistics so far.
pub type RoundCallback = Arc<dyn Fn(u32, &[HopObservation]) + Send + Sync>;

/// One trace to perform.
#[derive(Clone)]
pub struct ProbeRequest {
    /// Id stored in the resulting observation (target id, or session id for
    /// ad-hoc traces).
    pub target_id: String,
    /// What the flow identity is derived from: the target id, also for an
    /// ad-hoc trace of a scheduled target.
    pub flow_key: String,
    /// First sequence number, or Trippy's default. Traces that share a flow and
    /// run at the same moment need separate ranges to tell their replies apart.
    pub first_sequence: Option<u16>,
    /// The already-resolved, already-safety-checked destination.
    pub ip: IpAddr,
    /// Probe protocol.
    pub protocol: Proto,
    /// Destination port (0 = protocol default).
    pub port: u16,
    /// Number of probe rounds.
    pub rounds: u32,
    /// Maximum TTL.
    pub max_ttl: u8,
    /// Multipath strategy.
    pub multipath: Multipath,
    /// Cancels the trace as soon as the current round completes.
    pub cancel: CancellationToken,
    /// Optional per-round progress callback.
    pub on_round: Option<RoundCallback>,
    /// A concurrency permit the trace keeps until its work has really
    /// finished. A prober moves it into the thread doing the blocking work,
    /// so aborting the awaiting task cannot release the permit while the
    /// probe is still running.
    pub hold: Option<Arc<OwnedSemaphorePermit>>,
}

impl std::fmt::Debug for ProbeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeRequest")
            .field("target_id", &self.target_id)
            .field("ip", &self.ip)
            .field("protocol", &self.protocol)
            .field("port", &self.port)
            .field("rounds", &self.rounds)
            .field("max_ttl", &self.max_ttl)
            .field("multipath", &self.multipath)
            .finish_non_exhaustive()
    }
}

/// Why a trace did not produce an observation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// The request's cancellation token fired.
    #[error("trace cancelled")]
    Cancelled,
    /// The probe engine failed (sockets, permissions, network).
    #[error("{0}")]
    Failed(String),
}

/// Performs MTR-style traces.
pub trait Prober: Send + Sync + 'static {
    /// Runs the trace described by `req` to completion.
    fn trace(&self, req: ProbeRequest) -> BoxFuture<'static, Result<RunObservation, ProbeError>>;

    /// Why `protocol` cannot be probed with the privilege mode this prober
    /// currently uses, or `None` when it can. Targets that cannot be probed
    /// are rejected up front instead of silently recording 100% loss.
    fn unsupported(&self, _protocol: Proto) -> Option<String> {
        None
    }
}

/// Marker payload used to unwind out of Trippy on cancellation.
struct CancelMarker;

const MODE_UNKNOWN: u8 = 0;
const MODE_PRIVILEGED: u8 = 1;
const MODE_UNPRIVILEGED: u8 = 2;

/// Prober backed by `trippy-core`.
pub struct TrippyProber {
    mode: PrivilegeMode,
    /// Cached outcome of `auto` mode.
    resolved: Arc<AtomicU8>,
}

impl TrippyProber {
    /// Creates a prober with the given privilege policy.
    pub fn new(mode: PrivilegeMode) -> Self {
        Self {
            mode,
            resolved: Arc::new(AtomicU8::new(MODE_UNKNOWN)),
        }
    }
}

impl Prober for TrippyProber {
    fn trace(&self, req: ProbeRequest) -> BoxFuture<'static, Result<RunObservation, ProbeError>> {
        let mode = self.mode;
        let resolved = Arc::clone(&self.resolved);
        Box::pin(async move {
            let started_at_ms = now_ms();
            tokio::task::spawn_blocking(move || {
                // `req` (and with it the concurrency permit) lives until the
                // blocking trace returns, even if the awaiting task is aborted.
                let hold = req.hold.clone();
                let result = trace_blocking(&req, mode, &resolved, started_at_ms);
                drop(hold);
                result
            })
            .await
            .map_err(|e| ProbeError::Failed(format!("probe task failed: {e}")))?
        })
    }

    fn unsupported(&self, protocol: Proto) -> Option<String> {
        if !is_unprivileged(self.mode, &self.resolved) {
            return None;
        }
        unprivileged_unsupported(protocol, cfg!(target_os = "linux")).map(str::to_string)
    }
}

/// Whether probes currently go out through unprivileged sockets. `auto`
/// only counts once an earlier trace settled on them.
fn is_unprivileged(mode: PrivilegeMode, cached: &AtomicU8) -> bool {
    match mode {
        PrivilegeMode::Unprivileged => true,
        PrivilegeMode::Privileged => false,
        PrivilegeMode::Auto => cached.load(Ordering::Relaxed) == MODE_UNPRIVILEGED,
    }
}

/// Why `protocol` cannot work over unprivileged sockets on this OS.
///
/// `linux` selects the Linux rules (a parameter so both platforms are
/// testable everywhere).
fn unprivileged_unsupported(protocol: Proto, linux: bool) -> Option<&'static str> {
    match protocol {
        Proto::Udp => Some(
            "UDP probing needs raw sockets: unprivileged mode cannot receive the ICMP replies \
             UDP probes trigger (use --privilege-mode privileged with root or CAP_NET_RAW)",
        ),
        Proto::Icmp if linux => Some(
            "unprivileged ICMP probing does not work on Linux with this probe engine (it cannot \
             use ping sockets): run with root or CAP_NET_RAW and --privilege-mode privileged",
        ),
        Proto::Icmp | Proto::Tcp => None,
    }
}

/// Which socket modes to attempt for `protocol`, in order. Unprivileged
/// sockets are left out where they cannot work at all, so `auto` does not
/// fall back to a mode that is known to fail.
fn modes_to_try(
    mode: PrivilegeMode,
    cached: &AtomicU8,
    protocol: Proto,
    linux: bool,
) -> Vec<TPrivilege> {
    let mut modes = match mode {
        PrivilegeMode::Privileged => vec![TPrivilege::Privileged],
        PrivilegeMode::Unprivileged => vec![TPrivilege::Unprivileged],
        PrivilegeMode::Auto => match cached.load(Ordering::Relaxed) {
            MODE_PRIVILEGED => vec![TPrivilege::Privileged],
            MODE_UNPRIVILEGED => vec![TPrivilege::Unprivileged],
            _ => vec![TPrivilege::Privileged, TPrivilege::Unprivileged],
        },
    };
    if unprivileged_unsupported(protocol, linux).is_some() {
        modes.retain(|m| *m != TPrivilege::Unprivileged);
    }
    modes
}

fn trace_blocking(
    req: &ProbeRequest,
    mode: PrivilegeMode,
    resolved: &AtomicU8,
    started_at_ms: i64,
) -> Result<RunObservation, ProbeError> {
    let started = Instant::now();
    let linux = cfg!(target_os = "linux");
    let candidates = modes_to_try(mode, resolved, req.protocol, linux);
    if candidates.is_empty() {
        // Only an explicit or already settled unprivileged mode gets here.
        let reason = unprivileged_unsupported(req.protocol, linux)
            .unwrap_or("no usable socket mode for this protocol");
        return Err(ProbeError::Failed(reason.to_string()));
    }
    let mut last_err = String::new();
    let mut last_privilege = candidates[0];
    for (i, privilege) in candidates.iter().copied().enumerate() {
        let rounds_done = AtomicU32::new(0);
        last_privilege = privilege;
        match run_once(req, privilege, &rounds_done) {
            Ok(state) => {
                if mode == PrivilegeMode::Auto {
                    let v = if privilege == TPrivilege::Privileged {
                        MODE_PRIVILEGED
                    } else {
                        MODE_UNPRIVILEGED
                    };
                    if resolved.swap(v, Ordering::Relaxed) != v {
                        tracing::info!(
                            privilege_mode = if v == MODE_PRIVILEGED {
                                "privileged"
                            } else {
                                "unprivileged"
                            },
                            "privilege mode auto-detected"
                        );
                    }
                }
                let (hops, dest_reached) = hops_from_state(&state, req.ip);
                let elapsed = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                return Ok(RunObservation {
                    target_id: req.target_id.clone(),
                    started_at_ms,
                    duration_ms: elapsed,
                    resolved_ip: req.ip,
                    dest_reached,
                    hops,
                });
            }
            Err(RunFailure::Cancelled) => return Err(ProbeError::Cancelled),
            Err(RunFailure::Failed(msg)) => {
                let before_any_round = rounds_done.load(Ordering::Relaxed) == 0;
                last_err = msg;
                // Only fall back when the channel could not even be opened.
                if !before_any_round || i + 1 == candidates.len() {
                    break;
                }
                tracing::debug!(error = %last_err, "privileged probing unavailable, trying unprivileged");
            }
        }
    }
    Err(ProbeError::Failed(describe_failure(
        &last_err,
        last_privilege,
        linux,
    )))
}

/// Adds an actionable hint to well-known socket failures. The hint depends on
/// the socket mode that failed and on the OS (`linux`), because the remedy
/// differs: on Linux unprivileged ICMP is not an alternative to
/// `CAP_NET_RAW`.
fn describe_failure(msg: &str, privilege: TPrivilege, linux: bool) -> String {
    let lower = msg.to_ascii_lowercase();
    let hint = if lower.contains("os error 92") || lower.contains("protocol not available") {
        // ENOPROTOOPT: the kernel refused a socket option the probe engine
        // needs (IP_HDRINCL on a Linux ping socket).
        Some(
            "the kernel rejected a socket option needed for probing; unprivileged ICMP is not \
             supported on Linux, run with root or CAP_NET_RAW and --privilege-mode privileged",
        )
    } else if lower.contains("permission denied") || lower.contains("operation not permitted") {
        Some(match (privilege, linux) {
            (TPrivilege::Privileged, true) => {
                "raw sockets need root or CAP_NET_RAW (systemd: AmbientCapabilities=CAP_NET_RAW, \
                 or setcap cap_net_raw+ep on the binary)"
            }
            (TPrivilege::Privileged, false) => {
                "raw sockets need root; try --privilege-mode unprivileged for ICMP or TCP probes"
            }
            (TPrivilege::Unprivileged, true) => {
                "ping sockets are only open to groups in net.ipv4.ping_group_range"
            }
            (TPrivilege::Unprivileged, false) => "the OS refused the unprivileged socket",
        })
    } else {
        None
    };
    match hint {
        Some(hint) => format!("{msg} ({hint})"),
        None => msg.to_string(),
    }
}

enum RunFailure {
    Cancelled,
    Failed(String),
}

/// The flow identity of a target: Trippy's trace identifier (the ICMP echo
/// id) and, for UDP, the source port. It is derived from the flow key alone,
/// so every run of a target uses the same flow and load-balancing routers keep
/// it on the same path. Two targets can share a value; that only matters when
/// they are probed at the same moment, and replies are still told apart by
/// sequence number.
fn flow_id(flow_key: &str) -> u16 {
    let digest = Sha256::digest(flow_key.as_bytes());
    u16::from_be_bytes([digest[0], digest[1]])
}

/// First sequence number of ad-hoc traces.
const ADHOC_SEQUENCE_BASE: u16 = 1024;
/// Sequence numbers reserved per ad-hoc trace: 100 rounds of 64 hops plus the
/// 512 numbers Trippy accepts beyond the start of a round.
const ADHOC_SEQUENCE_RANGE: u16 = 8192;

/// First sequence number of the ad-hoc trace in `slot`. The ranges stay below
/// 33434, where scheduled runs start.
pub fn adhoc_first_sequence(slot: u16) -> u16 {
    ADHOC_SEQUENCE_BASE + slot * ADHOC_SEQUENCE_RANGE
}

/// Whether simultaneous traces of one flow can be told apart by their sequence
/// range. TCP and classic UDP use the sequence number as source port, so they
/// have no fixed flow to share. Dublin over IPv6 sends the sequence relative to
/// its start, so separate ranges look the same on the wire.
pub fn can_share_flow(protocol: Proto, multipath: Multipath, ip: IpAddr) -> bool {
    match (protocol, multipath) {
        (Proto::Icmp, _) | (Proto::Udp, Multipath::Paris) => true,
        (Proto::Udp, Multipath::Dublin) => ip.is_ipv4(),
        (Proto::Udp, Multipath::Classic) | (Proto::Tcp, _) => false,
    }
}

/// First port of the ephemeral range used as UDP source port.
const SRC_PORT_BASE: u16 = 49152;

/// The UDP source port for a flow: 49152..=65535.
fn udp_source_port(flow: u16) -> u16 {
    SRC_PORT_BASE + flow % (u16::MAX - SRC_PORT_BASE + 1)
}

/// Port layout for the requested protocol and strategy. Combinations that
/// Trippy does not implement are never produced. The multipath strategy only
/// has an effect on UDP: ICMP has no ports and the TCP source port is Trippy's
/// sequence number whatever the strategy.
fn port_direction(protocol: Proto, multipath: Multipath, port: u16, flow: u16) -> PortDirection {
    match protocol {
        Proto::Icmp => PortDirection::None,
        Proto::Tcp => {
            PortDirection::FixedDest(Port(if port == 0 { DEFAULT_TCP_PORT } else { port }))
        }
        Proto::Udp => {
            let dest = Port(if port == 0 { DEFAULT_UDP_PORT } else { port });
            match multipath {
                Multipath::Classic => PortDirection::FixedDest(dest),
                Multipath::Paris | Multipath::Dublin => {
                    PortDirection::FixedBoth(Port(udp_source_port(flow)), dest)
                }
            }
        }
    }
}

fn run_once(
    req: &ProbeRequest,
    privilege: TPrivilege,
    rounds_done: &AtomicU32,
) -> Result<State, RunFailure> {
    let rounds = NonZeroUsize::new(req.rounds.max(1) as usize);
    let flow = flow_id(&req.flow_key);
    let protocol = match req.protocol {
        Proto::Icmp => TProto::Icmp,
        Proto::Udp => TProto::Udp,
        Proto::Tcp => TProto::Tcp,
    };
    let strategy = match req.multipath {
        Multipath::Classic => TMultipath::Classic,
        Multipath::Paris => TMultipath::Paris,
        Multipath::Dublin => TMultipath::Dublin,
    };
    let mut builder = Builder::new(req.ip)
        .privilege_mode(privilege)
        .protocol(protocol)
        .multipath_strategy(strategy)
        .port_direction(port_direction(req.protocol, req.multipath, req.port, flow))
        .trace_identifier(flow)
        .max_rounds(rounds.map(NonZeroUsize::get))
        .max_ttl(req.max_ttl)
        // Keep every RTT of the run (one per round and hop at most): the
        // standard deviation is computed from them, see `sample_stddev_ms`.
        .max_samples(req.rounds.max(1) as usize)
        .max_flows(4);
    if let Some(first) = req.first_sequence {
        builder = builder.initial_sequence(first);
    }
    let tracer = builder
        .build()
        .map_err(|e| RunFailure::Failed(e.to_string()))?;

    let target = req.ip;
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        tracer.run_with(|_round| {
            let n = rounds_done.fetch_add(1, Ordering::Relaxed) + 1;
            if req.cancel.is_cancelled() {
                panic::resume_unwind(Box::new(CancelMarker));
            }
            if let Some(cb) = &req.on_round {
                let (hops, _) = hops_from_state(&tracer.snapshot(), target);
                cb(n, &hops);
            }
        })
    }));
    match outcome {
        Ok(Ok(())) => Ok(tracer.snapshot()),
        Ok(Err(e)) => Err(RunFailure::Failed(e.to_string())),
        Err(payload) if payload.is::<CancelMarker>() => Err(RunFailure::Cancelled),
        Err(payload) => Err(RunFailure::Failed(format!(
            "probe engine panicked: {}",
            panic_message(payload.as_ref())
        ))),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Converts Trippy's per-hop statistics, trimming everything after the first
/// hop that contains the destination. Returns the hops and whether the
/// destination answered.
pub fn hops_from_state(state: &State, target: IpAddr) -> (Vec<HopObservation>, bool) {
    convert_hops(state.hops(), target)
}

/// Sample standard deviation (n - 1) of RTT samples in milliseconds; `None`
/// for fewer than two samples.
///
/// Trippy's own `stddev_ms` is not used: version 0.13 accumulates the squared
/// deviations against the already updated mean, which under-estimates the
/// spread by roughly 10% on a typical ten-round run.
fn sample_stddev_ms(samples: &[Duration]) -> Option<f64> {
    if samples.len() < 2 {
        return None;
    }
    let ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    let n = ms.len() as f64;
    let mean = ms.iter().sum::<f64>() / n;
    let sum_sq: f64 = ms.iter().map(|v| (v - mean).powi(2)).sum();
    Some((sum_sq / (n - 1.0)).sqrt())
}

/// The StDev of a hop: `None` without replies, 0 for a single reply.
fn hop_stddev_ms(hop: &Hop) -> Option<f64> {
    let recv = hop.total_recv();
    if recv == 0 {
        return None;
    }
    // The samples only cover every reply while the buffer was big enough
    // (`max_samples` is the round count); otherwise fall back to Trippy's.
    if hop.samples().len() == recv {
        Some(sample_stddev_ms(hop.samples()).unwrap_or(0.0))
    } else {
        Some(hop.stddev_ms())
    }
}

fn convert_hops(hops: &[Hop], target: IpAddr) -> (Vec<HopObservation>, bool) {
    let mut out = Vec::with_capacity(hops.len());
    let mut reached = false;
    for hop in hops {
        if hop.total_sent() == 0 {
            break;
        }
        let mut addrs: Vec<AddrObservation> = hop
            .addrs_with_counts()
            .map(|(ip, count)| AddrObservation {
                ip: *ip,
                replies: u32::try_from(*count).unwrap_or(u32::MAX),
                asn: None,
                hostname: None,
            })
            .collect();
        addrs.sort_by(|a, b| b.replies.cmp(&a.replies).then(a.ip.cmp(&b.ip)));
        let recv = hop.total_recv();
        let has_target = addrs.iter().any(|a| a.ip == target);
        out.push(HopObservation {
            ttl: hop.ttl(),
            addrs,
            sent: u32::try_from(hop.total_sent()).unwrap_or(u32::MAX),
            recv: u32::try_from(recv).unwrap_or(u32::MAX),
            last_ms: hop.last_ms(),
            best_ms: hop.best_ms(),
            avg_ms: (recv > 0).then(|| hop.avg_ms()),
            worst_ms: hop.worst_ms(),
            stdev_ms: hop_stddev_ms(hop),
        });
        if has_target {
            reached = true;
            break;
        }
    }
    (out, reached)
}

#[cfg(test)]
pub mod fake {
    //! A scriptable prober for scheduler, ad-hoc and link tests.

    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    /// Prober that fabricates a three hop path and records its requests.
    pub struct FakeProber {
        /// Requests received, in order.
        pub requests: Mutex<Vec<ProbeRequest>>,
        /// IP answering at TTL 2 (lets tests change the path).
        pub mid_ip: Mutex<IpAddr>,
        /// Delay per round.
        pub round_delay: Duration,
        /// When set, every trace fails with this message.
        pub fail_with: Mutex<Option<String>>,
        /// Protocols this prober reports as unsupported, like a prober in
        /// unprivileged mode does for UDP.
        pub unsupported: Mutex<Vec<Proto>>,
    }

    impl FakeProber {
        /// A fast fake with the default path.
        pub fn new() -> Arc<Self> {
            Self::with_delay(Duration::ZERO)
        }

        /// A fake that sleeps `delay` per round.
        pub fn with_delay(delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                mid_ip: Mutex::new("10.0.0.2".parse().expect("ip")),
                round_delay: delay,
                fail_with: Mutex::new(None),
                unsupported: Mutex::new(Vec::new()),
            })
        }

        /// Number of traces requested so far.
        pub fn count(&self) -> usize {
            self.requests.lock().expect("lock").len()
        }

        fn hops(&self, dest: IpAddr, rounds_done: u32) -> Vec<HopObservation> {
            let mid = *self.mid_ip.lock().expect("lock");
            let mk = |ttl: u8, ip: IpAddr, rtt: f64| HopObservation {
                ttl,
                addrs: vec![AddrObservation {
                    ip,
                    replies: rounds_done,
                    asn: None,
                    hostname: None,
                }],
                sent: rounds_done,
                recv: rounds_done,
                last_ms: Some(rtt),
                best_ms: Some(rtt),
                avg_ms: Some(rtt),
                worst_ms: Some(rtt),
                stdev_ms: Some(0.0),
            };
            vec![
                mk(1, "10.0.0.1".parse().expect("ip"), 1.0),
                mk(2, mid, 5.0),
                mk(3, dest, 10.0),
            ]
        }
    }

    impl Prober for FakeProber {
        fn unsupported(&self, protocol: Proto) -> Option<String> {
            self.unsupported
                .lock()
                .expect("lock")
                .contains(&protocol)
                .then(|| {
                    format!(
                        "{} probing is not supported by the fake prober",
                        protocol.as_str()
                    )
                })
        }

        fn trace(
            &self,
            req: ProbeRequest,
        ) -> BoxFuture<'static, Result<RunObservation, ProbeError>> {
            // Recorded copies must not pin the caller's concurrency permit.
            self.requests.lock().expect("lock").push(ProbeRequest {
                hold: None,
                ..req.clone()
            });
            let fail = self.fail_with.lock().expect("lock").clone();
            let delay = self.round_delay;
            let hops_for = |n: u32| self.hops(req.ip, n);
            let per_round: Vec<Vec<HopObservation>> = (1..=req.rounds).map(hops_for).collect();
            Box::pin(async move {
                let _hold = req.hold.clone();
                if let Some(msg) = fail {
                    return Err(ProbeError::Failed(msg));
                }
                let started = now_ms();
                for (i, hops) in per_round.iter().enumerate() {
                    if delay > Duration::ZERO {
                        tokio::select! {
                            () = tokio::time::sleep(delay) => {}
                            () = req.cancel.cancelled() => return Err(ProbeError::Cancelled),
                        }
                    }
                    if req.cancel.is_cancelled() {
                        return Err(ProbeError::Cancelled);
                    }
                    if let Some(cb) = &req.on_round {
                        cb(u32::try_from(i + 1).unwrap_or(u32::MAX), hops);
                    }
                }
                Ok(RunObservation {
                    target_id: req.target_id.clone(),
                    started_at_ms: started,
                    duration_ms: 3,
                    resolved_ip: req.ip,
                    dest_reached: true,
                    hops: per_round.last().cloned().unwrap_or_default(),
                })
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_rules_never_use_unimplemented_combinations() {
        assert_eq!(
            port_direction(Proto::Icmp, Multipath::Paris, 0, 7),
            PortDirection::None
        );
        assert_eq!(
            port_direction(Proto::Tcp, Multipath::Dublin, 0, 7),
            PortDirection::FixedDest(Port(80))
        );
        assert_eq!(
            port_direction(Proto::Tcp, Multipath::Paris, 443, 7),
            PortDirection::FixedDest(Port(443))
        );
        assert_eq!(
            port_direction(Proto::Udp, Multipath::Classic, 0, 7),
            PortDirection::FixedDest(Port(33434))
        );
        assert_eq!(
            port_direction(Proto::Udp, Multipath::Paris, 0, 7),
            PortDirection::FixedBoth(Port(49152 + 7), Port(33434))
        );
    }

    #[test]
    fn flow_ids_are_deterministic_per_target() {
        // The same target always probes with the same identity, so a
        // load balancer keeps every run of it on one path.
        assert_eq!(flow_id("target-a"), flow_id("target-a"));
        let ids: std::collections::HashSet<u16> =
            (0..64).map(|i| flow_id(&format!("target-{i}"))).collect();
        assert!(ids.len() > 60, "ids collide too often: {}", ids.len());
    }

    #[test]
    fn adhoc_sequence_ranges_never_overlap() {
        use mtr_core::safety::limits;
        // One probe per hop and round, plus the window Trippy accepts.
        let used = u16::try_from(limits::MAX_ROUNDS * limits::MAX_TTL).expect("fits") + 512;
        let slots = u16::try_from(limits::MAX_ADHOC_CONCURRENT_PER_AGENT).expect("fits");
        for slot in 0..slots {
            let end = adhoc_first_sequence(slot) + used;
            let next = if slot + 1 < slots {
                adhoc_first_sequence(slot + 1)
            } else {
                33434 // where scheduled runs start
            };
            assert!(
                end <= next,
                "slot {slot} ends at {end}, next starts at {next}"
            );
        }
    }

    #[test]
    fn only_flows_separable_by_sequence_are_shared() {
        let v4: IpAddr = "192.0.2.1".parse().expect("ip");
        let v6: IpAddr = "2001:db8::1".parse().expect("ip");
        assert!(can_share_flow(Proto::Icmp, Multipath::Classic, v6));
        assert!(can_share_flow(Proto::Udp, Multipath::Paris, v6));
        assert!(can_share_flow(Proto::Udp, Multipath::Dublin, v4));
        assert!(!can_share_flow(Proto::Udp, Multipath::Dublin, v6));
        assert!(!can_share_flow(Proto::Udp, Multipath::Classic, v4));
        assert!(!can_share_flow(Proto::Tcp, Multipath::Paris, v4));
    }

    #[test]
    fn udp_source_ports_stay_in_the_ephemeral_range() {
        for flow in [0, 1, 16383, 16384, 40000, u16::MAX] {
            let port = udp_source_port(flow);
            assert!((49152..=65535).contains(&port), "flow {flow} -> {port}");
        }
        for i in 0..200 {
            let flow = flow_id(&format!("t{i}"));
            assert!(udp_source_port(flow) >= 49152);
        }
        // Distinct flows within one block keep distinct ports.
        assert_ne!(udp_source_port(1), udp_source_port(2));
    }

    #[test]
    fn modes_respect_cache() {
        let cache = AtomicU8::new(MODE_UNKNOWN);
        assert_eq!(
            modes_to_try(PrivilegeMode::Auto, &cache, Proto::Tcp, true).len(),
            2
        );
        cache.store(MODE_UNPRIVILEGED, Ordering::Relaxed);
        assert_eq!(
            modes_to_try(PrivilegeMode::Auto, &cache, Proto::Tcp, true),
            vec![TPrivilege::Unprivileged]
        );
        assert_eq!(
            modes_to_try(PrivilegeMode::Privileged, &cache, Proto::Tcp, true),
            vec![TPrivilege::Privileged]
        );
    }

    #[test]
    fn auto_never_falls_back_to_unsupported_unprivileged_modes() {
        let cache = AtomicU8::new(MODE_UNKNOWN);
        // UDP needs raw sockets everywhere, ICMP on Linux.
        assert_eq!(
            modes_to_try(PrivilegeMode::Auto, &cache, Proto::Udp, false),
            vec![TPrivilege::Privileged]
        );
        assert_eq!(
            modes_to_try(PrivilegeMode::Auto, &cache, Proto::Icmp, true),
            vec![TPrivilege::Privileged]
        );
        assert_eq!(
            modes_to_try(PrivilegeMode::Auto, &cache, Proto::Icmp, false).len(),
            2
        );
        // An explicit unprivileged mode leaves nothing to try.
        assert!(modes_to_try(PrivilegeMode::Unprivileged, &cache, Proto::Udp, false).is_empty());
        assert!(modes_to_try(PrivilegeMode::Unprivileged, &cache, Proto::Icmp, true).is_empty());
    }

    #[test]
    fn unprivileged_support_matrix() {
        assert!(unprivileged_unsupported(Proto::Udp, true).is_some());
        assert!(unprivileged_unsupported(Proto::Udp, false).is_some());
        assert!(unprivileged_unsupported(Proto::Icmp, true).is_some());
        assert!(unprivileged_unsupported(Proto::Icmp, false).is_none());
        assert!(unprivileged_unsupported(Proto::Tcp, true).is_none());
        assert!(unprivileged_unsupported(Proto::Tcp, false).is_none());
    }

    #[test]
    fn prober_reports_unsupported_protocols_for_its_mode() {
        let unpriv = TrippyProber::new(PrivilegeMode::Unprivileged);
        assert!(unpriv.unsupported(Proto::Udp).is_some());
        assert!(unpriv.unsupported(Proto::Tcp).is_none());
        let privileged = TrippyProber::new(PrivilegeMode::Privileged);
        assert!(privileged.unsupported(Proto::Udp).is_none());
        // Auto only knows once a trace settled on unprivileged sockets.
        let auto = TrippyProber::new(PrivilegeMode::Auto);
        assert!(auto.unsupported(Proto::Udp).is_none());
        auto.resolved.store(MODE_UNPRIVILEGED, Ordering::Relaxed);
        assert!(auto.unsupported(Proto::Udp).is_some());
    }

    #[test]
    fn unsupported_combination_fails_without_probing() {
        let prober = TrippyProber::new(PrivilegeMode::Unprivileged);
        let req = ProbeRequest {
            target_id: "t".into(),
            flow_key: "t".into(),
            first_sequence: None,
            ip: "192.0.2.1".parse().expect("ip"),
            protocol: Proto::Udp,
            port: 0,
            rounds: 1,
            max_ttl: 5,
            multipath: Multipath::Paris,
            cancel: CancellationToken::new(),
            on_round: None,
            hold: None,
        };
        let err = trace_blocking(&req, prober.mode, &prober.resolved, 0).expect_err("rejected");
        assert!(err.to_string().contains("raw sockets"), "{err}");
    }

    #[test]
    fn permission_errors_get_a_hint() {
        let linux_raw = describe_failure(
            "Permission denied (os error 13)",
            TPrivilege::Privileged,
            true,
        );
        assert!(linux_raw.contains("CAP_NET_RAW"), "{linux_raw}");
        // The remedy on Linux is never "try unprivileged".
        assert!(!linux_raw.contains("--privilege-mode unprivileged"));
        let mac_raw = describe_failure(
            "Permission denied (os error 13)",
            TPrivilege::Privileged,
            false,
        );
        assert!(
            mac_raw.contains("--privilege-mode unprivileged"),
            "{mac_raw}"
        );
        let ping = describe_failure(
            "Operation not permitted (os error 1)",
            TPrivilege::Unprivileged,
            true,
        );
        assert!(ping.contains("ping_group_range"), "{ping}");
        assert_eq!(
            describe_failure("boom", TPrivilege::Privileged, true),
            "boom"
        );
    }

    #[test]
    fn enoprotoopt_explains_that_unprivileged_icmp_is_unsupported() {
        let msg = describe_failure(
            "Protocol not available (os error 92)",
            TPrivilege::Unprivileged,
            true,
        );
        assert!(msg.contains("not supported on Linux"), "{msg}");
        assert!(msg.contains("CAP_NET_RAW"), "{msg}");
    }

    fn ms(v: f64) -> Duration {
        Duration::from_secs_f64(v / 1000.0)
    }

    #[test]
    fn stddev_is_the_sample_standard_deviation() {
        // Known data set: mean 5, sum of squared deviations 32, n - 1 = 7.
        let samples: Vec<Duration> = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]
            .into_iter()
            .map(ms)
            .collect();
        let got = sample_stddev_ms(&samples).expect("stddev");
        let want = (32.0_f64 / 7.0).sqrt();
        assert!((got - want).abs() < 1e-6, "{got} vs {want}");
        assert_eq!(sample_stddev_ms(&[ms(3.0)]), None);
        assert_eq!(sample_stddev_ms(&[]), None);
        let flat = sample_stddev_ms(&[ms(3.0), ms(3.0)]).expect("stddev");
        assert!(flat.abs() < 1e-9);
    }

    #[tokio::test]
    async fn fake_prober_reports_rounds_and_cancels() {
        use fake::FakeProber;
        let fake = FakeProber::new();
        let seen = Arc::new(AtomicU32::new(0));
        let seen2 = Arc::clone(&seen);
        let req = ProbeRequest {
            target_id: "t".into(),
            flow_key: "t".into(),
            first_sequence: None,
            ip: "10.9.9.9".parse().expect("ip"),
            protocol: Proto::Icmp,
            port: 0,
            rounds: 3,
            max_ttl: 30,
            multipath: Multipath::Paris,
            cancel: CancellationToken::new(),
            on_round: Some(Arc::new(move |n, hops| {
                assert_eq!(hops.len(), 3);
                seen2.store(n, Ordering::Relaxed);
            })),
            hold: None,
        };
        let obs = fake.trace(req.clone()).await.expect("trace");
        assert!(obs.dest_reached);
        assert_eq!(seen.load(Ordering::Relaxed), 3);

        let cancelled = ProbeRequest {
            cancel: CancellationToken::new(),
            ..req
        };
        cancelled.cancel.cancel();
        assert_eq!(fake.trace(cancelled).await, Err(ProbeError::Cancelled));
    }
}
