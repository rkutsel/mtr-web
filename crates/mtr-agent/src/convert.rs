//! Conversions between `mtr-core` observations, the SQLite representation and
//! the wire messages of `mtr-proto`.

use mtr_core::{ChangeEvent, ChangeKind, HopObservation, KnownPath, RunObservation};
use mtr_proto as pb;
use serde::{Deserialize, Serialize};

/// One address of a hop as stored in `hop_stats.addrs_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredHopAddr {
    /// IP address text.
    pub ip: String,
    /// Reverse DNS name, if known.
    pub hostname: Option<String>,
    /// Origin ASN, if known.
    pub asn: Option<u32>,
    /// Replies received from this address.
    pub replies: u32,
}

/// RTT values are optional in the core model but plain floats on the wire; a
/// missing value is sent as 0 (paired with `recv == 0` / loss 100%).
pub fn ms_f32(v: Option<f64>) -> f32 {
    v.map_or(0.0, |v| v as f32)
}

/// Stored form of a hop's addresses.
pub fn stored_addrs(h: &HopObservation) -> Vec<StoredHopAddr> {
    h.addrs
        .iter()
        .map(|a| StoredHopAddr {
            ip: a.ip.to_string(),
            hostname: a.hostname.clone(),
            asn: a.asn,
            replies: a.replies,
        })
        .collect()
}

/// Wire form of one hop observation.
pub fn hop_stat(h: &HopObservation) -> pb::HopStat {
    pb::HopStat {
        ttl: u32::from(h.ttl),
        addrs: h
            .addrs
            .iter()
            .map(|a| pb::HopAddr {
                ip: a.ip.to_string(),
                hostname: a.hostname.clone().unwrap_or_default(),
                asn: a.asn.unwrap_or(0),
                replies: a.replies,
            })
            .collect(),
        sent: h.sent,
        recv: h.recv,
        loss_pct: h.loss_pct() as f32,
        last_ms: ms_f32(h.last_ms),
        best_ms: ms_f32(h.best_ms),
        avg_ms: ms_f32(h.avg_ms),
        worst_ms: ms_f32(h.worst_ms),
        stdev_ms: ms_f32(h.stdev_ms),
    }
}

/// Wire form of a run summary.
pub fn run_summary(
    obs: &RunObservation,
    path_hash: Option<&str>,
    as_path_hash: Option<&str>,
) -> pb::RunSummary {
    let d = obs.dest_stats();
    pb::RunSummary {
        target_id: obs.target_id.clone(),
        started_at_ms: obs.started_at_ms,
        duration_ms: obs.duration_ms,
        resolved_ip: obs.resolved_ip.to_string(),
        path_hash: path_hash.unwrap_or_default().to_string(),
        as_path_hash: as_path_hash.unwrap_or_default().to_string(),
        dest_reached: obs.dest_reached,
        hop_count: d.hop_count,
        loss_pct: d.loss_pct as f32,
        rtt_avg_ms: ms_f32(d.rtt_avg_ms),
        rtt_best_ms: ms_f32(d.rtt_best_ms),
        rtt_worst_ms: ms_f32(d.rtt_worst_ms),
        rtt_stdev_ms: ms_f32(d.rtt_stdev_ms),
    }
}

/// Wire form of a newly observed path.
pub fn path_observed(target_id: &str, k: &KnownPath) -> pb::PathObserved {
    pb::PathObserved {
        target_id: target_id.to_string(),
        path_hash: k.id.clone(),
        as_path_hash: k.as_path_hash.clone(),
        hops: k
            .path
            .hops
            .iter()
            .map(|h| pb::PathHop {
                ttl: u32::from(h.ttl),
                addrs: h.addrs.iter().map(ToString::to_string).collect(),
                asns: h.asns.iter().map(|a| a.unwrap_or(0)).collect(),
            })
            .collect(),
        first_seen_at_ms: k.first_seen_ms,
        as_path: k.as_path.clone(),
    }
}

/// Wire enum for a change kind.
pub fn change_kind(kind: ChangeKind) -> pb::ChangeKind {
    match kind {
        ChangeKind::IpPath => pb::ChangeKind::IpPath,
        ChangeKind::AsPath => pb::ChangeKind::AsPath,
        ChangeKind::RttDegradation => pb::ChangeKind::RttDegradation,
        ChangeKind::RttRecovery => pb::ChangeKind::RttRecovery,
        ChangeKind::Unreachable => pb::ChangeKind::Unreachable,
        ChangeKind::Reachable => pb::ChangeKind::Reachable,
    }
}

/// Wire form of a route change.
pub fn route_change(change_id: &str, target_id: &str, e: &ChangeEvent) -> pb::RouteChange {
    pb::RouteChange {
        change_id: change_id.to_string(),
        target_id: target_id.to_string(),
        at_ms: e.at_ms,
        kind: change_kind(e.kind) as i32,
        from_path_hash: e.from_path.clone().unwrap_or_default(),
        to_path_hash: e.to_path.clone().unwrap_or_default(),
        flapping: e.flapping,
        details_json: e.details.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use mtr_core::{AddrObservation, Path, PathHop};

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn hop(ttl: u8, addr: Option<(&str, Option<u32>)>, sent: u32, recv: u32) -> HopObservation {
        HopObservation {
            ttl,
            addrs: addr
                .map(|(a, asn)| AddrObservation {
                    ip: ip(a),
                    replies: recv,
                    asn,
                    hostname: Some("h.example".into()),
                })
                .into_iter()
                .collect(),
            sent,
            recv,
            last_ms: (recv > 0).then_some(1.5),
            best_ms: (recv > 0).then_some(1.0),
            avg_ms: (recv > 0).then_some(2.0),
            worst_ms: (recv > 0).then_some(3.0),
            stdev_ms: (recv > 0).then_some(0.5),
        }
    }

    fn obs() -> RunObservation {
        RunObservation {
            target_id: "t1".into(),
            started_at_ms: 1000,
            duration_ms: 5000,
            resolved_ip: ip("1.1.1.1"),
            dest_reached: true,
            hops: vec![
                hop(1, Some(("192.168.1.1", None)), 4, 4),
                hop(2, None, 4, 0),
                hop(3, Some(("1.1.1.1", Some(13335))), 4, 3),
            ],
        }
    }

    #[test]
    fn hop_stat_conversion() {
        let o = obs();
        let s = hop_stat(&o.hops[2]);
        assert_eq!(s.ttl, 3);
        assert_eq!(s.addrs[0].asn, 13335);
        assert_eq!(s.addrs[0].hostname, "h.example");
        assert_eq!(s.loss_pct, 25.0);
        assert_eq!(s.avg_ms, 2.0);
        let silent = hop_stat(&o.hops[1]);
        assert!(silent.addrs.is_empty());
        assert_eq!(silent.loss_pct, 100.0);
        assert_eq!(silent.avg_ms, 0.0);
    }

    #[test]
    fn run_summary_conversion() {
        let o = obs();
        let s = run_summary(&o, Some("abc"), None);
        assert_eq!(s.target_id, "t1");
        assert_eq!(s.resolved_ip, "1.1.1.1");
        assert_eq!(s.path_hash, "abc");
        assert_eq!(s.as_path_hash, "");
        assert_eq!(s.hop_count, 3);
        assert_eq!(s.loss_pct, 25.0);
        assert!(s.dest_reached);
        assert_eq!(s.rtt_best_ms, 1.0);
    }

    /// A run whose destination never answered is total loss with no RTT,
    /// not the loss and latency of the last hop that did answer.
    #[test]
    fn unreached_run_summary_is_total_loss_without_rtt() {
        let mut o = obs();
        o.dest_reached = false;
        o.hops.truncate(1);
        o.hops.push(hop(2, None, 4, 0));
        o.hops.push(hop(3, None, 4, 0));
        // Hop 1 answers every probe with 1-3 ms, which must not leak out.
        assert_eq!(o.hops[0].loss_pct(), 0.0);
        let s = run_summary(&o, None, None);
        assert!(!s.dest_reached);
        assert_eq!(s.loss_pct, 100.0);
        assert_eq!(s.hop_count, 1, "highest responding TTL");
        assert_eq!(s.rtt_avg_ms, 0.0);
        assert_eq!(s.rtt_best_ms, 0.0);
        assert_eq!(s.rtt_worst_ms, 0.0);
        assert_eq!(s.rtt_stdev_ms, 0.0);
    }

    #[test]
    fn path_observed_conversion() {
        let o = obs();
        let path = Path::from_observation(&o);
        let known = KnownPath {
            id: path.hash(),
            as_path: path.as_path(),
            as_path_hash: path.as_path_hash(),
            path: path.clone(),
            first_seen_ms: 1000,
            last_seen_ms: 1000,
            seen_count: 1,
        };
        let p = path_observed("t1", &known);
        assert_eq!(p.path_hash, known.id);
        assert_eq!(p.hops.len(), path.hops.len());
        let first: &PathHop = &path.hops[0];
        assert_eq!(p.hops[0].addrs[0], first.addrs[0].to_string());
        assert_eq!(p.hops[0].asns[0], 0);
        let last = p.hops.last().unwrap();
        assert_eq!(last.asns, vec![13335]);
        assert_eq!(p.first_seen_at_ms, 1000);
    }

    #[test]
    fn route_change_conversion() {
        let e = ChangeEvent {
            kind: ChangeKind::RttDegradation,
            at_ms: 42,
            from_path: Some("a".into()),
            to_path: None,
            flapping: true,
            details: serde_json::json!({"baseline_rtt_ms": 12.1}),
        };
        let r = route_change("cid", "t1", &e);
        assert_eq!(r.kind, pb::ChangeKind::RttDegradation as i32);
        assert_eq!(r.from_path_hash, "a");
        assert_eq!(r.to_path_hash, "");
        assert!(r.flapping);
        let v: serde_json::Value = serde_json::from_str(&r.details_json).unwrap();
        assert_eq!(v["baseline_rtt_ms"], 12.1);
        for k in [
            ChangeKind::IpPath,
            ChangeKind::AsPath,
            ChangeKind::RttRecovery,
            ChangeKind::Unreachable,
            ChangeKind::Reachable,
        ] {
            assert_ne!(change_kind(k), pb::ChangeKind::Unspecified);
        }
    }
}
