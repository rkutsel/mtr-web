//! The durable outbox: at-least-once event delivery to the server.
//!
//! Sequence numbers come from `meta.next_seq`, which starts at the wall clock
//! of the first database creation and only ever grows. Gaps are allowed.

use anyhow::{Context, Result};
use mtr_proto as pb;
use prost::Message;
use rusqlite::{Connection, params};

use super::{meta_get, meta_set};

/// Maximum number of unacked rows kept before the oldest run summaries are
/// dropped.
pub const OUTBOX_CAP: u64 = 200_000;

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// The next sequence number that will be assigned.
pub fn next_seq(conn: &Connection) -> Result<u64> {
    let v = meta_get(conn, "next_seq")?.context("meta.next_seq is missing")?;
    v.parse::<u64>().context("meta.next_seq is not a number")
}

/// Reserves a sequence number.
pub fn alloc_seq(conn: &Connection) -> Result<u64> {
    let seq = next_seq(conn)?;
    let next = seq
        .checked_add(1)
        .filter(|n| i64::try_from(*n).is_ok())
        .context("outbox sequence numbers are exhausted")?;
    meta_set(conn, "next_seq", &next.to_string())?;
    Ok(seq)
}

/// Makes sure the next sequence number is above `last_seq` (what the server
/// says it has stored), so a sequence number is never reused or issued below
/// the server's high-water mark, e.g. after the clock stepped backwards or the
/// database was restored from an old copy. Returns whether it had to move.
pub fn ensure_next_seq_above(conn: &Connection, last_seq: u64) -> Result<bool> {
    let next = next_seq(conn)?;
    let wanted = last_seq.saturating_add(1);
    if next >= wanted {
        return Ok(false);
    }
    meta_set(conn, "next_seq", &wanted.to_string())?;
    Ok(true)
}

/// Name stored in `outbox.kind`.
pub fn kind_of(event: &pb::outbox_event::Event) -> &'static str {
    match event {
        pb::outbox_event::Event::RunSummary(_) => "run_summary",
        pb::outbox_event::Event::PathObserved(_) => "path_observed",
        pb::outbox_event::Event::RouteChange(_) => "route_change",
    }
}

/// Appends an event, assigning the next sequence number. Call inside the
/// caller's transaction.
pub fn append(
    conn: &Connection,
    created_at_ms: i64,
    event: pb::outbox_event::Event,
) -> Result<u64> {
    let seq = alloc_seq(conn)?;
    let kind = kind_of(&event);
    let msg = pb::OutboxEvent {
        seq,
        created_at_ms,
        event: Some(event),
    };
    conn.execute(
        "INSERT INTO outbox (seq, created_at, kind, payload) VALUES (?1, ?2, ?3, ?4)",
        params![to_i64(seq), created_at_ms, kind, msg.encode_to_vec()],
    )?;
    Ok(seq)
}

/// Up to `limit` events with `seq > after_seq`, oldest first. Rows whose
/// payload cannot be decoded are skipped with a warning.
pub fn after(conn: &Connection, after_seq: u64, limit: usize) -> Result<Vec<pb::OutboxEvent>> {
    let mut stmt = conn
        .prepare_cached("SELECT seq, payload FROM outbox WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
    let rows = stmt.query_map(params![to_i64(after_seq), limit as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, payload) = row?;
        match pb::OutboxEvent::decode(payload.as_slice()) {
            Ok(ev) => out.push(ev),
            Err(e) => tracing::warn!(seq, error = %e, "skipping undecodable outbox row"),
        }
    }
    Ok(out)
}

/// Deletes every row with `seq <= up_to_seq`; returns the number removed.
pub fn delete_upto(conn: &Connection, up_to_seq: u64) -> Result<usize> {
    Ok(conn.execute("DELETE FROM outbox WHERE seq <= ?1", [to_i64(up_to_seq)])?)
}

/// Number of rows not yet acked.
pub fn count(conn: &Connection) -> Result<u64> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// Enforces the cap: when more than `cap` rows are unacked, deletes the oldest
/// `run_summary` rows (never `path_observed` or `route_change`). Returns the
/// number of rows dropped.
pub fn enforce_cap(conn: &Connection, cap: u64) -> Result<u64> {
    let total = count(conn)?;
    if total <= cap {
        return Ok(0);
    }
    let excess = total - cap;
    let dropped = conn.execute(
        "DELETE FROM outbox WHERE seq IN
           (SELECT seq FROM outbox WHERE kind = 'run_summary' ORDER BY seq LIMIT ?1)",
        [to_i64(excess)],
    )? as u64;
    tracing::warn!(
        total,
        cap,
        dropped,
        "outbox is over capacity: dropped oldest run summaries"
    );
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::temp_store;

    fn summary(target: &str) -> pb::outbox_event::Event {
        pb::outbox_event::Event::RunSummary(pb::RunSummary {
            target_id: target.into(),
            ..Default::default()
        })
    }

    fn path(target: &str) -> pb::outbox_event::Event {
        pb::outbox_event::Event::PathObserved(pb::PathObserved {
            target_id: target.into(),
            ..Default::default()
        })
    }

    #[test]
    fn seq_is_seeded_from_clock_and_strictly_increasing() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                let first = next_seq(c)?;
                assert!(first > 1_600_000_000_000, "seeded from now_ms: {first}");
                let a = append(c, 1, summary("t"))?;
                let b = append(c, 2, summary("t"))?;
                assert_eq!(a, first);
                assert_eq!(b, first + 1);
                assert_eq!(next_seq(c)?, first + 2);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn seq_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.db");
        let s1 = Store::open(&p).unwrap();
        let last = s1.with(|c| append(c, 1, summary("t"))).unwrap();
        drop(s1);
        let s2 = Store::open(&p).unwrap();
        let next = s2.with(|c| next_seq(c)).unwrap();
        assert_eq!(next, last + 1);
    }

    use crate::store::Store;

    #[test]
    fn after_and_delete_upto() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                let mut seqs = Vec::new();
                for i in 0..5 {
                    seqs.push(append(c, i, summary("t"))?);
                }
                let got = after(c, seqs[1], 10)?;
                assert_eq!(got.len(), 3);
                assert_eq!(got[0].seq, seqs[2]);
                assert_eq!(after(c, 0, 2)?.len(), 2);
                assert_eq!(delete_upto(c, seqs[2])?, 3);
                assert_eq!(count(c)?, 2);
                assert_eq!(after(c, 0, 10)?[0].seq, seqs[3]);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn next_seq_is_raised_above_the_servers_high_water_mark() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                let first = next_seq(c)?;
                assert!(!ensure_next_seq_above(c, first - 1)?);
                assert!(!ensure_next_seq_above(c, 5)?);
                assert_eq!(next_seq(c)?, first, "never moves backwards");
                assert!(ensure_next_seq_above(c, first + 99)?);
                assert_eq!(next_seq(c)?, first + 100);
                assert_eq!(append(c, 1, summary("t"))?, first + 100);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn exhausted_sequence_space_is_an_error_not_a_panic() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                meta_set(c, "next_seq", &i64::MAX.to_string())?;
                assert!(alloc_seq(c).is_err());
                assert_eq!(next_seq(c)?, i64::MAX as u64, "counter is left untouched");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cap_drops_only_run_summaries() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                append(c, 1, path("t"))?;
                for _ in 0..6 {
                    append(c, 1, summary("t"))?;
                }
                append(
                    c,
                    1,
                    pb::outbox_event::Event::RouteChange(pb::RouteChange::default()),
                )?;
                assert_eq!(count(c)?, 8);
                assert_eq!(enforce_cap(c, 8)?, 0);
                assert_eq!(enforce_cap(c, 5)?, 3);
                assert_eq!(count(c)?, 5);
                // Cap lower than the number of protected rows: only summaries go.
                assert_eq!(enforce_cap(c, 1)?, 3);
                assert_eq!(count(c)?, 2);
                let kinds: Vec<String> = c
                    .prepare("SELECT kind FROM outbox ORDER BY seq")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(kinds, vec!["path_observed", "route_change"]);
                Ok(())
            })
            .unwrap();
    }
}
