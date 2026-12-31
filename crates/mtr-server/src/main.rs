//! `mtr-server` binary: parses the configuration and runs the control plane
//! or one of the maintenance commands.

use clap::{Parser, Subcommand, ValueEnum};
use mtr_server::Config;
use tracing_subscriber::EnvFilter;

/// Log output format.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    /// Human-readable lines.
    Text,
    /// One JSON object per line.
    Json,
}

#[derive(Debug, Parser)]
#[command(version, about = "mtrapp control plane")]
struct Cli {
    #[command(flatten)]
    config: Config,

    /// Log output format.
    #[arg(long, env = "MTR_LOG_FORMAT", value_enum, default_value = "text")]
    log_format: LogFormat,

    #[command(subcommand)]
    command: Option<Command>,
}

/// Maintenance commands; without one the server runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Give a UI user a new random password, print it and end the user's
    /// sessions. Needs only the database; the server may keep running.
    ResetPassword {
        /// The user to reset. Defaults to the configured admin username.
        #[arg(long)]
        username: Option<String>,
    },
}

/// Prints the password alone on stdout and everything else on stderr.
async fn reset_password(config: &Config, username: Option<&str>) -> anyhow::Result<()> {
    let username = username.unwrap_or(&config.admin_username);
    let reset = mtr_server::reset_password(config, username).await?;
    eprintln!(
        "New password for '{username}' ({} sessions ended). Log in and choose your own:",
        reset.sessions_ended
    );
    println!("{}", reset.password);
    Ok(())
}

fn init_tracing(format: LogFormat) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn,tower_http=info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder.json().init(),
    }
}

/// Resolves on SIGINT or SIGTERM.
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
            Err(err) => {
                tracing::warn!(error = %err, "cannot listen for SIGTERM");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Command::ResetPassword { username }) = &cli.command {
        // No logging: it would mix with the password on stdout.
        return reset_password(&cli.config, username.as_deref()).await;
    }
    init_tracing(cli.log_format);
    mtr_server::run(cli.config, shutdown_signal()).await
}
