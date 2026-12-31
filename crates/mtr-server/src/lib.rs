//! mtrapp control plane.
//!
//! One process serves two listeners over a shared Postgres database:
//!
//! * the agent gRPC endpoint ([`grpc`]), TLS with optional client
//!   certificates issued by the internal CA ([`ca`]);
//! * the HTTP endpoint ([`api`], [`web`]): REST + SSE for the UI and the
//!   embedded single-page app.
//!
//! [`Server::start`] binds both and returns a handle; [`run`] drives that
//! handle until a shutdown future resolves.

pub mod api;
pub mod ca;
pub mod cache;
pub mod config;
pub mod db;
pub mod error;
pub mod events;
pub mod grpc;
pub mod hub;
pub mod password;
pub mod proxy;
pub mod ratelimit;
pub mod retention;
pub mod state;
pub mod web;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use uuid::Uuid;

pub use config::Config;

use serde_json::json;

use crate::ca::CertAuthority;
use crate::db::audit::{self, Action, Actor};
use crate::hub::Hub;
use crate::proxy::TrustedProxies;
use crate::ratelimit::{FailureLimiter, KeyedBuckets};
use crate::state::{AppState, Shared};

/// How long the HTTP server and the gRPC server get to finish in-flight work
/// after shutdown was requested.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Server-initiated HTTP/2 PING interval on agent connections.
const GRPC_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
/// How long a PING may stay unanswered before the connection is dropped.
const GRPC_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// TCP keepalive on agent connections.
const GRPC_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// How often finished ad-hoc sessions are swept.
const ADHOC_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
/// Length of a generated password (bootstrap admin, reset).
const GENERATED_PASSWORD_BYTES: usize = 18;

/// A running control plane.
pub struct Server {
    http_addr: SocketAddr,
    grpc_addr: SocketAddr,
    ca_pem: String,
    state: AppState,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
}

impl Server {
    /// Connects to Postgres, migrates, loads the CA, binds both listeners
    /// and starts serving in the background.
    ///
    /// Listener addresses may use port 0; the bound ports are available from
    /// [`Server::http_addr`] and [`Server::grpc_addr`].
    ///
    /// # Errors
    /// Any start-up failure: database, CA files, bind errors, TLS material.
    pub async fn start(config: Config) -> anyhow::Result<Self> {
        let trusted_proxies = TrustedProxies::parse(&config.trusted_proxies)
            .map_err(|e| anyhow::anyhow!("invalid MTR_TRUSTED_PROXIES: {e}"))?;
        let ingest_pool = db::connect_ingest(&config.database_url, config.db_ingest_pool)
            .await
            .context("connecting to Postgres")?;
        db::migrate(&ingest_pool)
            .await
            .context("running migrations")?;
        let stale = db::agents::reset_connections(&ingest_pool)
            .await
            .context("resetting agent connection state")?;
        if stale > 0 {
            tracing::info!(
                count = stale,
                "marked agents from a previous run as offline"
            );
        }
        bootstrap_admin(&ingest_pool, &config).await?;

        check_ca_present(&ingest_pool, &config).await?;
        let ca = CertAuthority::load_or_create(&config.data_dir).context("loading the CA")?;
        let identity = ca
            .ensure_server_identity(&config.grpc_tls_names)
            .context("preparing the gRPC server certificate")?;
        let ca_pem = ca.cert_pem().to_owned();

        let shutdown = CancellationToken::new();
        let dummy_hash = password::hash(password::random_token(16)).await?;
        let pool = db::connect_api(
            &config.database_url,
            config.db_api_pool,
            config.api_statement_timeout_s,
        )
        .await
        .context("connecting the API pool to Postgres")?;
        let state = AppState::new(Shared {
            pool,
            ingest_pool,
            heavy: tokio::sync::Semaphore::new(config.api_heavy_concurrency.max(1) as usize),
            paths_cache: api::new_paths_cache(),
            trusted_proxies,
            renew_limiter: KeyedBuckets::new(1, 1.0 / 60.0),
            message_limiter: KeyedBuckets::new(
                grpc::MESSAGE_BURST,
                f64::from(grpc::MESSAGE_RATE_PER_S),
            ),
            session_watch: Default::default(),
            config: config.clone(),
            ca,
            hub: Hub::new(),
            shutdown: shutdown.clone(),
            login_limiter: FailureLimiter::login(),
            // 100 at once, then one a second: at most about 86,000 rows a day.
            audit_failures: KeyedBuckets::new(100, 1.0),
            enroll_limiter: FailureLimiter::enrollment(),
            dummy_hash,
        });

        let http_listener = tokio::net::TcpListener::bind(config.http_addr)
            .await
            .with_context(|| format!("binding HTTP listener {}", config.http_addr))?;
        let http_addr = http_listener.local_addr()?;
        let grpc_incoming = TcpIncoming::bind(config.grpc_addr)
            .with_context(|| format!("binding gRPC listener {}", config.grpc_addr))?
            .with_nodelay(Some(true))
            .with_keepalive(Some(GRPC_TCP_KEEPALIVE));
        let grpc_addr = grpc_incoming.local_addr()?;

        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(identity.cert_pem, identity.key_pem))
            .client_ca_root(Certificate::from_pem(&ca_pem))
            .client_auth_optional(true);
        let grpc_server = tonic::transport::Server::builder()
            .tls_config(tls)
            .context("configuring gRPC TLS")?
            .http2_keepalive_interval(Some(GRPC_KEEPALIVE_INTERVAL))
            .http2_keepalive_timeout(Some(GRPC_KEEPALIVE_TIMEOUT))
            .add_service(
                grpc::AgentServiceServer::new(grpc::AgentApi::new(state.clone()))
                    .max_decoding_message_size(grpc::MAX_DECODING_MESSAGE_SIZE),
            );

        let app = api::router(
            state.clone(),
            web::WebSource::from_config(config.web_dir.as_deref()),
        );

        let mut tasks = JoinSet::new();
        tasks.spawn(serve_http(http_listener, app, shutdown.clone()));
        tasks.spawn(serve_grpc(grpc_server, grpc_incoming, shutdown.clone()));
        tasks.spawn(retention::run_loop(
            state.ingest_pool.clone(),
            config.retention_days,
            shutdown.clone(),
        ));
        tasks.spawn(sweep_adhoc(state.clone(), shutdown.clone()));

        tracing::info!(%http_addr, %grpc_addr, "mtr-server started");
        Ok(Self {
            http_addr,
            grpc_addr,
            ca_pem,
            state,
            shutdown,
            tasks,
        })
    }

    /// The bound address of the HTTP listener.
    pub fn http_addr(&self) -> SocketAddr {
        self.http_addr
    }

    /// The bound address of the gRPC listener.
    pub fn grpc_addr(&self) -> SocketAddr {
        self.grpc_addr
    }

    /// The internal CA certificate (PEM) agents must trust.
    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    /// The Postgres pool of the REST API (with the statement timeout).
    pub fn pool(&self) -> &sqlx::PgPool {
        &self.state.pool
    }

    /// The Postgres pool of the agent gRPC endpoint.
    pub fn ingest_pool(&self) -> &sqlx::PgPool {
        &self.state.ingest_pool
    }

    /// A token that triggers shutdown when cancelled.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Stops accepting work, closes agent sessions and SSE streams and
    /// waits for the background tasks to end.
    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        self.state.hub.disconnect_all();
        while let Some(res) = self.tasks.join_next().await {
            if let Err(err) = res
                && !err.is_cancelled()
            {
                tracing::error!(error = %err, "server task failed");
            }
        }
        self.state.pool.close().await;
        self.state.ingest_pool.close().await;
    }

    /// Resolves when any background task ends on its own, which only
    /// happens after a failure.
    async fn wait_for_failure(&mut self) {
        match self.tasks.join_next().await {
            Some(Ok(())) => {}
            Some(Err(err)) => tracing::error!(error = %err, "server task failed"),
            None => {}
        }
    }
}

/// Starts the server and runs it until `shutdown` resolves (or a listener
/// stops unexpectedly), then shuts down gracefully.
///
/// # Errors
/// Start-up failures; see [`Server::start`].
pub async fn run(
    config: Config,
    shutdown: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    let mut server = Server::start(config).await?;
    tokio::select! {
        () = shutdown => tracing::info!("shutdown requested"),
        () = server.wait_for_failure() => tracing::error!("a server task ended unexpectedly"),
    }
    server.shutdown().await;
    tracing::info!("mtr-server stopped");
    Ok(())
}

/// Refuses to start with a fresh CA while agents are enrolled: their
/// certificates were issued by the lost CA and none of them could connect.
async fn check_ca_present(pool: &sqlx::PgPool, config: &Config) -> anyhow::Result<()> {
    if CertAuthority::files_exist(&config.data_dir) {
        return Ok(());
    }
    let enrolled = db::agents::count(pool)
        .await
        .context("counting enrolled agents")?;
    if enrolled == 0 {
        return Ok(());
    }
    if config.ca_regenerate {
        tracing::warn!(
            enrolled,
            "MTR_CA_REGENERATE=true: creating a new CA; all {enrolled} enrolled agents must re-enroll"
        );
        return Ok(());
    }
    anyhow::bail!(
        "CA files missing but {enrolled} agents are enrolled; restore MTR_DATA_DIR/ca from backup \
         or set MTR_CA_REGENERATE=true (all agents must re-enroll)"
    )
}

/// Name of the file the generated bootstrap password is written to.
pub const ADMIN_PASSWORD_FILE: &str = "admin-password.txt";

/// Creates the first admin when no user exists yet.
async fn bootstrap_admin(pool: &sqlx::PgPool, config: &Config) -> anyhow::Result<()> {
    let (password, generated) = match &config.admin_password {
        Some(p) if !p.is_empty() => (p.clone(), false),
        _ => (password::random_token(GENERATED_PASSWORD_BYTES), true),
    };
    let hash = password::hash(password.clone()).await?;
    let id = Uuid::new_v4();
    let creating = "creating the bootstrap admin";
    let mut tx = pool.begin().await.context(creating)?;
    let created = db::users::create_if_none(&mut tx, id, &config.admin_username, &hash)
        .await
        .context(creating)?;
    if created {
        audit::commit(
            tx,
            &Actor::other("first server start", None),
            Action::UserCreated,
            Some((id, &config.admin_username)),
            json!({"role": "admin"}),
        )
        .await
        .context(creating)?;
        if generated {
            let path = config.data_dir.join(ADMIN_PASSWORD_FILE);
            match write_password_file(&path, &password) {
                Ok(()) => tracing::warn!(
                    username = %config.admin_username,
                    "generated admin password written to {}; delete it after first login",
                    path.display()
                ),
                Err(err) => {
                    tracing::warn!(
                        username = %config.admin_username,
                        error = %err,
                        "could not write the generated admin password to {}; printing it once to stderr",
                        path.display()
                    );
                    // Deliberately not through `tracing`: log pipelines
                    // must never see the password.
                    eprintln!(
                        "mtr-server: initial admin '{}' password: {password}",
                        config.admin_username
                    );
                }
            }
        } else {
            tracing::info!(username = %config.admin_username, "created the initial admin");
        }
    }
    Ok(())
}

/// Outcome of [`reset_password`].
pub struct PasswordReset {
    /// The new password.
    pub password: String,
    /// How many sessions of the user were ended.
    pub sessions_ended: usize,
}

/// Gives `username` a new random password and ends all of the user's sessions.
/// Works next to a running server: open event streams end when they next
/// re-check their session.
///
/// # Errors
/// The database is unreachable, or the user does not exist or is disabled.
pub async fn reset_password(config: &Config, username: &str) -> anyhow::Result<PasswordReset> {
    let pool = db::connect_ingest(&config.database_url, 1)
        .await
        .context("connecting to Postgres (is MTR_DATABASE_URL set as for the server?)")?;
    let missing = || format!("there is no user '{username}' in this database");
    let user = db::users::find_by_username(&pool, username)
        .await
        .context("looking up the user")?
        .with_context(missing)?;
    anyhow::ensure!(
        !user.disabled,
        "'{username}' is disabled; an admin can enable the user on the Users page"
    );
    let password = password::random_token(GENERATED_PASSWORD_BYTES);
    let hash = password::hash(password.clone()).await?;
    let resetting = "resetting the password";
    let mut tx = pool.begin().await.context(resetting)?;
    let sessions_ended = db::users::reset_password(&mut tx, user.id, &hash)
        .await
        .context(resetting)?
        .with_context(missing)?
        .len();
    audit::commit(
        tx,
        &Actor::other("reset-password command", None),
        Action::PasswordReset,
        Some((user.id, username)),
        json!({}),
    )
    .await
    .context(resetting)?;
    Ok(PasswordReset {
        password,
        sessions_ended,
    })
}

/// Writes `password` plus a newline to a new file with mode 0600; never
/// overwrites an existing file.
fn write_password_file(path: &std::path::Path, password: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(password.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

async fn serve_http(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    shutdown: CancellationToken,
) {
    let graceful = shutdown.clone();
    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { graceful.cancelled().await });
    run_with_grace(
        "HTTP",
        std::future::IntoFuture::into_future(serve),
        &shutdown,
    )
    .await;
}

async fn serve_grpc(
    server: tonic::transport::server::Router,
    incoming: TcpIncoming,
    shutdown: CancellationToken,
) {
    let graceful = shutdown.clone();
    let serve =
        server.serve_with_incoming_shutdown(incoming, async move { graceful.cancelled().await });
    run_with_grace("gRPC", serve, &shutdown).await;
}

/// Awaits a server future; after shutdown was requested it is abandoned once
/// [`SHUTDOWN_GRACE`] has elapsed so that a stuck connection cannot hang exit.
async fn run_with_grace<F, E>(name: &str, serve: F, shutdown: &CancellationToken)
where
    F: std::future::Future<Output = Result<(), E>>,
    E: std::fmt::Display,
{
    tokio::pin!(serve);
    let result = tokio::select! {
        res = &mut serve => res,
        () = async {
            shutdown.cancelled().await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!(server = name, "graceful shutdown timed out");
            return;
        }
    };
    if let Err(err) = result {
        tracing::error!(server = name, error = %err, "server failed");
    }
}

/// Periodically drops ad-hoc sessions that finished a while ago.
async fn sweep_adhoc(state: AppState, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(ADHOC_SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = ticker.tick() => state.hub.sweep_adhoc(Instant::now()),
        }
    }
}
