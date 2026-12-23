//! Postgres access: pool setup, embedded migrations and one module per
//! aggregate. All queries are runtime-checked (no compile-time macros).

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

/// Wraps a `format!`-built query that only interpolates compile-time
/// constants (shared column lists), never user input.
macro_rules! sql {
    ($($arg:tt)*) => {
        sqlx::AssertSqlSafe(format!($($arg)*))
    };
}
pub(crate) use sql;

pub mod agents;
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

/// Applies the embedded migrations.
///
/// # Errors
/// Fails when a migration cannot be applied.
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

/// Converts epoch milliseconds to a timestamp, clamping garbage values to the
/// epoch instead of failing the whole batch.
pub(crate) fn ms_to_ts(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
}
