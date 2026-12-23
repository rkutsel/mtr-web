//! Persists outbox batches sent by agents.
//!
//! A batch is applied in one transaction. Every insert is idempotent
//! (`ON CONFLICT DO NOTHING` / upsert), so redelivery after a lost ack is
//! harmless. Events that refer to targets which no longer exist, or which are
//! not assigned to the sending agent, are skipped but still acknowledged,
//! otherwise the agent would resend them forever.
//!
//! Every batch is validated first ([`validate_event`]): malformed input
//! (NUL bytes, impossible sequence numbers) rejects the whole batch with
//! `InvalidArgument` and nothing is stored; over-long ids or details drop only
//! the offending event.

use std::collections::HashSet;

use mtr_proto::v1 as pb;
use serde_json::{Value, json};
use tonic::Status;
use uuid::Uuid;

use crate::api::types::RunSummaryJson;
use crate::db::{self, targets, telemetry};
use crate::events::UiEvent;
use crate::state::AppState;

/// Longest accepted target id (a UUID is 36 characters).
pub const MAX_ID_LEN: usize = 64;
/// Longest accepted path hash / AS path hash.
pub const MAX_HASH_LEN: usize = 64;
/// Longest accepted address string.
pub const MAX_ADDR_LEN: usize = 64;
/// Longest agent-provided hostname / free text; longer values are truncated.
pub const MAX_TEXT_LEN: usize = 255;
/// Most hops accepted in one observed path.
pub const MAX_HOPS: usize = 255;
/// Most addresses accepted at one hop.
pub const MAX_HOP_ADDRS: usize = 64;
/// Largest accepted `details_json`.
pub const MAX_DETAILS_BYTES: usize = 16 * 1024;
/// Longest stored reason of a rejected target (characters).
pub const MAX_REASON_CHARS: usize = 256;
/// Most rejected targets kept from one `ConfigAck`.
pub const MAX_REJECTED: usize = 1000;
/// Largest accepted sequence number. Halving `i64::MAX` leaves headroom so
/// that `last_seq + n` arithmetic can never overflow.
pub const MAX_SEQ: u64 = i64::MAX as u64 / 2;

/// Why an event was not accepted.
#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    /// The whole batch is malformed and must be rejected.
    Reject(String),
    /// Only this event is unusable; it is dropped and acknowledged.
    Drop(String),
}

/// Truncates `s` to at most `max` characters.
pub fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// Validates one event against the size caps and the wire rules.
///
/// # Errors
/// [`Invalid::Reject`] for NUL bytes, `seq == 0` and `seq > MAX_SEQ` (reject the
/// batch); [`Invalid::Drop`] for over-long ids/hashes/addresses and an
/// oversized `details_json` (drop the event).
pub fn validate_event(event: &pb::OutboxEvent) -> Result<(), Invalid> {
    if event.seq == 0 || event.seq > MAX_SEQ {
        return Err(Invalid::Reject(format!(
            "seq {} is outside 1..={MAX_SEQ}",
            event.seq
        )));
    }
    let mut strings: Vec<&str> = Vec::new();
    let mut ids: Vec<&str> = Vec::new();
    let mut hashes: Vec<&str> = Vec::new();
    let mut addrs: Vec<&str> = Vec::new();
    let mut details = 0usize;
    match &event.event {
        Some(pb::outbox_event::Event::RunSummary(s)) => {
            ids.push(&s.target_id);
            hashes.extend([s.path_hash.as_str(), s.as_path_hash.as_str()]);
            addrs.push(&s.resolved_ip);
        }
        Some(pb::outbox_event::Event::PathObserved(p)) => {
            ids.push(&p.target_id);
            hashes.extend([p.path_hash.as_str(), p.as_path_hash.as_str()]);
            for hop in &p.hops {
                addrs.extend(hop.addrs.iter().map(String::as_str));
            }
            if p.hops.len() > MAX_HOPS || p.hops.iter().any(|h| h.addrs.len() > MAX_HOP_ADDRS) {
                return Err(Invalid::Drop(
                    "path has too many hops or addresses".to_owned(),
                ));
            }
        }
        Some(pb::outbox_event::Event::RouteChange(c)) => {
            ids.extend([c.target_id.as_str(), c.change_id.as_str()]);
            hashes.extend([c.from_path_hash.as_str(), c.to_path_hash.as_str()]);
            details = c.details_json.len();
            strings.push(&c.details_json);
        }
        None => {}
    }
    strings.extend(ids.iter().chain(&hashes).chain(&addrs));
    if strings.iter().any(|s| s.contains('\0')) {
        return Err(Invalid::Reject("string contains a NUL byte".to_owned()));
    }
    // Postgres cannot store an escaped NUL in JSONB either; the failing insert
    // would make the agent resend the batch forever.
    if let Some(pb::outbox_event::Event::RouteChange(c)) = &event.event
        && c.details_json.contains("\\u0000")
    {
        return Err(Invalid::Drop("details_json contains a NUL".to_owned()));
    }
    if ids.iter().any(|s| s.len() > MAX_ID_LEN) {
        return Err(Invalid::Drop("id longer than 64 bytes".to_owned()));
    }
    if hashes.iter().any(|s| s.len() > MAX_HASH_LEN) {
        return Err(Invalid::Drop("path hash longer than 64 bytes".to_owned()));
    }
    if addrs.iter().any(|s| s.len() > MAX_ADDR_LEN) {
        return Err(Invalid::Drop("address longer than 64 bytes".to_owned()));
    }
    if details > MAX_DETAILS_BYTES {
        return Err(Invalid::Drop(format!(
            "details_json of {details} bytes exceeds {MAX_DETAILS_BYTES}"
        )));
    }
    Ok(())
}

/// Outcome of applying a batch.
#[derive(Debug, PartialEq, Eq)]
pub struct Ingested {
    /// Highest sequence number in the batch; acknowledge up to it.
    pub ack_seq: u64,
}

/// Why a batch failed.
#[derive(Debug)]
pub enum IngestError {
    /// The batch is malformed; nothing was stored.
    Invalid(Status),
    /// A database failure; nothing from the batch was stored.
    Db(sqlx::Error),
}

impl From<sqlx::Error> for IngestError {
    fn from(err: sqlx::Error) -> Self {
        Self::Db(err)
    }
}

/// Applies `events` for `agent_id`, then publishes what was newly stored to
/// UI subscribers.
///
/// Returns `Ok(None)` for an empty batch.
///
/// # Errors
/// [`IngestError::Invalid`] for a malformed batch, [`IngestError::Db`] for a
/// database failure; nothing from the batch is stored in either case.
pub async fn ingest(
    state: &AppState,
    agent_id: Uuid,
    events: &[pb::OutboxEvent],
) -> Result<Option<Ingested>, IngestError> {
    if events.is_empty() {
        return Ok(None);
    }
    // Validate everything before touching the database.
    let mut dropped_invalid = 0usize;
    let mut usable: Vec<&pb::OutboxEvent> = Vec::with_capacity(events.len());
    for event in events {
        match validate_event(event) {
            Ok(()) => usable.push(event),
            Err(Invalid::Reject(why)) => {
                tracing::warn!(%agent_id, seq = event.seq, %why, "rejecting malformed batch");
                return Err(IngestError::Invalid(Status::invalid_argument(why)));
            }
            Err(Invalid::Drop(why)) => {
                tracing::warn!(%agent_id, seq = event.seq, %why, "dropping invalid event");
                dropped_invalid += 1;
            }
        }
    }
    let ack_seq = events.iter().map(|e| e.seq).max().unwrap_or_default();

    let known = known_targets(state, agent_id, &usable).await?;
    let mut summaries: Vec<RunSummaryJson> = Vec::new();
    let mut change_ids: Vec<Uuid> = Vec::new();
    let mut unassigned = 0usize;

    let mut tx = state.ingest_pool.begin().await?;
    for event in usable {
        // Range checked by `validate_event`.
        let seq = i64::try_from(event.seq).unwrap_or(i64::MAX);
        match &event.event {
            Some(pb::outbox_event::Event::RunSummary(s)) => {
                let Some(json) = RunSummaryJson::from_proto(agent_id, s) else {
                    tracing::warn!(%agent_id, seq, "skipping run summary with invalid target id");
                    continue;
                };
                if !known.contains(&json.target_id) {
                    unassigned += 1;
                    continue;
                }
                if telemetry::insert_run_summary(&mut tx, seq, &json).await? {
                    summaries.push(json);
                }
            }
            Some(pb::outbox_event::Event::PathObserved(p)) => {
                let Some(target_id) = parse_known(&known, &p.target_id) else {
                    unassigned += 1;
                    continue;
                };
                telemetry::upsert_path(&mut tx, agent_id, target_id, p).await?;
            }
            Some(pb::outbox_event::Event::RouteChange(c)) => {
                let Some(change) = route_change_from_proto(seq, c) else {
                    tracing::warn!(%agent_id, seq, "skipping malformed route change");
                    continue;
                };
                if !known.contains(&change.target_id) {
                    unassigned += 1;
                    continue;
                }
                if telemetry::insert_route_change(&mut tx, agent_id, &change).await? {
                    change_ids.push(change.id);
                }
            }
            None => {}
        }
    }
    if unassigned > 0 || dropped_invalid > 0 {
        tracing::debug!(
            %agent_id,
            unassigned,
            dropped_invalid,
            "dropped events for targets not assigned to the agent"
        );
    }
    // Acknowledged sequence numbers must never be re-requested, so the cursor
    // advances to the batch maximum even when some events were skipped.
    let cursor = i64::try_from(ack_seq).unwrap_or(i64::MAX);
    telemetry::advance_last_seq(&mut tx, agent_id, cursor).await?;
    tx.commit().await?;

    publish(state, agent_id, summaries, &change_ids).await;
    Ok(Some(Ingested { ack_seq }))
}

/// Targets referenced by the batch that exist, are enabled and are assigned
/// to the agent (`enabled AND (all_agents OR assigned)`, the same rule as
/// [`targets::for_agent`]).
async fn known_targets(
    state: &AppState,
    agent_id: Uuid,
    events: &[&pb::OutboxEvent],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let wanted: HashSet<Uuid> = events
        .iter()
        .filter_map(|e| match &e.event {
            Some(pb::outbox_event::Event::RunSummary(s)) => Uuid::parse_str(&s.target_id).ok(),
            Some(pb::outbox_event::Event::PathObserved(p)) => Uuid::parse_str(&p.target_id).ok(),
            Some(pb::outbox_event::Event::RouteChange(c)) => Uuid::parse_str(&c.target_id).ok(),
            None => None,
        })
        .collect();
    if wanted.is_empty() {
        return Ok(HashSet::new());
    }
    let wanted: Vec<Uuid> = wanted.into_iter().collect();
    Ok(targets::assigned_ids(&state.ingest_pool, agent_id, &wanted)
        .await?
        .into_iter()
        .collect())
}

fn parse_known(known: &HashSet<Uuid>, id: &str) -> Option<Uuid> {
    Uuid::parse_str(id).ok().filter(|id| known.contains(id))
}

async fn publish(
    state: &AppState,
    agent_id: Uuid,
    summaries: Vec<RunSummaryJson>,
    change_ids: &[Uuid],
) {
    for s in summaries {
        state.hub.publish(UiEvent::RunSummary(Box::new(s)));
    }
    if change_ids.is_empty() {
        return;
    }
    match db::telemetry::route_changes_by_ids(&state.ingest_pool, agent_id, change_ids).await {
        Ok(changes) => {
            for c in changes {
                state.hub.publish(UiEvent::RouteChange(Box::new(c)));
            }
        }
        // The data is stored; only the live notification is lost.
        Err(err) => {
            tracing::warn!(error = %err, "loading stored route changes for publishing failed")
        }
    }
}

/// Database string of a wire change kind.
pub(crate) fn kind_str(kind: i32) -> Option<&'static str> {
    Some(match pb::ChangeKind::try_from(kind).ok()? {
        pb::ChangeKind::Unspecified => return None,
        pb::ChangeKind::IpPath => "ip_path",
        pb::ChangeKind::AsPath => "as_path",
        pb::ChangeKind::RttDegradation => "rtt_degradation",
        pb::ChangeKind::RttRecovery => "rtt_recovery",
        pb::ChangeKind::Unreachable => "unreachable",
        pb::ChangeKind::Reachable => "reachable",
    })
}

/// Converts a wire route change; `None` when its id, target or kind is
/// unusable. Empty path hashes become `NULL`; details that are not a JSON
/// object become `{}`.
pub(crate) fn route_change_from_proto(
    seq: i64,
    c: &pb::RouteChange,
) -> Option<telemetry::NewRouteChange> {
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let details = serde_json::from_str::<Value>(&c.details_json)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    Some(telemetry::NewRouteChange {
        id: Uuid::parse_str(&c.change_id).ok()?,
        seq,
        target_id: Uuid::parse_str(&c.target_id).ok()?,
        at: db::ms_to_ts(c.at_ms),
        kind: kind_str(c.kind)?,
        from_path: non_empty(&c.from_path_hash),
        to_path: non_empty(&c.to_path_hash),
        flapping: c.flapping,
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change() -> pb::RouteChange {
        pb::RouteChange {
            change_id: Uuid::new_v4().to_string(),
            target_id: Uuid::new_v4().to_string(),
            at_ms: 1_700_000_000_000,
            kind: pb::ChangeKind::AsPath as i32,
            from_path_hash: "aaa".into(),
            to_path_hash: String::new(),
            flapping: true,
            details_json: r#"{"changed_ttls":[3]}"#.into(),
        }
    }

    #[test]
    fn kinds_map_to_database_strings() {
        assert_eq!(kind_str(pb::ChangeKind::IpPath as i32), Some("ip_path"));
        assert_eq!(
            kind_str(pb::ChangeKind::Reachable as i32),
            Some("reachable")
        );
        assert_eq!(kind_str(pb::ChangeKind::Unspecified as i32), None);
        assert_eq!(kind_str(99), None);
    }

    #[test]
    fn kinds_agree_with_core_parsing() {
        for k in 1..=6 {
            let s = kind_str(k).expect("known kind");
            assert!(mtr_core::ChangeKind::parse(s).is_some(), "{s}");
        }
    }

    #[test]
    fn route_change_conversion() {
        let c = route_change_from_proto(5, &change()).expect("valid");
        assert_eq!(c.seq, 5);
        assert_eq!(c.kind, "as_path");
        assert_eq!(c.from_path.as_deref(), Some("aaa"));
        assert_eq!(c.to_path, None, "empty path hash is NULL");
        assert!(c.flapping);
        assert_eq!(c.details["changed_ttls"][0], 3);
    }

    #[test]
    fn bad_details_become_an_empty_object() {
        for bad in ["", "not json", "[1,2]", "3"] {
            let mut c = change();
            c.details_json = bad.into();
            let n = route_change_from_proto(1, &c).expect("still valid");
            assert_eq!(n.details, json!({}), "{bad:?}");
        }
    }

    #[test]
    fn unusable_changes_are_rejected() {
        let mut c = change();
        c.change_id = "nope".into();
        assert!(route_change_from_proto(1, &c).is_none());
        let mut c = change();
        c.target_id = String::new();
        assert!(route_change_from_proto(1, &c).is_none());
        let mut c = change();
        c.kind = 0;
        assert!(route_change_from_proto(1, &c).is_none());
    }

    fn ev(seq: u64, event: pb::outbox_event::Event) -> pb::OutboxEvent {
        pb::OutboxEvent {
            seq,
            created_at_ms: 0,
            event: Some(event),
        }
    }

    #[test]
    fn an_escaped_nul_in_details_drops_the_event() {
        let mut c = change();
        c.details_json = r#"{"note":"a\u0000b"}"#.into();
        let event = ev(1, pb::outbox_event::Event::RouteChange(c));
        assert!(matches!(validate_event(&event), Err(Invalid::Drop(_))));
    }

    fn run(target: &str, hash: &str, ip: &str) -> pb::outbox_event::Event {
        pb::outbox_event::Event::RunSummary(pb::RunSummary {
            target_id: target.into(),
            path_hash: hash.into(),
            as_path_hash: "a".into(),
            resolved_ip: ip.into(),
            ..Default::default()
        })
    }

    fn observed(addrs: Vec<String>, hops: usize) -> pb::outbox_event::Event {
        pb::outbox_event::Event::PathObserved(pb::PathObserved {
            target_id: Uuid::new_v4().to_string(),
            path_hash: "p".into(),
            as_path_hash: "a".into(),
            hops: (0..hops)
                .map(|i| pb::PathHop {
                    ttl: u32::try_from(i + 1).unwrap_or(1),
                    addrs: addrs.clone(),
                    asns: vec![],
                })
                .collect(),
            ..Default::default()
        })
    }

    #[test]
    fn validate_accepts_normal_events() {
        let id = Uuid::new_v4().to_string();
        assert_eq!(validate_event(&ev(1, run(&id, "h", "1.1.1.1"))), Ok(()));
        assert_eq!(
            validate_event(&ev(MAX_SEQ, pb::outbox_event::Event::RouteChange(change()))),
            Ok(())
        );
        assert_eq!(
            validate_event(&ev(7, observed(vec!["::1".into()], 3))),
            Ok(())
        );
    }

    #[test]
    fn validate_rejects_bad_sequence_numbers() {
        let id = Uuid::new_v4().to_string();
        for seq in [0, MAX_SEQ + 1, u64::MAX] {
            assert!(
                matches!(
                    validate_event(&ev(seq, run(&id, "h", "1.1.1.1"))),
                    Err(Invalid::Reject(_))
                ),
                "seq {seq}"
            );
        }
    }

    #[test]
    fn validate_rejects_nul_bytes_everywhere() {
        let id = Uuid::new_v4().to_string();
        let cases = [
            run("a\0b", "h", "1.1.1.1"),
            run(&id, "h\0", "1.1.1.1"),
            run(&id, "h", "1.1\0.1.1"),
            observed(vec!["1.1.1.1\0".into()], 1),
            pb::outbox_event::Event::RouteChange(pb::RouteChange {
                details_json: "{\"a\":\"\\u0000\"}\0".into(),
                ..change()
            }),
        ];
        for case in cases {
            assert!(
                matches!(validate_event(&ev(1, case)), Err(Invalid::Reject(_))),
                "NUL must reject the batch"
            );
        }
    }

    #[test]
    fn validate_drops_over_long_ids_hashes_and_addresses() {
        let long = |n: usize| "x".repeat(n);
        let id = Uuid::new_v4().to_string();
        assert_eq!(
            validate_event(&ev(1, run(&long(64), &long(64), &long(64)))),
            Ok(())
        );
        for case in [
            run(&long(65), "h", "1.1.1.1"),
            run(&id, &long(65), "1.1.1.1"),
            run(&id, "h", &long(65)),
            observed(vec![long(65)], 1),
            pb::outbox_event::Event::RouteChange(pb::RouteChange {
                change_id: long(65),
                ..change()
            }),
        ] {
            assert!(
                matches!(validate_event(&ev(1, case)), Err(Invalid::Drop(_))),
                "over-long value is dropped"
            );
        }
    }

    #[test]
    fn validate_caps_details_and_path_shape() {
        let at_cap = pb::RouteChange {
            details_json: format!("\"{}\"", "d".repeat(MAX_DETAILS_BYTES - 2)),
            ..change()
        };
        assert_eq!(
            validate_event(&ev(1, pb::outbox_event::Event::RouteChange(at_cap))),
            Ok(())
        );
        let over = pb::RouteChange {
            details_json: "d".repeat(MAX_DETAILS_BYTES + 1),
            ..change()
        };
        assert!(matches!(
            validate_event(&ev(1, pb::outbox_event::Event::RouteChange(over))),
            Err(Invalid::Drop(_))
        ));
        assert!(matches!(
            validate_event(&ev(1, observed(vec!["1.1.1.1".into()], MAX_HOPS + 1))),
            Err(Invalid::Drop(_))
        ));
        let many = vec!["1.1.1.1".to_owned(); MAX_HOP_ADDRS + 1];
        assert!(matches!(
            validate_event(&ev(1, observed(many, 1))),
            Err(Invalid::Drop(_))
        ));
    }

    #[test]
    fn truncation_counts_characters() {
        assert_eq!(truncate_chars("abc", 5), "abc");
        assert_eq!(truncate_chars("abcdef", 3), "abc");
        assert_eq!(truncate_chars("aeiou", 2), "ae");
        assert_eq!(
            truncate_chars(&"\u{e9}".repeat(300), 255).chars().count(),
            255
        );
    }
}
