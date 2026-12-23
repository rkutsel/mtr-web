//! Read-side queries answering the server's `QueryRequest`.

use anyhow::Result;
use mtr_core::safety::limits::MAX_QUERY_LIMIT;
use mtr_proto as pb;
use rusqlite::{Connection, params};

use crate::convert::StoredHopAddr;

/// Limit used when the request carries 0.
pub const DEFAULT_QUERY_LIMIT: u32 = 100;

/// Returns runs of a target, newest first.
///
/// `since_ms` is inclusive; `until_ms` is exclusive and 0 means unbounded.
/// `limit` 0 means [`DEFAULT_QUERY_LIMIT`]; anything above the contract cap is
/// clamped to it. Hop statistics are only loaded when `include_hops` is set.
///
/// # Errors
/// Fails on database errors.
pub fn query_runs(
    conn: &Connection,
    target_id: &str,
    since_ms: i64,
    until_ms: i64,
    limit: u32,
    include_hops: bool,
) -> Result<Vec<pb::RunDetail>> {
    let cap: u32 = MAX_QUERY_LIMIT;
    let limit = if limit == 0 {
        DEFAULT_QUERY_LIMIT
    } else {
        limit
    }
    .min(cap);
    let until = if until_ms <= 0 { i64::MAX } else { until_ms };

    let mut stmt = conn.prepare_cached(
        "SELECT id, target_id, started_at, duration_ms, resolved_ip, path_hash, as_path_hash,
                dest_reached, hop_count, loss_pct, rtt_avg_ms, rtt_best_ms, rtt_worst_ms, rtt_stdev_ms
         FROM runs
         WHERE target_id = ?1 AND started_at >= ?2 AND started_at < ?3
         ORDER BY started_at DESC, id DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![target_id, since_ms, until, limit], |r| {
        let f = |i: usize| -> rusqlite::Result<f32> {
            Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(0.0) as f32)
        };
        Ok((
            r.get::<_, i64>(0)?,
            pb::RunSummary {
                target_id: r.get(1)?,
                started_at_ms: r.get(2)?,
                duration_ms: r.get(3)?,
                resolved_ip: r.get(4)?,
                path_hash: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                as_path_hash: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                dest_reached: r.get(7)?,
                hop_count: r.get(8)?,
                loss_pct: f(9)?,
                rtt_avg_ms: f(10)?,
                rtt_best_ms: f(11)?,
                rtt_worst_ms: f(12)?,
                rtt_stdev_ms: f(13)?,
            },
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, summary) = row?;
        let hops = if include_hops {
            load_hops(conn, id)?
        } else {
            Vec::new()
        };
        out.push(pb::RunDetail {
            summary: Some(summary),
            hops,
        });
    }
    Ok(out)
}

fn load_hops(conn: &Connection, run_id: i64) -> Result<Vec<pb::HopStat>> {
    let mut stmt = conn.prepare_cached(
        "SELECT ttl, addrs_json, sent, recv, loss_pct, last_ms, best_ms, avg_ms, worst_ms, stdev_ms
         FROM hop_stats WHERE run_id = ?1 ORDER BY ttl",
    )?;
    let rows = stmt.query_map([run_id], |r| {
        let f = |i: usize| -> rusqlite::Result<f32> {
            Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(0.0) as f32)
        };
        let addrs_json: String = r.get(1)?;
        let addrs: Vec<StoredHopAddr> = serde_json::from_str(&addrs_json).unwrap_or_default();
        Ok(pb::HopStat {
            ttl: r.get(0)?,
            addrs: addrs
                .into_iter()
                .map(|a| pb::HopAddr {
                    ip: a.ip,
                    hostname: a.hostname.unwrap_or_default(),
                    asn: a.asn.unwrap_or(0),
                    replies: a.replies,
                })
                .collect(),
            sent: r.get(2)?,
            recv: r.get(3)?,
            loss_pct: f(4)?,
            last_ms: f(5)?,
            best_ms: f(6)?,
            avg_ms: f(7)?,
            worst_ms: f(8)?,
            stdev_ms: f(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use mtr_core::{Detector, DetectorConfig};

    use super::*;
    use crate::store::runs::{
        store_run,
        tests::{observation, record},
    };
    use crate::store::testutil::temp_store;

    fn fill(store: &crate::store::Store, n: i64) {
        let mut det = Detector::new(DetectorConfig::default());
        store
            .with(|c| {
                for i in 0..n {
                    let rec = record(
                        &mut det,
                        observation("t1", 1_000 + i * 1000, "9.9.9.9", true),
                    );
                    store_run(c, &rec)?;
                }
                let rec = record(&mut det, observation("other", 5_000, "9.9.9.9", true));
                store_run(c, &rec)?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn newest_first_with_hops_and_filters() {
        let (_d, store) = temp_store();
        fill(&store, 5);
        store
            .with(|c| {
                let all = query_runs(c, "t1", 0, 0, 0, true)?;
                assert_eq!(all.len(), 5);
                let starts: Vec<i64> = all
                    .iter()
                    .map(|r| r.summary.as_ref().unwrap().started_at_ms)
                    .collect();
                assert_eq!(starts, vec![5000, 4000, 3000, 2000, 1000]);
                let first = &all[0];
                assert_eq!(first.hops.len(), 3);
                assert_eq!(first.hops[1].addrs[0].ip, "9.9.9.9");
                assert_eq!(first.hops[1].addrs[0].asn, 200);
                assert!(first.summary.as_ref().unwrap().dest_reached);

                // since inclusive, until exclusive
                let mid = query_runs(c, "t1", 2000, 4000, 100, false)?;
                assert_eq!(mid.len(), 2);
                assert!(mid.iter().all(|r| r.hops.is_empty()));
                // other target is isolated, unknown target is empty
                assert_eq!(query_runs(c, "other", 0, 0, 0, false)?.len(), 1);
                assert!(query_runs(c, "none", 0, 0, 0, false)?.is_empty());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn limit_default_and_cap() {
        let (_d, store) = temp_store();
        fill(&store, 3);
        store
            .with(|c| {
                assert_eq!(query_runs(c, "t1", 0, 0, 2, false)?.len(), 2);
                assert_eq!(query_runs(c, "t1", 0, 0, 0, false)?.len(), 3);
                assert_eq!(query_runs(c, "t1", 0, 0, 100_000, false)?.len(), 3);
                // many rows: cap at 500
                let tx = c.transaction()?;
                for i in 0..600 {
                    tx.execute(
                        "INSERT INTO runs (target_id, started_at, duration_ms, resolved_ip, dest_reached, hop_count, loss_pct)
                         VALUES ('big', ?1, 1, '1.1.1.1', 0, 0, 0.0)",
                        [i],
                    )?;
                }
                tx.commit()?;
                assert_eq!(query_runs(c, "big", 0, 0, 100_000, false)?.len(), 500);
                assert_eq!(query_runs(c, "big", 0, 0, 0, false)?.len(), 100);
                Ok(())
            })
            .unwrap();
    }
}
