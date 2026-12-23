//! Persisted server configuration: targets, settings, config version and the
//! per-target detector state.

use anyhow::{Context, Result};
use mtr_core::DetectorState;
use rusqlite::{Connection, OptionalExtension, params};

use super::{meta_get, meta_set};
use crate::config::{Settings, TargetSpec, now_ms};

/// The persisted configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredConfig {
    /// Last applied config version (0 = never configured).
    pub version: u64,
    /// Accepted targets.
    pub targets: Vec<TargetSpec>,
    /// Server settings.
    pub settings: Settings,
}

/// Replaces the persisted target list and settings in one transaction.
///
/// Detector state is dropped for targets that disappeared and for targets
/// whose destination or probe shape changed, since their history no longer
/// describes the same path.
///
/// # Errors
/// Any database error rolls the change back.
pub fn save_config(
    conn: &mut Connection,
    version: u64,
    targets: &[TargetSpec],
    settings: &Settings,
) -> Result<()> {
    let old = load_targets(conn)?;
    let tx = conn.transaction()?;
    let now = now_ms();

    for o in &old {
        let keep = targets
            .iter()
            .find(|n| n.id == o.id)
            .is_some_and(|n| n.same_probe_shape(o));
        if !keep {
            tx.execute("DELETE FROM detector_state WHERE target_id = ?1", [&o.id])?;
        }
    }
    tx.execute("DELETE FROM targets", [])?;
    {
        let mut stmt =
            tx.prepare("INSERT INTO targets (id, spec_json, updated_at) VALUES (?1, ?2, ?3)")?;
        for t in targets {
            stmt.execute(params![t.id, serde_json::to_string(t)?, now])?;
        }
    }
    meta_set(&tx, "config_version", &version.to_string())?;
    meta_set(&tx, "settings_json", &serde_json::to_string(settings)?)?;
    tx.commit()?;
    Ok(())
}

fn load_targets(conn: &Connection) -> Result<Vec<TargetSpec>> {
    let mut stmt = conn.prepare("SELECT id, spec_json FROM targets ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, json) = row?;
        match serde_json::from_str::<TargetSpec>(&json) {
            Ok(t) => out.push(t),
            Err(e) => {
                tracing::warn!(target_id = %id, error = %e, "ignoring unreadable stored target")
            }
        }
    }
    Ok(out)
}

/// Loads the persisted configuration (empty and version 0 on a fresh DB).
///
/// # Errors
/// Fails on database errors; unreadable individual rows are skipped.
pub fn load_config(conn: &Connection) -> Result<StoredConfig> {
    let version = meta_get(conn, "config_version")?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let settings = match meta_get(conn, "settings_json")? {
        Some(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "ignoring unreadable stored settings");
            Settings::default()
        }),
        None => Settings::default(),
    };
    Ok(StoredConfig {
        version,
        targets: load_targets(conn)?,
        settings,
    })
}

/// Loads a target's persisted detector state. A corrupt state is logged and
/// treated as absent so the detector restarts from scratch.
///
/// # Errors
/// Fails on database errors.
pub fn load_detector_state(conn: &Connection, target_id: &str) -> Result<Option<DetectorState>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT state_json FROM detector_state WHERE target_id = ?1",
            [target_id],
            |r| r.get(0),
        )
        .optional()
        .context("reading detector state")?;
    Ok(json.and_then(|j| match serde_json::from_str(&j) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!(%target_id, error = %e, "discarding unreadable detector state");
            None
        }
    }))
}

#[cfg(test)]
/// Number of persisted targets.
///
/// # Errors
/// Fails on database errors.
pub fn target_count(conn: &Connection) -> Result<u64> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM targets", [], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use mtr_core::{Detector, DetectorConfig};

    use super::*;
    use crate::config::{Family, Multipath, Proto};
    use crate::store::runs::{
        store_run,
        tests::{observation, record},
    };
    use crate::store::testutil::temp_store;

    fn spec(id: &str, host: &str) -> TargetSpec {
        TargetSpec {
            id: id.into(),
            host: host.into(),
            protocol: Proto::Icmp,
            port: 0,
            interval_s: 60,
            rounds: 5,
            max_ttl: 30,
            multipath: Multipath::Paris,
            address_family: Family::Any,
        }
    }

    #[test]
    fn fresh_db_has_empty_config() {
        let (_d, store) = temp_store();
        let cfg = store.with(|c| load_config(c)).unwrap();
        assert_eq!(cfg, StoredConfig::default());
    }

    #[test]
    fn config_roundtrips_and_replaces() {
        let (_d, store) = temp_store();
        let settings = Settings {
            retention_days: 7,
            confirm_runs: 2,
            allow_private_targets: true,
        };
        store
            .with(|c| {
                save_config(
                    c,
                    5,
                    &[spec("a", "a.example"), spec("b", "b.example")],
                    &settings,
                )?;
                let cfg = load_config(c)?;
                assert_eq!(cfg.version, 5);
                assert_eq!(cfg.targets.len(), 2);
                assert_eq!(cfg.settings, settings);
                assert_eq!(target_count(c)?, 2);

                save_config(c, 6, &[spec("b", "b.example")], &Settings::default())?;
                let cfg = load_config(c)?;
                assert_eq!(cfg.version, 6);
                assert_eq!(cfg.targets, vec![spec("b", "b.example")]);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn detector_state_dropped_for_removed_or_reshaped_targets() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                save_config(
                    c,
                    1,
                    &[
                        spec("keep", "k.example"),
                        spec("move", "m.example"),
                        spec("gone", "g.example"),
                    ],
                    &Settings::default(),
                )?;
                for id in ["keep", "move", "gone"] {
                    let mut det = Detector::new(DetectorConfig::default());
                    let rec = record(&mut det, observation(id, 1_000, "9.9.9.9", true));
                    store_run(c, &rec)?;
                }
                assert!(load_detector_state(c, "keep")?.is_some());

                // interval change keeps state; host change drops it; removal drops it.
                let mut keep = spec("keep", "k.example");
                keep.interval_s = 120;
                save_config(
                    c,
                    2,
                    &[keep, spec("move", "other.example")],
                    &Settings::default(),
                )?;
                assert!(load_detector_state(c, "keep")?.is_some());
                assert!(load_detector_state(c, "move")?.is_none());
                assert!(load_detector_state(c, "gone")?.is_none());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn corrupt_detector_state_is_ignored() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO detector_state (target_id, state_json, updated_at) VALUES ('x', '{nope', 0)",
                    [],
                )?;
                assert!(load_detector_state(c, "x")?.is_none());
                Ok(())
            })
            .unwrap();
    }
}
