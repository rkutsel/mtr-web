//! `mtr-agent status`: a read-only summary of the local state.

use std::fmt::Write as _;

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::config::{DataDir, now_ms};
use crate::identity::Identity;
use crate::store::{Store, config_store, outbox};

fn fmt_ts(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(
        || ms.to_string(),
        |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
    )
}

/// Builds the status report.
///
/// # Errors
/// Fails when the database exists but cannot be read. A missing identity is
/// reported in the text, not as an error.
pub fn report(dir: &DataDir) -> Result<String> {
    let mut out = String::new();
    let _ = writeln!(out, "data dir:        {}", dir.root().display());
    match Identity::load(dir) {
        Ok(id) => {
            let _ = writeln!(out, "agent id:        {}", id.agent_id);
            let _ = writeln!(out, "server:          {}", id.server_url);
            if !id.region.is_empty() {
                let _ = writeln!(out, "region:          {}", id.region);
            }
            match id.not_after_ms() {
                Ok(na) => {
                    let days = (na - now_ms()) / (24 * 3600 * 1000);
                    let _ = writeln!(
                        out,
                        "certificate:     expires {} ({days} days left{})",
                        fmt_ts(na),
                        if id.needs_renewal(now_ms()) {
                            ", renewal due"
                        } else {
                            ""
                        }
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "certificate:     unreadable ({e:#})");
                }
            }
        }
        Err(_) => {
            let _ = writeln!(out, "enrolled:        no (run `mtr-agent enroll`)");
        }
    }
    if dir.db_path().exists() {
        let store = Store::open(&dir.db_path())?;
        let (cfg, backlog) =
            store.with(|c| Ok((config_store::load_config(c)?, outbox::count(c)?)))?;
        let _ = writeln!(out, "config version:  {}", cfg.version);
        let _ = writeln!(out, "targets:         {}", cfg.targets.len());
        let _ = writeln!(out, "outbox backlog:  {backlog}");
    } else {
        let _ = writeln!(out, "database:        not created yet");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unenrolled_agent_reports_cleanly() {
        let tmp = tempfile::tempdir().expect("tmp");
        let text = report(&DataDir::new(tmp.path())).expect("report");
        assert!(text.contains("enrolled:        no"), "{text}");
        assert!(text.contains("database:        not created yet"));
    }

    #[test]
    fn existing_database_is_summarised() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = DataDir::new(tmp.path());
        Store::open(&dir.db_path()).expect("open");
        let text = report(&dir).expect("report");
        assert!(text.contains("config version:  0"), "{text}");
        assert!(text.contains("outbox backlog:  0"), "{text}");
    }
}
