//! Postgres access: pool setup, embedded migrations and one module per
//! aggregate. All queries are runtime-checked (no compile-time macros).

use std::time::Duration;

use anyhow::Context as _;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

/// The embedded migrations. Those of newer servers are tolerated here;
/// `check_compat` decides whether they are safe.
fn migrator() -> Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.set_ignore_missing(true);
    migrator
}

/// Wraps a `format!`-built query that only interpolates compile-time
/// constants (shared column lists), never user input.
macro_rules! sql {
    ($($arg:tt)*) => {
        sqlx::AssertSqlSafe(format!($($arg)*))
    };
}
pub(crate) use sql;

pub mod agents;
pub mod audit;
pub mod targets;
pub mod telemetry;
pub mod tokens;
pub mod users;

/// Opens the pool for the gRPC side (Session/Ingest), background jobs and
/// migrations. No statement timeout: ingest batches may legitimately be slow.
///
/// # Errors
/// Fails when the database is unreachable.
pub async fn connect_ingest(url: &str, max_connections: u32) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .acquire_timeout(Duration::from_secs(10))
        .connect(url)
        .await
}

/// Opens the pool for REST handlers. Every connection gets a server-side
/// `statement_timeout`, and callers fail fast (3 s) when the pool is
/// exhausted instead of queueing behind slow queries.
///
/// # Errors
/// Fails when the database is unreachable.
pub async fn connect_api(
    url: &str,
    max_connections: u32,
    statement_timeout_s: u32,
) -> Result<PgPool, sqlx::Error> {
    let statement = format!("SET statement_timeout = '{statement_timeout_s}s'");
    PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .acquire_timeout(Duration::from_secs(3))
        .after_connect(move |conn, _meta| {
            let statement = statement.clone();
            Box::pin(async move {
                sqlx::query(sqlx::AssertSqlSafe(statement))
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
}

/// Applies the embedded migrations. A database already migrated by a newer
/// server is accepted when its `schema_compat` row allows this server.
///
/// # Errors
/// Fails when a migration cannot be applied or when the database needs a
/// newer server.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    let migrator = migrator();
    migrator.run(pool).await?;
    let newest = migrator.iter().map(|m| m.version).max().unwrap_or(0);
    check_compat(pool, newest).await
}

/// Refuses a database that a server whose newest migration is `newest` must
/// not use, for example because it would ignore newer access rules.
async fn check_compat(pool: &PgPool, newest: i64) -> anyhow::Result<()> {
    let min: Option<i64> = sqlx::query_scalar("SELECT min_server_migration FROM schema_compat")
        .fetch_optional(pool)
        .await
        .context("reading schema_compat")?;
    let min = min.context("schema_compat is empty: cannot tell whether this server is safe")?;
    anyhow::ensure!(
        min <= newest,
        "this database needs a newer mtr-server (migration {min} or later, this one has {newest}); \
         start the newer release, or restore the backup from before the upgrade"
    );
    let applied: Option<i64> = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .context("reading the applied migrations")?;
    if let Some(applied) = applied.filter(|v| *v > newest) {
        tracing::warn!(
            applied,
            newest,
            "the database was migrated by a newer mtr-server; its newer features are unavailable"
        );
    }
    Ok(())
}

/// Converts epoch milliseconds to a timestamp, clamping garbage values to the
/// epoch instead of failing the whole batch.
pub(crate) fn ms_to_ts(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a decision, a rollback could silently drop access rules.
    #[test]
    fn every_migration_says_whether_older_servers_may_run() {
        for m in migrator().iter().filter(|m| m.version >= 4) {
            let sql = m.sql.as_str();
            let v = m.version;
            let raises = sql.contains(&format!("SET min_server_migration = {v};"))
                || sql.contains(&format!("(min_server_migration) VALUES ({v});"));
            let ok = if sql.starts_with("-- older servers: safe") {
                !sql.contains("min_server_migration")
            } else {
                sql.starts_with("-- older servers: refuse") && raises
            };
            assert!(
                ok,
                "migration {v} must start with `-- older servers: safe`, or with \
                 `-- older servers: refuse` and run \
                 `UPDATE schema_compat SET min_server_migration = {v};`"
            );
        }
    }
}
