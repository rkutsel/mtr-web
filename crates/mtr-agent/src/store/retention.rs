//! Local retention: old runs, route changes, stale caches and orphaned paths.

use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;

use super::asn_cache;
use super::outbox::{self, OUTBOX_CAP};
use super::{Store, meta_get};
use crate::config::{DEFAULT_RETENTION_DAYS, Settings, now_ms};

/// Route changes are kept for a year regardless of the run retention.
pub const ROUTE_CHANGE_RETENTION_DAYS: i64 = 365;
/// How often the retention task runs.
pub const INTERVAL: Duration = Duration::from_secs(3600);

const DAY_MS: i64 = 24 * 3600 * 1000;

/// What a retention pass removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Runs deleted (hop statistics cascade).
    pub runs: usize,
    /// Route changes deleted.
    pub route_changes: usize,
    /// ASN cache entries deleted.
    pub asn_entries: usize,
    /// Paths and detector states of removed targets deleted.
    pub orphans: usize,
    /// Run summaries dropped from the outbox to honour the cap.
    pub outbox_dropped: u64,
}

/// Most rows a single retention transaction removes per table. Keeps the
/// database lock short so probes storing runs and the link reading the
/// outbox are never stalled behind one huge delete.
pub const CHUNK_ROWS: usize = 2_000;

impl Report {
    fn add(&mut self, other: &Report) {
        self.runs += other.runs;
        self.route_changes += other.route_changes;
        self.asn_entries += other.asn_entries;
        self.orphans += other.orphans;
        self.outbox_dropped += other.outbox_dropped;
    }
}

/// Runs one bounded retention step: at most `limit` rows per table are
/// deleted, in one short transaction. Returns what was removed and whether
/// more work is left (some table hit the limit).
///
/// # Errors
/// Fails on database errors; the step is one transaction.
pub fn run_chunk(
    conn: &mut Connection,
    now: i64,
    retention_days: u32,
    limit: usize,
) -> Result<(Report, bool)> {
    let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
    let tx = conn.transaction()?;
    let runs = tx.execute(
        "DELETE FROM runs WHERE id IN
           (SELECT id FROM runs WHERE started_at < ?1 LIMIT ?2)",
        rusqlite::params![now - i64::from(retention_days) * DAY_MS, limit],
    )?;
    let route_changes = tx.execute(
        "DELETE FROM route_changes WHERE rowid IN
           (SELECT rowid FROM route_changes WHERE at < ?1 LIMIT ?2)",
        rusqlite::params![now - ROUTE_CHANGE_RETENTION_DAYS * DAY_MS, limit],
    )?;
    let asn_entries = asn_cache::gc(&tx, now)?;
    let orphan_paths = tx.execute(
        "DELETE FROM paths WHERE rowid IN
           (SELECT rowid FROM paths WHERE target_id NOT IN (SELECT id FROM targets) LIMIT ?1)",
        [limit],
    )?;
    let orphan_states = tx.execute(
        "DELETE FROM detector_state WHERE target_id NOT IN (SELECT id FROM targets)",
        [],
    )?;
    let outbox_dropped = outbox::enforce_cap(&tx, OUTBOX_CAP)?;
    tx.commit()?;
    let full = |n: usize| i64::try_from(n).is_ok_and(|n| n >= limit);
    let more = full(runs) || full(route_changes) || full(orphan_paths);
    Ok((
        Report {
            runs,
            route_changes,
            asn_entries,
            orphans: orphan_paths + orphan_states,
            outbox_dropped,
        },
        more,
    ))
}

/// Runs one complete retention pass at `now` with the given run retention,
/// as a series of bounded transactions ([`run_chunk`]). Synchronous twin of
/// the async pass, used by tests.
///
/// # Errors
/// Fails on database errors; chunks already committed stay deleted, which is
/// harmless for retention.
#[cfg(test)]
pub fn run_once(conn: &mut Connection, now: i64, retention_days: u32) -> Result<Report> {
    let mut total = Report::default();
    loop {
        let (report, more) = run_chunk(conn, now, retention_days, CHUNK_ROWS)?;
        total.add(&report);
        if !more {
            return Ok(total);
        }
    }
}

/// Reads the retention currently configured in `meta.settings_json`.
fn configured_retention(conn: &Connection) -> u32 {
    meta_get(conn, "settings_json")
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<Settings>(&j).ok())
        .map_or(DEFAULT_RETENTION_DAYS, |s| s.retention_days())
}

/// One full pass, one short database transaction per chunk, so the
/// connection is released between chunks.
async fn run_pass(store: &Store) -> Result<Report> {
    let now = now_ms();
    let days = store.run(|c| Ok(configured_retention(c))).await?;
    let mut total = Report::default();
    loop {
        let (report, more) = store
            .run(move |c| run_chunk(c, now, days, CHUNK_ROWS))
            .await?;
        total.add(&report);
        if !more {
            return Ok(total);
        }
        tokio::task::yield_now().await;
    }
}

/// Hourly retention loop; runs once immediately. Returns when cancelled.
pub async fn run_loop(store: Store, cancel: tokio_util::sync::CancellationToken) {
    let mut tick = tokio::time::interval(INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let res = run_pass(&store).await;
        match res {
            Ok(r) if r != Report::default() => tracing::info!(?r, "retention pass"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "retention pass failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use mtr_core::{Detector, DetectorConfig};

    use super::*;
    use crate::config::{Family, Multipath, Proto, TargetSpec};
    use crate::store::config_store::save_config;
    use crate::store::runs::{
        store_run,
        tests::{observation, record},
    };
    use crate::store::testutil::temp_store;

    fn count(c: &Connection, t: &str) -> i64 {
        c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn deletes_old_runs_and_cascades_hops() {
        let (_d, store) = temp_store();
        let now = 100 * DAY_MS;
        store
            .with(|c| {
                let mut det = Detector::new(DetectorConfig::default());
                for started in [now - 20 * DAY_MS, now - 15 * DAY_MS, now - DAY_MS] {
                    let rec = record(&mut det, observation("t1", started, "9.9.9.9", true));
                    store_run(c, &rec)?;
                }
                assert_eq!(count(c, "runs"), 3);
                let r = run_once(c, now, 14)?;
                assert_eq!(r.runs, 2);
                assert_eq!(count(c, "runs"), 1);
                assert_eq!(count(c, "hop_stats"), 3, "hops of deleted runs cascade");
                // outbox is untouched by run retention
                assert_eq!(count(c, "outbox"), 4);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn route_changes_asn_and_orphans() {
        let (_d, store) = temp_store();
        let now = 1_000 * DAY_MS;
        store
            .with(|c| {
                for (id, at) in [("old", now - 366 * DAY_MS), ("new", now - 10 * DAY_MS)] {
                    c.execute(
                        "INSERT INTO route_changes (id, target_id, at, kind, flapping, details_json)
                         VALUES (?1, 't', ?2, 'ip_path', 0, '{}')",
                        rusqlite::params![id, at],
                    )?;
                }
                asn_cache::put(c, "1.1.1.1", Some(1), None, now - 40 * DAY_MS)?;
                asn_cache::put(c, "2.2.2.2", Some(2), None, now - DAY_MS)?;

                let spec = TargetSpec {
                    id: "live".into(),
                    host: "h".into(),
                    protocol: Proto::Icmp,
                    port: 0,
                    interval_s: 60,
                    rounds: 5,
                    max_ttl: 30,
                    multipath: Multipath::Paris,
                    address_family: Family::Any,
                };
                save_config(c, 1, &[spec], &Settings::default())?;
                let mut det = Detector::new(DetectorConfig::default());
                store_run(
                    c,
                    &record(&mut det, observation("live", now, "9.9.9.9", true)),
                )?;
                let mut det2 = Detector::new(DetectorConfig::default());
                store_run(
                    c,
                    &record(&mut det2, observation("dead", now, "9.9.9.9", true)),
                )?;

                let r = run_once(c, now, 14)?;
                assert_eq!(r.route_changes, 1);
                assert_eq!(r.asn_entries, 1);
                assert_eq!(
                    r.orphans, 2,
                    "one path + one detector state of the dead target"
                );
                assert_eq!(count(c, "paths"), 1);
                assert_eq!(count(c, "detector_state"), 1);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn large_backlogs_are_deleted_in_bounded_chunks() {
        let (_d, store) = temp_store();
        let now = 100 * DAY_MS;
        store
            .with(|c| {
                for i in 0..25 {
                    c.execute(
                        "INSERT INTO runs (target_id, started_at, duration_ms, resolved_ip,
                                           dest_reached, hop_count, loss_pct)
                         VALUES ('t', ?1, 1, '1.1.1.1', 1, 0, 0)",
                        [now - 50 * DAY_MS + i],
                    )?;
                }
                let (r, more) = run_chunk(c, now, 14, 10)?;
                assert_eq!((r.runs, more), (10, true), "a chunk is bounded");
                assert_eq!(count(c, "runs"), 15);
                let (r, more) = run_chunk(c, now, 14, 10)?;
                assert_eq!((r.runs, more), (10, true));
                let (r, more) = run_chunk(c, now, 14, 10)?;
                assert_eq!((r.runs, more), (5, false));
                assert_eq!(count(c, "runs"), 0);

                // run_once drains everything across chunks.
                for i in 0..(CHUNK_ROWS + 7) {
                    c.execute(
                        "INSERT INTO runs (target_id, started_at, duration_ms, resolved_ip,
                                           dest_reached, hop_count, loss_pct)
                         VALUES ('t', ?1, 1, '1.1.1.1', 1, 0, 0)",
                        [now - 50 * DAY_MS + i as i64],
                    )?;
                }
                assert_eq!(run_once(c, now, 14)?.runs, CHUNK_ROWS + 7);
                assert_eq!(count(c, "runs"), 0);
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test]
    async fn async_pass_matches_run_once() {
        let (_d, store) = temp_store();
        store
            .run(|c| {
                c.execute(
                    "INSERT INTO runs (target_id, started_at, duration_ms, resolved_ip,
                                       dest_reached, hop_count, loss_pct)
                     VALUES ('t', 1, 1, '1.1.1.1', 1, 0, 0)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(run_pass(&store).await.unwrap().runs, 1);
    }

    #[test]
    fn retention_days_follow_settings() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                assert_eq!(configured_retention(c), DEFAULT_RETENTION_DAYS);
                save_config(
                    c,
                    1,
                    &[],
                    &Settings {
                        retention_days: 3,
                        ..Settings::default()
                    },
                )?;
                assert_eq!(configured_retention(c), 3);
                Ok(())
            })
            .unwrap();
    }
}
