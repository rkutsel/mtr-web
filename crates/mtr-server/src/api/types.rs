//! JSON shapes of the REST API (see "REST API" in `docs/ARCHITECTURE.md`) and
//! conversions from the protobuf messages that agents send.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use mtr_proto::v1 as pb;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// A target the agent refused to run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RejectedTargetJson {
    /// The rejected target.
    pub target_id: String,
    /// Why the agent rejected it.
    pub reason: String,
}

/// `Agent` as returned by `/agents`.
#[derive(Debug, Clone, Serialize)]
pub struct AgentJson {
    /// Agent id.
    pub id: Uuid,
    /// Display name.
    pub name: String,
    /// Hostname the agent reported.
    pub hostname: String,
    /// Free-form region label.
    pub region: String,
    /// Latitude for the map.
    pub lat: Option<f64>,
    /// Longitude for the map.
    pub lon: Option<f64>,
    /// Free-form labels.
    pub labels: BTreeMap<String, String>,
    /// `active` or `disabled`.
    pub status: String,
    /// Whether a Session is currently open.
    pub online: bool,
    /// Agent version.
    pub version: String,
    /// Operating system.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Last time the server heard from the agent.
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Peer address of the last connection.
    pub last_ip: Option<String>,
    /// Start of the current connection.
    pub connected_since: Option<DateTime<Utc>>,
    /// Expiry of the agent's client certificate.
    pub cert_not_after: DateTime<Utc>,
    /// Desired config version.
    pub config_version: i64,
    /// Config version the agent acknowledged.
    pub config_applied_version: i64,
    /// Targets rejected by the agent.
    pub rejected_targets: Vec<RejectedTargetJson>,
    /// Events the agent has not delivered yet.
    pub outbox_backlog: i64,
    /// Number of targets the agent runs.
    pub target_count: i64,
    /// Enrollment time.
    pub created_at: DateTime<Utc>,
}

/// Body of `PATCH /agents/{id}`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPatch {
    /// New display name.
    pub name: Option<String>,
    /// New region.
    pub region: Option<String>,
    /// New latitude; explicit `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    pub lat: Option<Option<f64>>,
    /// New longitude; explicit `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    pub lon: Option<Option<f64>>,
    /// Replacement labels.
    pub labels: Option<BTreeMap<String, String>>,
    /// `active` or `disabled`.
    pub status: Option<String>,
}

/// Distinguishes an absent field (`None`) from an explicit `null`
/// (`Some(None)`).
fn double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

/// `EnrollmentToken` as listed (the secret is never stored in clear).
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct EnrollmentTokenJson {
    /// Token id.
    pub id: Uuid,
    /// Label chosen by the admin.
    pub name: String,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
    /// Maximum number of enrollments.
    pub max_uses: i32,
    /// Enrollments so far.
    pub uses: i32,
    /// Whether an admin revoked it.
    pub revoked: bool,
}

/// Body of `POST /enrollment-tokens`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTokenRequest {
    /// Label.
    pub name: String,
    /// Lifetime in hours, 1..=720 (default 24).
    pub ttl_hours: Option<u32>,
    /// Maximum enrollments, 1..=1000 (default 1).
    pub max_uses: Option<u32>,
}

/// Response of `POST /enrollment-tokens`.
#[derive(Debug, Serialize)]
pub struct NewTokenResponse {
    /// The stored token.
    pub token: EnrollmentTokenJson,
    /// The secret, shown exactly once.
    pub secret: String,
    /// Ready to paste on the agent host.
    pub join_command: String,
}

/// `Target` as returned by `/targets`.
#[derive(Debug, Clone, Serialize)]
pub struct TargetJson {
    /// Target id.
    pub id: Uuid,
    /// Display name.
    pub name: String,
    /// Hostname or IP literal.
    pub host: String,
    /// `icmp`, `udp` or `tcp`.
    pub protocol: String,
    /// Destination port for UDP/TCP.
    pub port: Option<u16>,
    /// Seconds between runs.
    pub interval_s: u32,
    /// Probe rounds per run.
    pub rounds: u32,
    /// Maximum TTL.
    pub max_ttl: u32,
    /// `classic`, `paris` or `dublin`.
    pub multipath: String,
    /// `any`, `ipv4` or `ipv6`.
    pub address_family: String,
    /// Whether every agent runs it.
    pub all_agents: bool,
    /// Explicit assignments (when `all_agents` is false).
    pub agent_ids: Vec<Uuid>,
    /// Whether the target is active.
    pub enabled: bool,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last modification.
    pub updated_at: DateTime<Utc>,
}

/// Body of `POST /targets` and `PUT /targets/{id}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetInput {
    /// Display name, defaults to the host.
    pub name: Option<String>,
    /// Hostname or IP literal.
    pub host: String,
    /// Defaults to `icmp`.
    pub protocol: Option<String>,
    /// Port for UDP/TCP.
    pub port: Option<u16>,
    /// Defaults to 60.
    pub interval_s: Option<u32>,
    /// Defaults to 10.
    pub rounds: Option<u32>,
    /// Defaults to 30.
    pub max_ttl: Option<u32>,
    /// Defaults to `paris`.
    pub multipath: Option<String>,
    /// Defaults to `any`.
    pub address_family: Option<String>,
    /// Defaults to true.
    pub all_agents: Option<bool>,
    /// Defaults to empty.
    pub agent_ids: Option<Vec<Uuid>>,
    /// Defaults to true.
    pub enabled: Option<bool>,
}

/// `RouteChange` as returned by `/route-changes` and the fleet stream.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RouteChangeJson {
    /// Change id (generated by the agent).
    pub id: Uuid,
    /// Agent that saw it.
    pub agent_id: Uuid,
    /// Agent name.
    pub agent_name: String,
    /// Affected target.
    pub target_id: Uuid,
    /// Target name.
    pub target_name: String,
    /// When it happened.
    pub at: DateTime<Utc>,
    /// Change kind (`ip_path`, `as_path`, ...).
    pub kind: String,
    /// Previous path hash.
    pub from_path_hash: Option<String>,
    /// New path hash.
    pub to_path_hash: Option<String>,
    /// Whether the path is flapping.
    pub flapping: bool,
    /// Kind-specific details.
    pub details: serde_json::Value,
}

/// `RunSummary` as returned by queries and the fleet stream.
#[derive(Debug, Clone, Serialize)]
pub struct RunSummaryJson {
    /// Agent that ran it.
    pub agent_id: Uuid,
    /// Target.
    pub target_id: Uuid,
    /// Start of the run.
    pub started_at: DateTime<Utc>,
    /// Duration in milliseconds.
    pub duration_ms: u32,
    /// IP actually probed.
    pub resolved_ip: String,
    /// IP path id.
    pub path_hash: String,
    /// AS path id.
    pub as_path_hash: String,
    /// Whether the destination answered.
    pub dest_reached: bool,
    /// Number of hops.
    pub hop_count: u32,
    /// Loss at the destination, percent.
    pub loss_pct: f32,
    /// Average RTT.
    pub rtt_avg_ms: Option<f32>,
    /// Best RTT.
    pub rtt_best_ms: Option<f32>,
    /// Worst RTT.
    pub rtt_worst_ms: Option<f32>,
    /// RTT standard deviation.
    pub rtt_stdev_ms: Option<f32>,
}

impl RunSummaryJson {
    /// Builds the JSON form of a protobuf summary. Returns `None` when the
    /// target id is not a UUID.
    pub fn from_proto(agent_id: Uuid, s: &pb::RunSummary) -> Option<Self> {
        let target_id = Uuid::parse_str(&s.target_id).ok()?;
        let (avg, best, worst, stdev) = normalise_rtts(s);
        Some(Self {
            agent_id,
            target_id,
            started_at: DateTime::from_timestamp_millis(s.started_at_ms).unwrap_or_default(),
            duration_ms: s.duration_ms,
            resolved_ip: s.resolved_ip.clone(),
            path_hash: s.path_hash.clone(),
            as_path_hash: s.as_path_hash.clone(),
            dest_reached: s.dest_reached,
            hop_count: s.hop_count,
            loss_pct: finite_or(s.loss_pct, 0.0),
            rtt_avg_ms: avg,
            rtt_best_ms: best,
            rtt_worst_ms: worst,
            rtt_stdev_ms: stdev,
        })
    }
}

fn finite_or(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

/// Applies the zero-value rule: proto3 cannot express "no RTT", so an RTT of
/// exactly `0.0` on a run that did not reach the destination means "none".
/// Non-finite values are always dropped.
fn normalise_rtts(s: &pb::RunSummary) -> (Option<f32>, Option<f32>, Option<f32>, Option<f32>) {
    let pick = |v: f32| -> Option<f32> {
        if !v.is_finite() || (v == 0.0 && !s.dest_reached) {
            None
        } else {
            Some(v)
        }
    };
    (
        pick(s.rtt_avg_ms),
        pick(s.rtt_best_ms),
        pick(s.rtt_worst_ms),
        pick(s.rtt_stdev_ms),
    )
}

/// One address seen at a hop.
#[derive(Debug, Clone, Serialize)]
pub struct HopAddrJson {
    /// IP address.
    pub ip: String,
    /// Reverse DNS name.
    pub hostname: Option<String>,
    /// Origin AS number.
    pub asn: Option<u32>,
    /// Replies from this address.
    pub replies: u32,
}

/// Per-hop statistics.
#[derive(Debug, Clone, Serialize)]
pub struct HopStatJson {
    /// Hop number.
    pub ttl: u32,
    /// Addresses that answered (empty for `*`).
    pub addrs: Vec<HopAddrJson>,
    /// Probes sent.
    pub sent: u32,
    /// Replies received.
    pub recv: u32,
    /// Loss in percent.
    pub loss_pct: f32,
    /// Last RTT.
    pub last_ms: Option<f32>,
    /// Best RTT.
    pub best_ms: Option<f32>,
    /// Average RTT.
    pub avg_ms: Option<f32>,
    /// Worst RTT.
    pub worst_ms: Option<f32>,
    /// RTT standard deviation.
    pub stdev_ms: Option<f32>,
}

impl From<&pb::HopStat> for HopStatJson {
    fn from(h: &pb::HopStat) -> Self {
        // RTT figures are meaningless without a single reply.
        let rtt = |v: f32| (h.recv > 0 && v.is_finite()).then_some(v);
        Self {
            ttl: h.ttl,
            addrs: h
                .addrs
                .iter()
                .map(|a| HopAddrJson {
                    ip: a.ip.clone(),
                    hostname: (!a.hostname.is_empty()).then(|| a.hostname.clone()),
                    asn: (a.asn != 0).then_some(a.asn),
                    replies: a.replies,
                })
                .collect(),
            sent: h.sent,
            recv: h.recv,
            loss_pct: finite_or(h.loss_pct, 0.0),
            last_ms: rtt(h.last_ms),
            best_ms: rtt(h.best_ms),
            avg_ms: rtt(h.avg_ms),
            worst_ms: rtt(h.worst_ms),
            stdev_ms: rtt(h.stdev_ms),
        }
    }
}

/// One entry of `GET /agents/{id}/runs`.
#[derive(Debug, Serialize)]
pub struct RunDetailJson {
    /// Run summary.
    pub summary: RunSummaryJson,
    /// Per-hop statistics (empty unless requested).
    pub hops: Vec<HopStatJson>,
}

/// One distinct path of an (agent, target) pair.
#[derive(Debug, Serialize)]
pub struct PathInfoJson {
    /// IP path id.
    pub path_hash: String,
    /// AS path id.
    pub as_path_hash: String,
    /// Collapsed AS path.
    pub as_path: serde_json::Value,
    /// `[{ttl, addrs, asns}]`; unknown ASNs are `null`.
    pub hops: serde_json::Value,
    /// When the agent first saw the path.
    pub first_seen_at: DateTime<Utc>,
    /// Start of the newest run on this path.
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Number of runs on this path.
    pub run_count: i64,
}

/// One point of `GET /series`.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SeriesPointJson {
    /// Start of the run or bucket.
    pub t: DateTime<Utc>,
    /// Average RTT.
    pub rtt_avg_ms: Option<f32>,
    /// Best RTT.
    pub rtt_best_ms: Option<f32>,
    /// Worst RTT.
    pub rtt_worst_ms: Option<f32>,
    /// Loss in percent.
    pub loss_pct: f32,
    /// Whether the destination answered.
    pub dest_reached: bool,
    /// Latest path in the bucket.
    pub path_hash: String,
    /// Runs aggregated into the bucket (bucketed points only).
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_count: Option<u32>,
    /// Runs among them that reached the destination (bucketed points only).
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reached_count: Option<u32>,
}

/// Response of `GET /series`.
#[derive(Debug, Serialize)]
pub struct SeriesResponse {
    /// Data points, oldest first.
    pub points: Vec<SeriesPointJson>,
    /// Bucket width in seconds, `null` for raw points.
    pub bucket_s: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(avg: f32, reached: bool) -> pb::RunSummary {
        pb::RunSummary {
            target_id: Uuid::nil().to_string(),
            rtt_avg_ms: avg,
            dest_reached: reached,
            ..Default::default()
        }
    }

    #[test]
    fn zero_rtt_without_destination_is_null() {
        let j = RunSummaryJson::from_proto(Uuid::nil(), &summary(0.0, false)).expect("valid");
        assert_eq!(j.rtt_avg_ms, None);
        let j = RunSummaryJson::from_proto(Uuid::nil(), &summary(0.0, true)).expect("valid");
        assert_eq!(j.rtt_avg_ms, Some(0.0));
        let j = RunSummaryJson::from_proto(Uuid::nil(), &summary(12.5, false)).expect("valid");
        assert_eq!(j.rtt_avg_ms, Some(12.5));
    }

    #[test]
    fn non_finite_values_are_sanitised() {
        let mut s = summary(f32::NAN, true);
        s.loss_pct = f32::INFINITY;
        let j = RunSummaryJson::from_proto(Uuid::nil(), &s).expect("valid");
        assert_eq!(j.rtt_avg_ms, None);
        assert_eq!(j.loss_pct, 0.0);
    }

    #[test]
    fn bad_target_id_is_rejected() {
        let mut s = summary(1.0, true);
        s.target_id = "nope".into();
        assert!(RunSummaryJson::from_proto(Uuid::nil(), &s).is_none());
    }

    #[test]
    fn hop_without_replies_has_no_rtts() {
        let hop = pb::HopStat {
            ttl: 3,
            sent: 10,
            recv: 0,
            loss_pct: 100.0,
            ..Default::default()
        };
        let j = HopStatJson::from(&hop);
        assert!(j.addrs.is_empty());
        assert_eq!(j.avg_ms, None);
        assert_eq!(j.loss_pct, 100.0);
    }

    #[test]
    fn hop_address_empty_fields_become_null() {
        let hop = pb::HopStat {
            ttl: 1,
            sent: 1,
            recv: 1,
            avg_ms: 2.0,
            addrs: vec![pb::HopAddr {
                ip: "192.0.2.1".into(),
                hostname: String::new(),
                asn: 0,
                replies: 1,
            }],
            ..Default::default()
        };
        let j = HopStatJson::from(&hop);
        assert_eq!(j.addrs[0].hostname, None);
        assert_eq!(j.addrs[0].asn, None);
        assert_eq!(j.avg_ms, Some(2.0));
    }

    #[test]
    fn patch_distinguishes_null_from_absent() {
        let p: AgentPatch = serde_json::from_str(r#"{"lat": null}"#).expect("parse");
        assert_eq!(p.lat, Some(None));
        assert_eq!(p.lon, None);
        let p: AgentPatch = serde_json::from_str(r#"{"lat": 1.5}"#).expect("parse");
        assert_eq!(p.lat, Some(Some(1.5)));
    }
}
