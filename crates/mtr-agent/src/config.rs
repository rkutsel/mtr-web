//! Configuration types shared across the agent: data directory layout, the
//! persisted target specification and the agent settings.

use std::path::{Path, PathBuf};

use clap::ValueEnum;
use mtr_core::safety::{self, SafetyPolicy};
use mtr_proto as pb;
use serde::{Deserialize, Serialize};

/// Default local retention of runs and hop statistics.
pub const DEFAULT_RETENTION_DAYS: u32 = 14;
/// Default hysteresis for path changes (matches `mtr_core::DetectorConfig`).
pub const DEFAULT_CONFIRM_RUNS: u32 = 3;
/// Default probe port for TCP when a target does not set one.
pub const DEFAULT_TCP_PORT: u16 = 80;
/// Default base port for UDP probes when a target does not set one.
pub const DEFAULT_UDP_PORT: u16 = 33434;

/// Default data directory: `/var/lib/mtr-agent` on Linux when running as root
/// or under systemd `StateDirectory=`, otherwise `./data/agent`.
pub fn default_data_dir() -> PathBuf {
    if cfg!(target_os = "linux")
        && (running_as_root() || std::env::var_os("STATE_DIRECTORY").is_some())
    {
        PathBuf::from("/var/lib/mtr-agent")
    } else {
        PathBuf::from("./data/agent")
    }
}

#[cfg(target_os = "linux")]
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

#[cfg(not(target_os = "linux"))]
fn running_as_root() -> bool {
    false
}

/// The layout of the agent's data directory.
#[derive(Debug, Clone)]
pub struct DataDir {
    root: PathBuf,
}

impl DataDir {
    /// Wraps a directory path.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates the data directory, readable by the agent's user only (mode
    /// 0700 on Unix): it holds the private key and the telemetry database.
    /// An existing directory that is open to group or others is tightened.
    ///
    /// # Errors
    /// Fails when the directory cannot be created.
    pub fn ensure(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.root)?;
            let mode = std::fs::metadata(&self.root)?.permissions().mode();
            if mode & 0o077 != 0 {
                // Not ours to change (e.g. a shared directory): carry on
                // and say so, the files inside have their own modes.
                if let Err(e) =
                    std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))
                {
                    tracing::warn!(
                        dir = %self.root.display(),
                        mode = format!("{:o}", mode & 0o777),
                        error = %e,
                        "data directory is accessible by other users and cannot be restricted"
                    );
                }
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&self.root)
        }
    }

    /// SQLite database file.
    pub fn db_path(&self) -> PathBuf {
        self.root.join("agent.db")
    }

    /// Directory holding the identity files.
    pub fn identity_dir(&self) -> PathBuf {
        self.root.join("identity")
    }

    /// Private key (PEM, mode 0600).
    pub fn key_path(&self) -> PathBuf {
        self.identity_dir().join("key.pem")
    }

    /// Client certificate (PEM).
    pub fn cert_path(&self) -> PathBuf {
        self.identity_dir().join("cert.pem")
    }

    /// Internal CA certificate (PEM).
    pub fn ca_path(&self) -> PathBuf {
        self.identity_dir().join("ca.pem")
    }

    /// `server.json` with the server URL and agent id.
    pub fn server_json_path(&self) -> PathBuf {
        self.identity_dir().join("server.json")
    }
}

/// How the probe engine opens sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PrivilegeMode {
    /// Try raw sockets first, fall back to unprivileged datagram sockets.
    Auto,
    /// Raw sockets only.
    Privileged,
    /// Unprivileged (datagram) sockets only.
    Unprivileged,
}

/// Probe protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Proto {
    /// ICMP echo.
    Icmp,
    /// UDP.
    Udp,
    /// TCP SYN.
    Tcp,
}

impl Proto {
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Icmp => "icmp",
            Proto::Udp => "udp",
            Proto::Tcp => "tcp",
        }
    }
}

/// Multipath strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Multipath {
    /// Classic traceroute: varying ports.
    Classic,
    /// Paris: constant flow identifier.
    Paris,
    /// Dublin: IP identification carries the sequence.
    Dublin,
}

/// Address family preference of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    /// Prefer IPv4, fall back to IPv6.
    Any,
    /// IPv4 only.
    Ipv4,
    /// IPv6 only.
    Ipv6,
}

/// A validated monitored target, as persisted in `targets.spec_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetSpec {
    /// Target id (UUID assigned by the server).
    pub id: String,
    /// Hostname or IP literal.
    pub host: String,
    /// Probe protocol.
    pub protocol: Proto,
    /// Destination port, 0 = protocol default.
    pub port: u16,
    /// Seconds between runs.
    pub interval_s: u32,
    /// Probe rounds per run.
    pub rounds: u32,
    /// Maximum TTL.
    pub max_ttl: u8,
    /// Multipath strategy.
    pub multipath: Multipath,
    /// Address family preference.
    pub address_family: Family,
}

/// Parameters shared by scheduled targets and ad-hoc requests, validated.
#[derive(Debug, Clone, Copy)]
pub struct ProbeParams {
    /// Probe protocol.
    pub protocol: Proto,
    /// Destination port.
    pub port: u16,
    /// Rounds.
    pub rounds: u32,
    /// Max TTL.
    pub max_ttl: u8,
    /// Multipath strategy.
    pub multipath: Multipath,
    /// Address family.
    pub family: Family,
}

/// Maps the proto enums and numbers of a target/ad-hoc request to typed
/// values, rejecting unknown enum values and out-of-range ports.
pub fn parse_probe_params(
    protocol: i32,
    port: u32,
    rounds: u32,
    max_ttl: u32,
    multipath: i32,
    family: i32,
) -> Result<ProbeParams, String> {
    let protocol = match pb::Protocol::try_from(protocol) {
        Ok(pb::Protocol::Unspecified | pb::Protocol::Icmp) => Proto::Icmp,
        Ok(pb::Protocol::Udp) => Proto::Udp,
        Ok(pb::Protocol::Tcp) => Proto::Tcp,
        Err(_) => return Err(format!("unknown protocol value {protocol}")),
    };
    let multipath = match pb::MultipathStrategy::try_from(multipath) {
        Ok(pb::MultipathStrategy::Unspecified | pb::MultipathStrategy::Paris) => Multipath::Paris,
        Ok(pb::MultipathStrategy::Classic) => Multipath::Classic,
        Ok(pb::MultipathStrategy::Dublin) => Multipath::Dublin,
        Err(_) => return Err(format!("unknown multipath strategy value {multipath}")),
    };
    let family = match pb::AddressFamily::try_from(family) {
        Ok(pb::AddressFamily::Unspecified) => Family::Any,
        Ok(pb::AddressFamily::Ipv4) => Family::Ipv4,
        Ok(pb::AddressFamily::Ipv6) => Family::Ipv6,
        Err(_) => return Err(format!("unknown address family value {family}")),
    };
    let port = u16::try_from(port).map_err(|_| format!("port {port} is out of range"))?;
    safety::validate_params(None, rounds, max_ttl).map_err(|e| e.to_string())?;
    let max_ttl =
        u8::try_from(max_ttl).map_err(|_| format!("max_ttl {max_ttl} is out of range"))?;
    Ok(ProbeParams {
        protocol,
        port,
        rounds,
        max_ttl,
        multipath,
        family,
    })
}

impl TargetSpec {
    /// True when the target asks for a non-default multipath strategy that
    /// its protocol cannot honour: only UDP flows are steered by it, ICMP and
    /// TCP probes ignore it.
    pub fn multipath_ignored(&self) -> bool {
        self.protocol != Proto::Udp && self.multipath != Multipath::Paris
    }

    /// Validates a target received from the server.
    ///
    /// # Errors
    /// Returns a human-readable reason when the target breaks a safety limit.
    pub fn from_proto(t: &pb::Target, policy: &SafetyPolicy) -> Result<TargetSpec, String> {
        if t.id.is_empty() || t.id.len() > 64 {
            return Err("target id must be 1..=64 characters".into());
        }
        safety::validate_host(&t.host, policy).map_err(|e| e.to_string())?;
        safety::validate_params(Some(t.interval_s), t.rounds, t.max_ttl)
            .map_err(|e| e.to_string())?;
        let p = parse_probe_params(
            t.protocol,
            t.port,
            t.rounds,
            t.max_ttl,
            t.multipath,
            t.address_family,
        )?;
        Ok(TargetSpec {
            id: t.id.clone(),
            host: t.host.clone(),
            protocol: p.protocol,
            port: p.port,
            interval_s: t.interval_s,
            rounds: p.rounds,
            max_ttl: p.max_ttl,
            multipath: p.multipath,
            address_family: p.family,
        })
    }

    /// Re-validates a persisted spec against a policy (used at startup).
    ///
    /// # Errors
    /// Returns a reason when the spec no longer passes validation.
    pub fn revalidate(&self, policy: &SafetyPolicy) -> Result<(), String> {
        safety::validate_host(&self.host, policy).map_err(|e| e.to_string())?;
        safety::validate_params(Some(self.interval_s), self.rounds, u32::from(self.max_ttl))
            .map_err(|e| e.to_string())
    }

    /// True when a change from `other` invalidates detector history
    /// (a different destination or probe shape).
    pub fn same_probe_shape(&self, other: &TargetSpec) -> bool {
        self.host == other.host
            && self.protocol == other.protocol
            && self.port == other.port
            && self.address_family == other.address_family
            && self.multipath == other.multipath
    }

    #[cfg(test)]
    /// The proto form of this spec.
    pub fn to_proto(&self) -> pb::Target {
        pb::Target {
            id: self.id.clone(),
            host: self.host.clone(),
            protocol: match self.protocol {
                Proto::Icmp => pb::Protocol::Icmp,
                Proto::Udp => pb::Protocol::Udp,
                Proto::Tcp => pb::Protocol::Tcp,
            } as i32,
            port: u32::from(self.port),
            interval_s: self.interval_s,
            rounds: self.rounds,
            max_ttl: u32::from(self.max_ttl),
            multipath: match self.multipath {
                Multipath::Classic => pb::MultipathStrategy::Classic,
                Multipath::Paris => pb::MultipathStrategy::Paris,
                Multipath::Dublin => pb::MultipathStrategy::Dublin,
            } as i32,
            address_family: match self.address_family {
                Family::Any => pb::AddressFamily::Unspecified,
                Family::Ipv4 => pb::AddressFamily::Ipv4,
                Family::Ipv6 => pb::AddressFamily::Ipv6,
            } as i32,
        }
    }
}

/// Server-provided agent settings, as persisted in `meta.settings_json`.
/// Zero values mean "use the default".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    /// Local retention of runs, in days (0 = default).
    pub retention_days: u32,
    /// Path-change hysteresis (0 = default).
    pub confirm_runs: u32,
    /// Server-side permission to probe private targets.
    pub allow_private_targets: bool,
}

impl Settings {
    /// Builds settings from the proto message.
    pub fn from_proto(s: Option<&pb::AgentSettings>) -> Settings {
        s.map(|s| Settings {
            retention_days: s.retention_days,
            confirm_runs: s.confirm_runs,
            allow_private_targets: s.allow_private_targets,
        })
        .unwrap_or_default()
    }

    /// Effective retention in days.
    pub fn retention_days(&self) -> u32 {
        if self.retention_days == 0 {
            DEFAULT_RETENTION_DAYS
        } else {
            self.retention_days
        }
    }

    /// Effective confirm-runs hysteresis.
    pub fn confirm_runs(&self) -> u32 {
        if self.confirm_runs == 0 {
            DEFAULT_CONFIRM_RUNS
        } else {
            self.confirm_runs
        }
    }
}

/// Current wall clock in Unix milliseconds.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(host: &str) -> pb::Target {
        pb::Target {
            id: "t1".into(),
            host: host.into(),
            protocol: pb::Protocol::Tcp as i32,
            port: 443,
            interval_s: 60,
            rounds: 5,
            max_ttl: 30,
            multipath: 0,
            address_family: 0,
        }
    }

    #[test]
    fn multipath_only_matters_for_udp() {
        let policy = SafetyPolicy::default();
        let mut t = target("example.com");
        let spec = |t: &pb::Target| TargetSpec::from_proto(t, &policy).unwrap();
        // The default strategy is never worth a warning.
        assert!(!spec(&t).multipath_ignored());
        t.multipath = pb::MultipathStrategy::Dublin as i32;
        assert!(spec(&t).multipath_ignored(), "TCP ignores dublin");
        t.protocol = pb::Protocol::Icmp as i32;
        assert!(spec(&t).multipath_ignored(), "ICMP ignores dublin");
        t.protocol = pb::Protocol::Udp as i32;
        assert!(!spec(&t).multipath_ignored(), "UDP honours dublin");
    }

    #[test]
    fn accepts_valid_target_and_roundtrips() {
        let policy = SafetyPolicy::default();
        let spec = TargetSpec::from_proto(&target("example.com"), &policy).unwrap();
        assert_eq!(spec.protocol, Proto::Tcp);
        assert_eq!(spec.multipath, Multipath::Paris);
        assert_eq!(spec.address_family, Family::Any);
        let again = TargetSpec::from_proto(&spec.to_proto(), &policy).unwrap();
        assert_eq!(spec, again);
        let json = serde_json::to_string(&spec).unwrap();
        assert_eq!(serde_json::from_str::<TargetSpec>(&json).unwrap(), spec);
    }

    #[test]
    fn rejects_unsafe_and_invalid_targets() {
        let strict = SafetyPolicy::default();
        assert!(TargetSpec::from_proto(&target("10.0.0.1"), &strict).is_err());
        let lab = SafetyPolicy {
            allow_private: true,
        };
        assert!(TargetSpec::from_proto(&target("10.0.0.1"), &lab).is_ok());
        let mut t = target("example.com");
        t.interval_s = 1;
        assert!(TargetSpec::from_proto(&t, &strict).is_err());
        let mut t = target("example.com");
        t.port = 70000;
        assert!(TargetSpec::from_proto(&t, &strict).is_err());
        let mut t = target("example.com");
        t.protocol = 42;
        assert!(TargetSpec::from_proto(&t, &strict).is_err());
        let mut t = target("example.com");
        t.id.clear();
        assert!(TargetSpec::from_proto(&t, &strict).is_err());
    }

    #[test]
    fn settings_defaults() {
        let s = Settings::default();
        assert_eq!(s.retention_days(), DEFAULT_RETENTION_DAYS);
        assert_eq!(s.confirm_runs(), DEFAULT_CONFIRM_RUNS);
    }

    #[test]
    fn data_dir_layout() {
        let d = DataDir::new("/x");
        assert_eq!(d.db_path(), PathBuf::from("/x/agent.db"));
        assert_eq!(d.key_path(), PathBuf::from("/x/identity/key.pem"));
    }

    #[cfg(unix)]
    #[test]
    fn data_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tmp");
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;

        // Created fresh, including missing parents.
        let dir = DataDir::new(tmp.path().join("a").join("agent"));
        dir.ensure().expect("create");
        assert_eq!(mode(dir.root()), 0o700);

        // An existing directory that others can read is tightened.
        let open = tmp.path().join("open");
        std::fs::create_dir(&open).expect("mkdir");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        DataDir::new(&open).ensure().expect("ensure");
        assert_eq!(mode(&open), 0o700);

        // And ensuring twice is fine.
        dir.ensure().expect("again");
        assert_eq!(mode(dir.root()), 0o700);
    }
}
