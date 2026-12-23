//! Observations produced by the probe engine for one run (N probe rounds).

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// One responding address at a TTL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddrObservation {
    pub ip: IpAddr,
    /// Number of probe replies received from this address in the run.
    pub replies: u32,
    /// Origin ASN, if known. `None` = unknown, private or not looked up.
    pub asn: Option<u32>,
    /// Reverse DNS name, if looked up.
    pub hostname: Option<String>,
}

/// Everything observed at one TTL during one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HopObservation {
    /// 1-based TTL.
    pub ttl: u8,
    /// Responding addresses, sorted by `replies` descending, then by `ip` ascending.
    /// Empty when nothing replied at this TTL ("*").
    pub addrs: Vec<AddrObservation>,
    pub sent: u32,
    pub recv: u32,
    pub last_ms: Option<f64>,
    pub best_ms: Option<f64>,
    pub avg_ms: Option<f64>,
    pub worst_ms: Option<f64>,
    pub stdev_ms: Option<f64>,
}

impl HopObservation {
    /// Packet loss at this hop in percent (0..=100). 100 when `sent == 0`.
    pub fn loss_pct(&self) -> f64 {
        if self.sent == 0 {
            return 100.0;
        }
        let lost = self.sent.saturating_sub(self.recv);
        f64::from(lost) / f64::from(self.sent) * 100.0
    }

    /// True if anything answered at this TTL.
    pub fn responded(&self) -> bool {
        !self.addrs.is_empty() || self.recv > 0
    }
}

/// One scheduled run against one target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunObservation {
    pub target_id: String,
    pub started_at_ms: i64,
    pub duration_ms: u32,
    /// The IP that was actually probed (after DNS resolution).
    pub resolved_ip: IpAddr,
    /// True if any hop at any TTL replied from `resolved_ip`.
    pub dest_reached: bool,
    /// Sorted by `ttl` ascending, contiguous from TTL 1 up to the last TTL the
    /// probe engine reported. Hops after the destination are not included.
    pub hops: Vec<HopObservation>,
}

/// Summary statistics at the end of the path.
///
/// For a run that did not reach the destination the figures describe the
/// destination, not the last hop that happened to answer: loss is 100% and
/// there are no RTTs. Only `hop_count` still reports how far the probes got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestStats {
    /// TTL of the destination hop when it was reached; otherwise the TTL of the
    /// last responding hop. 0 if nothing replied.
    pub hop_count: u32,
    pub loss_pct: f64,
    pub rtt_avg_ms: Option<f64>,
    pub rtt_best_ms: Option<f64>,
    pub rtt_worst_ms: Option<f64>,
    pub rtt_stdev_ms: Option<f64>,
}

impl RunObservation {
    /// Stats taken from the destination hop when it was reached. When the
    /// destination was not reached the run counts as total loss without RTTs
    /// (intermediate hops answering says nothing about the destination), with
    /// `hop_count` set to the TTL of the last hop that replied (0 if none).
    pub fn dest_stats(&self) -> DestStats {
        if !self.dest_reached {
            return DestStats {
                hop_count: self.last_responding_hop().map_or(0, |h| u32::from(h.ttl)),
                loss_pct: 100.0,
                rtt_avg_ms: None,
                rtt_best_ms: None,
                rtt_worst_ms: None,
                rtt_stdev_ms: None,
            };
        }
        let hop = self
            .hops
            .iter()
            .find(|h| h.addrs.iter().any(|a| a.ip == self.resolved_ip))
            .or_else(|| self.last_responding_hop());
        match hop {
            Some(h) => DestStats {
                hop_count: u32::from(h.ttl),
                loss_pct: h.loss_pct(),
                rtt_avg_ms: sane_rtt(h.avg_ms),
                rtt_best_ms: sane_rtt(h.best_ms),
                rtt_worst_ms: sane_rtt(h.worst_ms),
                rtt_stdev_ms: sane_rtt(h.stdev_ms),
            },
            None => DestStats {
                hop_count: 0,
                loss_pct: 100.0,
                rtt_avg_ms: None,
                rtt_best_ms: None,
                rtt_worst_ms: None,
                rtt_stdev_ms: None,
            },
        }
    }

    /// The hop with the highest TTL that got any reply.
    fn last_responding_hop(&self) -> Option<&HopObservation> {
        self.hops
            .iter()
            .filter(|h| h.responded())
            .max_by_key(|h| h.ttl)
    }
}

/// Drops NaN, infinite and negative values (a probe engine glitch must not
/// poison statistics or the RTT baseline).
pub(crate) fn sane_rtt(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(ip: &str) -> AddrObservation {
        AddrObservation {
            ip: ip.parse().unwrap(),
            replies: 1,
            asn: None,
            hostname: None,
        }
    }

    fn hop(ttl: u8, ips: &[&str], sent: u32, recv: u32, avg: Option<f64>) -> HopObservation {
        HopObservation {
            ttl,
            addrs: ips.iter().map(|i| addr(i)).collect(),
            sent,
            recv,
            last_ms: avg,
            best_ms: avg,
            avg_ms: avg,
            worst_ms: avg,
            stdev_ms: avg.map(|_| 0.5),
        }
    }

    fn run(dest_reached: bool, hops: Vec<HopObservation>) -> RunObservation {
        RunObservation {
            target_id: "t".into(),
            started_at_ms: 0,
            duration_ms: 1,
            resolved_ip: "192.0.2.1".parse().unwrap(),
            dest_reached,
            hops,
        }
    }

    #[test]
    fn loss_pct_basic() {
        assert_eq!(hop(1, &[], 0, 0, None).loss_pct(), 100.0);
        assert_eq!(hop(1, &["10.0.0.1"], 10, 10, None).loss_pct(), 0.0);
        assert_eq!(hop(1, &["10.0.0.1"], 10, 5, None).loss_pct(), 50.0);
        assert_eq!(hop(1, &[], 4, 0, None).loss_pct(), 100.0);
    }

    #[test]
    fn loss_pct_recv_above_sent_is_clamped() {
        assert_eq!(hop(1, &["10.0.0.1"], 3, 9, None).loss_pct(), 0.0);
    }

    #[test]
    fn dest_stats_uses_destination_hop() {
        let r = run(
            true,
            vec![
                hop(1, &["10.0.0.1"], 10, 10, Some(1.0)),
                hop(2, &["192.0.2.1"], 10, 9, Some(20.0)),
            ],
        );
        let s = r.dest_stats();
        assert_eq!(s.hop_count, 2);
        assert!((s.loss_pct - 10.0).abs() < 1e-9);
        assert_eq!(s.rtt_avg_ms, Some(20.0));
        assert_eq!(s.rtt_stdev_ms, Some(0.5));
    }

    #[test]
    fn dest_stats_unreached_is_total_loss_without_rtt() {
        let r = run(
            false,
            vec![
                hop(1, &["10.0.0.1"], 10, 10, Some(1.0)),
                hop(2, &["10.0.0.2"], 10, 10, Some(2.0)),
                hop(3, &[], 10, 0, None),
                hop(4, &[], 10, 0, None),
            ],
        );
        let s = r.dest_stats();
        assert_eq!(s.hop_count, 2);
        assert_eq!(s.loss_pct, 100.0);
        assert_eq!(s.rtt_avg_ms, None);
        assert_eq!(s.rtt_best_ms, None);
        assert_eq!(s.rtt_worst_ms, None);
        assert_eq!(s.rtt_stdev_ms, None);
    }

    #[test]
    fn dest_stats_reached_reports_destination_loss_and_rtt() {
        let r = run(
            true,
            vec![
                hop(1, &["10.0.0.1"], 8, 8, Some(1.0)),
                hop(2, &["192.0.2.1"], 8, 6, Some(7.5)),
            ],
        );
        let s = r.dest_stats();
        assert_eq!(s.hop_count, 2);
        assert!((s.loss_pct - 25.0).abs() < 1e-9);
        assert_eq!(s.rtt_avg_ms, Some(7.5));
        assert_eq!(s.rtt_best_ms, Some(7.5));
        assert_eq!(s.rtt_worst_ms, Some(7.5));
        assert_eq!(s.rtt_stdev_ms, Some(0.5));
    }

    #[test]
    fn dest_stats_nothing_replied() {
        let r = run(
            false,
            vec![hop(1, &[], 10, 0, None), hop(2, &[], 10, 0, None)],
        );
        let s = r.dest_stats();
        assert_eq!(s.hop_count, 0);
        assert_eq!(s.loss_pct, 100.0);
        assert_eq!(s.rtt_avg_ms, None);
        assert_eq!(run(false, vec![]).dest_stats().hop_count, 0);
    }

    #[test]
    fn dest_stats_reached_flag_without_matching_hop_uses_last_responder() {
        let r = run(true, vec![hop(1, &["10.0.0.1"], 5, 5, Some(3.0))]);
        assert_eq!(r.dest_stats().hop_count, 1);
    }

    #[test]
    fn dest_stats_drops_garbage_rtt() {
        let r = run(true, vec![hop(1, &["192.0.2.1"], 5, 5, Some(f64::NAN))]);
        assert_eq!(r.dest_stats().rtt_avg_ms, None);
        let r = run(true, vec![hop(1, &["192.0.2.1"], 5, 5, Some(-1.0))]);
        assert_eq!(r.dest_stats().rtt_avg_ms, None);
        let r = run(
            true,
            vec![hop(1, &["192.0.2.1"], 5, 5, Some(f64::INFINITY))],
        );
        assert_eq!(r.dest_stats().rtt_best_ms, None);
    }
}
