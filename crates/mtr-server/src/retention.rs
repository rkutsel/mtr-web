//! Hourly housekeeping: prunes old telemetry, expired UI sessions,
//! long-expired enrollment tokens and old audit log entries.

use std::time::Duration;

use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::db::{audit, telemetry, tokens, users};

/// How often [`run_loop`] prunes.
pub const INTERVAL: Duration = Duration::from_secs(3600);

/// What one pruning pass removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    /// Run summaries older than the retention period.
    pub run_summaries: u64,
    /// Expired UI sessions.
    pub sessions: u64,
    /// Enrollment tokens that expired more than 30 days ago.
    pub enrollment_tokens: u64,
    /// Audit log entries older than a year.
    pub audit_log: u64,
}

/// Runs one pruning pass.
///
/// `route_changes` are deliberately kept: they are small and form the audit
/// trail of the network.
///
/// # Errors
/// The first database failure; later steps are skipped and retried on the next
/// pass.
pub async fn run_once(pool: &PgPool, retention_days: u32) -> Result<Report, sqlx::Error> {
    Ok(Report {
        run_summaries: telemetry::delete_runs_older_than(pool, retention_days).await?,
        sessions: users::delete_expired_sessions(pool).await?,
        enrollment_tokens: tokens::delete_long_expired(pool).await?,
        audit_log: audit::delete_older_than_a_year(pool).await?,
    })
}

/// Prunes once at start-up and then hourly until `shutdown` is cancelled.
pub async fn run_loop(pool: PgPool, retention_days: u32, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = ticker.tick() => {}
        }
        match run_once(&pool, retention_days).await {
            Ok(report) => {
                if report != Report::default() {
                    tracing::info!(?report, "retention pass finished");
                }
            }
            Err(err) => tracing::warn!(error = %err, "retention pass failed"),
        }
    }
}
