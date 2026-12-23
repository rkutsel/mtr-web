//! Storing a finished run: the single atomic transaction.

use anyhow::Result;
use mtr_core::{Detector, DetectorOutput, KnownPath, RunObservation};
use mtr_proto as pb;
use rusqlite::{Connection, params};
use uuid::Uuid;

use super::outbox::{self, OUTBOX_CAP};
use crate::config::now_ms;
use crate::convert;

/// Everything that is persisted for one run. Built on the async side so the
/// blocking closure owns plain data.
#[derive(Debug, Clone)]
pub struct RunRecord {
    /// The probe result (already enriched with ASNs).
    pub obs: RunObservation,
    /// What the detector made of it.
    pub out: DetectorOutput,
    /// The known path this run was attributed to (after the observation).
    pub attributed: Option<KnownPath>,
    /// Serialized detector state after the observation.
    pub detector_state_json: String,
}

impl RunRecord {
    /// Captures the detector state after `detector.observe(&obs)` returned `out`.
    ///
    /// # Errors
    /// Fails if the detector state cannot be serialized.
    pub fn new(obs: RunObservation, out: DetectorOutput, detector: &Detector) -> Result<Self> {
        let attributed = out.path_id.as_ref().and_then(|id| {
            detector
                .known_paths()
                .into_iter()
                .find(|k| &k.id == id)
                .cloned()
        });
        Ok(Self {
            obs,
            out,
            attributed,
            detector_state_json: serde_json::to_string(detector.state())?,
        })
    }
}

fn upsert_path(conn: &Connection, target_id: &str, k: &KnownPath) -> Result<()> {
    conn.execute(
        "INSERT INTO paths (target_id, path_hash, as_path_hash, as_path_json, hops_json,
                            first_seen, last_seen, seen_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(target_id, path_hash) DO UPDATE SET
           as_path_hash = excluded.as_path_hash,
           as_path_json = excluded.as_path_json,
           hops_json    = excluded.hops_json,
           last_seen    = excluded.last_seen,
           seen_count   = excluded.seen_count",
        params![
            target_id,
            k.id,
            k.as_path_hash,
            serde_json::to_string(&k.as_path)?,
            serde_json::to_string(&k.path)?,
            k.first_seen_ms,
            k.last_seen_ms,
            i64::try_from(k.seen_count).unwrap_or(i64::MAX),
        ],
    )?;
    Ok(())
}

/// Stores a run atomically: `runs` + `hop_stats` + `paths` upserts +
/// `route_changes` + `detector_state` + all outbox rows in one transaction.
/// Returns the new run id.
///
/// # Errors
/// Any database error rolls the whole transaction back.
pub fn store_run(conn: &mut Connection, rec: &RunRecord) -> Result<i64> {
    let obs = &rec.obs;
    let now = now_ms();
    let tx = conn.transaction()?;

    let d = obs.dest_stats();
    tx.execute(
        "INSERT INTO runs (target_id, started_at, duration_ms, resolved_ip, path_hash, as_path_hash,
                           dest_reached, hop_count, loss_pct,
                           rtt_avg_ms, rtt_best_ms, rtt_worst_ms, rtt_stdev_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            obs.target_id,
            obs.started_at_ms,
            obs.duration_ms,
            obs.resolved_ip.to_string(),
            rec.out.path_id,
            rec.out.as_path_hash,
            obs.dest_reached,
            d.hop_count,
            d.loss_pct,
            d.rtt_avg_ms,
            d.rtt_best_ms,
            d.rtt_worst_ms,
            d.rtt_stdev_ms,
        ],
    )?;
    let run_id = tx.last_insert_rowid();

    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO hop_stats (run_id, ttl, addrs_json, sent, recv, loss_pct,
                                    last_ms, best_ms, avg_ms, worst_ms, stdev_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for h in &obs.hops {
            stmt.execute(params![
                run_id,
                h.ttl,
                serde_json::to_string(&convert::stored_addrs(h))?,
                h.sent,
                h.recv,
                h.loss_pct(),
                h.last_ms,
                h.best_ms,
                h.avg_ms,
                h.worst_ms,
                h.stdev_ms,
            ])?;
        }
    }

    // Paths: everything created/refined this run plus the attributed path,
    // whose seen_count and last_seen change on every run.
    let mut to_upsert: Vec<&KnownPath> = rec.out.new_paths.iter().collect();
    if let Some(a) = &rec.attributed {
        match to_upsert.iter().position(|k| k.id == a.id) {
            Some(i) => to_upsert[i] = a,
            None => to_upsert.push(a),
        }
    }
    for k in to_upsert {
        upsert_path(&tx, &obs.target_id, k)?;
    }

    // Outbox rows: path_observed*, route_change*, run_summary.
    for k in &rec.out.new_paths {
        outbox::append(
            &tx,
            now,
            pb::outbox_event::Event::PathObserved(convert::path_observed(&obs.target_id, k)),
        )?;
    }
    for e in &rec.out.events {
        let change_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO route_changes (id, target_id, at, kind, from_path, to_path, flapping, details_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                change_id,
                obs.target_id,
                e.at_ms,
                e.kind.as_str(),
                e.from_path,
                e.to_path,
                e.flapping,
                e.details.to_string(),
            ],
        )?;
        outbox::append(
            &tx,
            now,
            pb::outbox_event::Event::RouteChange(convert::route_change(
                &change_id,
                &obs.target_id,
                e,
            )),
        )?;
    }
    outbox::append(
        &tx,
        now,
        pb::outbox_event::Event::RunSummary(convert::run_summary(
            obs,
            rec.out.path_id.as_deref(),
            rec.out.as_path_hash.as_deref(),
        )),
    )?;

    tx.execute(
        "INSERT INTO detector_state (target_id, state_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(target_id) DO UPDATE SET
           state_json = excluded.state_json, updated_at = excluded.updated_at",
        params![obs.target_id, rec.detector_state_json, now],
    )?;

    outbox::enforce_cap(&tx, OUTBOX_CAP)?;
    tx.commit()?;
    Ok(run_id)
}

#[cfg(test)]
pub mod tests {
    use std::net::IpAddr;

    use mtr_core::{AddrObservation, DetectorConfig, HopObservation};

    use super::*;
    use crate::store::testutil::temp_store;

    pub fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// A three-hop observation through `mid`.
    pub fn observation(target: &str, started: i64, mid: &str, reached: bool) -> RunObservation {
        let hop = |ttl: u8, a: &str, asn: Option<u32>, recv: u32| HopObservation {
            ttl,
            addrs: vec![AddrObservation {
                ip: ip(a),
                replies: recv,
                asn,
                hostname: None,
            }],
            sent: 4,
            recv,
            last_ms: Some(1.0),
            best_ms: Some(0.5),
            avg_ms: Some(1.5),
            worst_ms: Some(3.0),
            stdev_ms: Some(0.2),
        };
        let mut hops = vec![hop(1, "8.8.1.1", Some(100), 4), hop(2, mid, Some(200), 4)];
        if reached {
            hops.push(hop(3, "1.1.1.1", Some(300), 4));
        }
        RunObservation {
            target_id: target.into(),
            started_at_ms: started,
            duration_ms: 4000,
            resolved_ip: ip("1.1.1.1"),
            dest_reached: reached,
            hops,
        }
    }

    pub fn record(det: &mut Detector, obs: RunObservation) -> RunRecord {
        let out = det.observe(&obs);
        RunRecord::new(obs, out, det).unwrap()
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn run_transaction_writes_everything() {
        let (_d, store) = temp_store();
        let mut det = Detector::new(DetectorConfig::default());
        let rec = record(&mut det, observation("t1", 1_000, "9.9.9.9", true));
        assert_eq!(rec.out.new_paths.len(), 1);
        store
            .with(|c| {
                let id = store_run(c, &rec)?;
                assert_eq!(count(c, "runs"), 1);
                assert_eq!(count(c, "hop_stats"), 3);
                assert_eq!(count(c, "paths"), 1);
                assert_eq!(count(c, "detector_state"), 1);
                // path_observed + run_summary
                assert_eq!(count(c, "outbox"), 2);
                let kinds: Vec<String> = c
                    .prepare("SELECT kind FROM outbox ORDER BY seq")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(kinds, vec!["path_observed", "run_summary"]);
                let (ph, dest, hops): (Option<String>, bool, i64) = c.query_row(
                    "SELECT path_hash, dest_reached, hop_count FROM runs WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!(ph.as_deref(), rec.out.path_id.as_deref());
                assert!(dest);
                assert_eq!(hops, 3);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn attributed_path_is_updated_each_run() {
        let (_d, store) = temp_store();
        let mut det = Detector::new(DetectorConfig::default());
        store
            .with(|c| {
                for i in 0..3 {
                    let rec = record(
                        &mut det,
                        observation("t1", 1_000 + i * 60_000, "9.9.9.9", true),
                    );
                    store_run(c, &rec)?;
                }
                let (count, last): (i64, i64) = c.query_row(
                    "SELECT seen_count, last_seen FROM paths WHERE target_id = 't1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                assert_eq!(count, 3);
                assert_eq!(last, 1_000 + 2 * 60_000);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn route_change_is_stored_and_queued() {
        let (_d, store) = temp_store();
        let cfg = DetectorConfig {
            confirm_runs: 2,
            ..DetectorConfig::default()
        };
        let mut det = Detector::new(cfg);
        store
            .with(|c| {
                let mut t = 0;
                for mid in ["9.9.9.9", "9.9.9.9", "7.7.7.7", "7.7.7.7", "7.7.7.7"] {
                    t += 60_000;
                    let rec = record(&mut det, observation("t1", t, mid, true));
                    store_run(c, &rec)?;
                }
                assert!(count(c, "route_changes") >= 1);
                let n: i64 = c.query_row(
                    "SELECT COUNT(*) FROM outbox WHERE kind = 'route_change'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(n, count(c, "route_changes"));
                assert_eq!(count(c, "paths"), 2);
                // seqs strictly increase in insertion order
                let seqs: Vec<i64> = c
                    .prepare("SELECT seq FROM outbox ORDER BY seq")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                assert!(seqs.windows(2).all(|w| w[0] < w[1]));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn failed_transaction_rolls_back() {
        let (_d, store) = temp_store();
        let mut det = Detector::new(DetectorConfig::default());
        let rec = record(&mut det, observation("t1", 1_000, "9.9.9.9", true));
        store
            .with(|c| {
                // Break the outbox table so the last step fails.
                c.execute_batch("DROP TABLE outbox")?;
                assert!(store_run(c, &rec).is_err());
                assert_eq!(count(c, "runs"), 0);
                assert_eq!(count(c, "hop_stats"), 0);
                assert_eq!(count(c, "paths"), 0);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn unreached_run_without_path_has_null_path_hash() {
        let (_d, store) = temp_store();
        let mut det = Detector::new(DetectorConfig::default());
        let mut obs = observation("t1", 1_000, "9.9.9.9", false);
        obs.hops.clear();
        let rec = record(&mut det, obs);
        store
            .with(|c| {
                let id = store_run(c, &rec)?;
                let ph: Option<String> =
                    c.query_row("SELECT path_hash FROM runs WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?;
                assert!(ph.is_none());
                Ok(())
            })
            .unwrap();
    }

    /// The local run row of an unreached destination is 100% loss with
    /// NULL RTTs, even though the last responding hop answered everything.
    #[test]
    fn unreached_run_is_stored_as_total_loss_without_rtt() {
        let (_d, store) = temp_store();
        let mut det = Detector::new(DetectorConfig::default());
        let rec = record(&mut det, observation("t1", 1_000, "9.9.9.9", false));
        store
            .with(|c| {
                let id = store_run(c, &rec)?;
                #[allow(clippy::type_complexity)]
                let row: (f64, Option<f64>, Option<f64>, Option<f64>, Option<f64>, i64) = c
                    .query_row(
                        "SELECT loss_pct, rtt_avg_ms, rtt_best_ms, rtt_worst_ms, rtt_stdev_ms, dest_reached
                         FROM runs WHERE id = ?1",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                    )?;
                assert_eq!(row, (100.0, None, None, None, None, 0));
                Ok(())
            })
            .unwrap();
    }
}
