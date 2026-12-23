//! `mtr-agent`: the mtrapp probe agent.
//!
//! Subcommands: `enroll` (one-time registration), `run` (the daemon), `trace`
//! (a local one-off MTR) and `status` (local state summary).

mod adhoc;
mod asn;
mod config;
mod convert;
mod identity;
mod link;
mod ownership;
mod probe;
mod resolve;
mod scheduler;
mod status;
mod store;
mod trace_cmd;

#[cfg(test)]
mod integration_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use tokio_util::sync::CancellationToken;

use crate::adhoc::AdhocManager;
use crate::asn::AsnResolver;
use crate::config::{DataDir, PrivilegeMode, default_data_dir};
use crate::identity::{EnrollOptions, Identity};
use crate::link::{Link, MAX_BACKOFF, MIN_BACKOFF};
use crate::probe::TrippyProber;
use crate::scheduler::{Scheduler, SchedulerOptions};
use crate::store::{Store, retention};

/// Log output format.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(name = "mtr-agent", version, about = "mtrapp probe agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Args)]
struct DataDirArg {
    /// Directory holding the database and identity files.
    #[arg(long, env = "MTR_AGENT_DATA_DIR")]
    data_dir: Option<PathBuf>,
}

impl DataDirArg {
    fn resolve(&self) -> DataDir {
        DataDir::new(self.data_dir.clone().unwrap_or_else(default_data_dir))
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Register this agent with the control plane.
    Enroll {
        /// gRPC server URL, e.g. https://mtr.example.com:8443.
        #[arg(long, env = "MTR_AGENT_SERVER")]
        server: String,
        /// Enrollment token secret shown in the UI.
        #[arg(long, env = "MTR_AGENT_TOKEN", hide_env_values = true)]
        token: String,
        /// URL to download the server CA certificate from.
        #[arg(long, env = "MTR_AGENT_CA_URL")]
        ca_url: String,
        /// SHA-256 (hex) of the CA certificate's DER; the download is pinned to it.
        #[arg(long, env = "MTR_AGENT_CA_SHA256")]
        ca_sha256: String,
        #[command(flatten)]
        data: DataDirArg,
        /// Free-form region label.
        #[arg(long, env = "MTR_AGENT_REGION")]
        region: Option<String>,
        /// Replace an existing identity.
        #[arg(long, env = "MTR_AGENT_FORCE")]
        force: bool,
    },
    /// Run the agent.
    Run {
        #[command(flatten)]
        data: DataDirArg,
        /// How raw sockets are opened.
        #[arg(
            long,
            value_enum,
            default_value = "auto",
            env = "MTR_AGENT_PRIVILEGE_MODE"
        )]
        privilege_mode: PrivilegeMode,
        /// Allow probing private, loopback and link-local destinations (the
        /// server must allow it too).
        #[arg(long, env = "MTR_AGENT_ALLOW_PRIVATE_TARGETS")]
        allow_private_targets: bool,
        /// Maximum number of traces running at the same time.
        #[arg(long, default_value_t = 8, env = "MTR_AGENT_MAX_CONCURRENT_TRACES")]
        max_concurrent_traces: usize,
        /// Do not look up origin ASNs.
        #[arg(long, env = "MTR_AGENT_NO_ASN_LOOKUP")]
        no_asn_lookup: bool,
        /// Log output format.
        #[arg(long, value_enum, default_value = "text", env = "MTR_AGENT_LOG_FORMAT")]
        log_format: LogFormat,
    },
    /// Run one MTR locally and print the result.
    Trace(trace_cmd::TraceArgs),
    /// Print identity, certificate expiry, configuration and outbox state.
    Status {
        #[command(flatten)]
        data: DataDirArg,
    },
}

fn init_logging(format: LogFormat) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder.json().init(),
    }
}

/// Resolves when the process is asked to stop (Ctrl-C or SIGTERM).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

struct RunOptions {
    data: DataDir,
    privilege_mode: PrivilegeMode,
    allow_private_targets: bool,
    max_concurrent_traces: usize,
    no_asn_lookup: bool,
}

async fn run_agent(opts: RunOptions) -> Result<()> {
    // Fail early and clearly when not enrolled, before creating anything in
    // what may be the wrong data directory.
    let identity = Identity::load(&opts.data)?;
    opts.data
        .ensure()
        .with_context(|| format!("securing data directory {}", opts.data.root().display()))?;
    let store = Store::open(&opts.data.db_path()).map_err(|e| {
        if ownership::is_permission_denied(&e) {
            let db = opts.data.db_path();
            anyhow::anyhow!(ownership::denied_message(
                &db,
                opts.data.root(),
                &ownership::DeniedInfo::inspect(&db)
            ))
        } else {
            e
        }
    })?;
    tracing::info!(
        agent_id = %identity.agent_id,
        server = %identity.server_url,
        data_dir = %opts.data.root().display(),
        "starting mtr-agent {}",
        env!("CARGO_PKG_VERSION")
    );

    let prober = Arc::new(TrippyProber::new(opts.privilege_mode));
    let asn = Arc::new(AsnResolver::new(Some(store.clone()), !opts.no_asn_lookup));
    let scheduler = Arc::new(Scheduler::new(
        store.clone(),
        prober.clone(),
        Arc::clone(&asn),
        &SchedulerOptions {
            max_concurrent_traces: opts.max_concurrent_traces,
            local_allow_private: opts.allow_private_targets,
            stagger: true,
        },
    ));
    let adhoc = Arc::new(AdhocManager::new(prober, asn));
    let version = scheduler.start_persisted().await?;
    tracing::info!(
        config_version = version,
        targets = scheduler.active_targets(),
        "resumed persisted configuration"
    );

    let cancel = CancellationToken::new();
    let retention_task = tokio::spawn(retention::run_loop(store.clone(), cancel.clone()));
    let link = Link {
        data_dir: opts.data.clone(),
        store,
        scheduler: Arc::clone(&scheduler),
        adhoc,
        outbox_notify: scheduler.outbox_notify(),
        started: Instant::now(),
        min_backoff: MIN_BACKOFF,
        max_backoff: MAX_BACKOFF,
    };
    let link_cancel = cancel.clone();
    let link_task = tokio::spawn(async move { link.run(link_cancel).await });

    shutdown_signal().await;
    tracing::info!("shutting down");
    cancel.cancel();
    scheduler.shutdown();
    let _ = link_task.await;
    let _ = retention_task.await;
    let skipped = scheduler.skipped_ticks();
    if skipped > 0 {
        tracing::warn!(
            skipped_ticks = skipped,
            "runs were skipped because traces overran their interval or the concurrency limit; \
             raise --max-concurrent-traces or lengthen target intervals"
        );
    }
    Ok(())
}

async fn real_main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Enroll {
            server,
            token,
            ca_url,
            ca_sha256,
            data,
            region,
            force,
        } => {
            init_logging(LogFormat::Text);
            let dir = data.resolve();
            let agent_id = identity::enroll(
                &dir,
                &EnrollOptions {
                    server,
                    token,
                    ca_url,
                    ca_sha256,
                    region,
                    force,
                },
            )
            .await?;
            println!(
                "enrolled as agent {agent_id}; identity stored in {}",
                dir.identity_dir().display()
            );
            println!(
                "start the agent with the same data directory: mtr-agent run --data-dir {} \
                 (or MTR_AGENT_DATA_DIR)",
                dir.root().display()
            );
            Ok(())
        }
        Command::Run {
            data,
            privilege_mode,
            allow_private_targets,
            max_concurrent_traces,
            no_asn_lookup,
            log_format,
        } => {
            init_logging(log_format);
            run_agent(RunOptions {
                data: data.resolve(),
                privilege_mode,
                allow_private_targets,
                max_concurrent_traces,
                no_asn_lookup,
            })
            .await
        }
        Command::Trace(args) => {
            init_logging(LogFormat::Text);
            let cancel = CancellationToken::new();
            let on_signal = cancel.clone();
            tokio::spawn(async move {
                shutdown_signal().await;
                on_signal.cancel();
            });
            trace_cmd::run(args, cancel).await
        }
        Command::Status { data } => {
            print!("{}", status::report(&data.resolve())?);
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = real_main().await {
        eprintln!("error: {e:#}");
        // 2: the trace ran but the destination never replied.
        let code = if e.is::<trace_cmd::DestinationUnreached>() {
            2
        } else {
            1
        };
        std::process::exit(code);
    }
}
