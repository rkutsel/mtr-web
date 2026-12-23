//! Server configuration: CLI flags that can also be set through `MTR_*`
//! environment variables (see "Configuration" in `docs/ARCHITECTURE.md`).

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{ArgAction, Parser};

/// Runtime configuration of the control plane.
#[derive(Debug, Clone, Parser)]
#[command(version, about = "mtrapp control plane")]
pub struct Config {
    /// Postgres connection URL.
    #[arg(
        long,
        env = "MTR_DATABASE_URL",
        default_value = "postgres://mtr:mtr@localhost:5433/mtr",
        hide_env_values = true
    )]
    pub database_url: String,

    /// Listen address of the UI, REST API and SSE streams.
    #[arg(long, env = "MTR_HTTP_ADDR", default_value = "0.0.0.0:8080")]
    pub http_addr: SocketAddr,

    /// Listen address of the agent gRPC endpoint (TLS).
    #[arg(long, env = "MTR_GRPC_ADDR", default_value = "0.0.0.0:8443")]
    pub grpc_addr: SocketAddr,

    /// Public base URL of the UI/API, used in the join command (`--ca-url`).
    /// Derived from the request `Host` / `X-Forwarded-Proto` when unset.
    #[arg(long, env = "MTR_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Public gRPC URL that agents dial (`--server` in the join command).
    #[arg(
        long,
        env = "MTR_GRPC_PUBLIC_URL",
        default_value = "https://localhost:8443"
    )]
    pub grpc_public_url: String,

    /// SANs (DNS names or IPs) of the gRPC server certificate.
    #[arg(
        long,
        env = "MTR_GRPC_TLS_NAMES",
        value_delimiter = ',',
        default_value = "localhost,127.0.0.1"
    )]
    pub grpc_tls_names: Vec<String>,

    /// Directory holding the internal CA and the gRPC server certificate.
    #[arg(long, env = "MTR_DATA_DIR", default_value = "./data/server")]
    pub data_dir: PathBuf,

    /// Username of the bootstrap admin (created only when no user exists).
    #[arg(long, env = "MTR_ADMIN_USERNAME", default_value = "admin")]
    pub admin_username: String,

    /// Password of the bootstrap admin (used only when no user exists). When
    /// unset, a random one is written to `<data-dir>/admin-password.txt`.
    #[arg(long, env = "MTR_ADMIN_PASSWORD", hide_env_values = true)]
    pub admin_password: Option<String>,

    /// Mark the session cookie `Secure`. Unset: `Secure` only when the
    /// request arrived with `X-Forwarded-Proto: https` from a trusted proxy;
    /// an explicit `true`/`false` always wins.
    #[arg(
        long,
        env = "MTR_COOKIE_SECURE",
        action = ArgAction::Set,
        value_name = "BOOL"
    )]
    pub cookie_secure: Option<bool>,

    /// Reverse proxies (comma-separated IPs or CIDRs) whose `X-Forwarded-*`
    /// headers are trusted. Empty: the TCP peer is always the client.
    #[arg(
        long,
        env = "MTR_TRUSTED_PROXIES",
        value_delimiter = ',',
        value_name = "IP|CIDR,..."
    )]
    pub trusted_proxies: Vec<String>,

    /// Create a new internal CA even though agents are enrolled (all agents
    /// must re-enroll). Without it start-up fails when the CA files are lost.
    #[arg(
        long,
        env = "MTR_CA_REGENERATE",
        action = ArgAction::Set,
        default_value_t = false,
        value_name = "BOOL"
    )]
    pub ca_regenerate: bool,

    /// Connections of the pool serving the agent gRPC endpoint.
    #[arg(long, env = "MTR_DB_INGEST_POOL", default_value_t = 8)]
    pub db_ingest_pool: u32,

    /// Connections of the pool serving the REST API and SSE.
    #[arg(long, env = "MTR_DB_API_POOL", default_value_t = 8)]
    pub db_api_pool: u32,

    /// `statement_timeout` of the REST pool, in seconds.
    #[arg(long, env = "MTR_API_STATEMENT_TIMEOUT_S", default_value_t = 15)]
    pub api_statement_timeout_s: u32,

    /// How many heavy queries (`/series`, `/paths`) may run at once.
    #[arg(long, env = "MTR_API_HEAVY_CONCURRENCY", default_value_t = 4)]
    pub api_heavy_concurrency: u32,

    /// Interval of SSE keep-alives, at which a stream re-checks its session.
    #[arg(
        long,
        env = "MTR_SSE_KEEPALIVE_S",
        default_value_t = 15,
        hide = true,
        value_parser = clap::value_parser!(u64).range(1..=15)
    )]
    pub sse_keepalive_s: u64,

    /// Lifetime of a UI session in hours.
    #[arg(long, env = "MTR_SESSION_TTL_HOURS", default_value_t = 168)]
    pub session_ttl_hours: u32,

    /// Validity of issued agent client certificates in days.
    #[arg(long, env = "MTR_AGENT_CERT_DAYS", default_value_t = 30)]
    pub agent_cert_days: u32,

    /// Retention of `run_summaries` in days.
    #[arg(long, env = "MTR_RETENTION_DAYS", default_value_t = 90)]
    pub retention_days: u32,

    /// Local SQLite retention pushed to agents, in days.
    #[arg(long, env = "MTR_AGENT_RETENTION_DAYS", default_value_t = 14)]
    pub agent_retention_days: u32,

    /// Hysteresis (confirming runs) for path changes pushed to agents.
    #[arg(long, env = "MTR_CONFIRM_RUNS", default_value_t = 3)]
    pub confirm_runs: u32,

    /// Allow private destinations (lab use).
    #[arg(
        long,
        env = "MTR_ALLOW_PRIVATE_TARGETS",
        action = ArgAction::Set,
        default_value_t = false,
        value_name = "BOOL"
    )]
    pub allow_private_targets: bool,

    /// Serve the UI from this directory instead of the embedded build.
    #[arg(long, env = "MTR_WEB_DIR")]
    pub web_dir: Option<PathBuf>,
}

impl Config {
    /// Parses a configuration from explicit arguments (without the program
    /// name), ignoring the process environment of the caller only for the
    /// flags that are given. Handy for tests and embedding.
    ///
    /// # Errors
    /// Returns the clap error when the arguments are invalid.
    pub fn try_from_args<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let program = std::ffi::OsString::from("mtr-server");
        Self::try_parse_from(std::iter::once(program).chain(args.into_iter().map(Into::into)))
    }

    /// The safety policy applied to every destination.
    pub(crate) fn safety_policy(&self) -> mtr_core::safety::SafetyPolicy {
        mtr_core::safety::SafetyPolicy {
            allow_private: self.allow_private_targets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_contract() {
        let c = Config::try_from_args(Vec::<String>::new()).expect("defaults parse");
        assert_eq!(c.http_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(c.grpc_addr.to_string(), "0.0.0.0:8443");
        assert_eq!(c.grpc_tls_names, ["localhost", "127.0.0.1"]);
        assert_eq!(c.agent_cert_days, 30);
        assert_eq!(c.session_ttl_hours, 168);
        assert_eq!(c.retention_days, 90);
        assert_eq!(c.agent_retention_days, 14);
        assert_eq!(c.confirm_runs, 3);
        assert_eq!(c.cookie_secure, None);
        assert!(c.trusted_proxies.is_empty());
        assert!(!c.ca_regenerate);
        assert_eq!(c.db_ingest_pool, 8);
        assert_eq!(c.db_api_pool, 8);
        assert_eq!(c.api_statement_timeout_s, 15);
        assert_eq!(c.api_heavy_concurrency, 4);
        assert!(!c.allow_private_targets);
        assert_eq!(c.admin_username, "admin");
    }

    #[test]
    fn flags_override_defaults() {
        let c = Config::try_from_args([
            "--cookie-secure",
            "true",
            "--grpc-tls-names",
            "a.example,10.0.0.1",
            "--http-addr",
            "127.0.0.1:0",
            "--trusted-proxies",
            "10.0.0.0/8,192.168.1.1",
            "--api-heavy-concurrency",
            "2",
        ])
        .expect("flags parse");
        assert_eq!(c.cookie_secure, Some(true));
        assert_eq!(c.trusted_proxies, ["10.0.0.0/8", "192.168.1.1"]);
        assert_eq!(c.api_heavy_concurrency, 2);
        assert_eq!(c.grpc_tls_names, ["a.example", "10.0.0.1"]);
        assert_eq!(c.http_addr.port(), 0);
    }
}
