//! `mtr-agent trace`: one local MTR printed as a table. No server needed.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Args;
use mtr_core::HopObservation;
use mtr_core::safety::{self, SafetyPolicy};
use tokio_util::sync::CancellationToken;

use crate::asn::AsnResolver;
use crate::config::{Family, Multipath, PrivilegeMode, Proto, parse_probe_params};
use crate::probe::{ProbeRequest, Prober, TrippyProber};
use crate::resolve::resolve_host;

/// Arguments of `mtr-agent trace`.
#[derive(Debug, Args)]
pub struct TraceArgs {
    /// Host name or IP address to trace.
    pub host: String,
    /// Probe protocol.
    #[arg(long, value_enum, default_value = "icmp")]
    pub protocol: Proto,
    /// Destination port for TCP/UDP (0 = protocol default).
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    /// Probe rounds.
    #[arg(long, default_value_t = 10)]
    pub rounds: u32,
    /// Maximum TTL.
    #[arg(long, default_value_t = 30)]
    pub max_ttl: u32,
    /// Multipath strategy (UDP only; ICMP and TCP probes ignore it).
    #[arg(long, value_enum)]
    pub multipath: Option<Multipath>,
    /// Address family.
    #[arg(long, value_enum, default_value = "any")]
    pub family: Family,
    /// How raw sockets are opened.
    #[arg(
        long,
        value_enum,
        default_value = "auto",
        env = "MTR_AGENT_PRIVILEGE_MODE"
    )]
    pub privilege_mode: PrivilegeMode,
    /// Allow private, loopback and link-local destinations.
    #[arg(long, env = "MTR_AGENT_ALLOW_PRIVATE_TARGETS")]
    pub allow_private_targets: bool,
    /// Skip ASN lookups.
    #[arg(long, env = "MTR_AGENT_NO_ASN_LOOKUP")]
    pub no_asn_lookup: bool,
}

/// The trace completed but the destination never answered. The table has
/// been printed; `main` turns this into exit status 2 so scripts can tell
/// "unreachable" from a usage error (1) and from success (0).
#[derive(Debug, thiserror::Error)]
#[error("destination did not reply")]
pub struct DestinationUnreached;

/// Multipath strategy applied to probes: only UDP honours it, the other
/// protocols always use their fixed flow. Returns the value for the probe
/// parameters and a note to show when the setting would be ignored.
fn effective_multipath(
    protocol: Proto,
    requested: Option<Multipath>,
) -> (Multipath, Option<String>) {
    let note = match (protocol, requested) {
        (Proto::Udp, _) | (_, None) => None,
        (_, Some(m)) => Some(format!(
            "note: --multipath {} has no effect on {} probes (UDP only)",
            multipath_name(m),
            proto_name(protocol)
        )),
    };
    (requested.unwrap_or(Multipath::Paris), note)
}

fn multipath_name(m: Multipath) -> &'static str {
    match m {
        Multipath::Classic => "classic",
        Multipath::Paris => "paris",
        Multipath::Dublin => "dublin",
    }
}

fn proto_name(p: Proto) -> &'static str {
    match p {
        Proto::Icmp => "ICMP",
        Proto::Udp => "UDP",
        Proto::Tcp => "TCP",
    }
}

/// Runs the trace and prints the result.
///
/// # Errors
/// Fails with a readable message on invalid input, DNS failure or probe
/// errors (for example missing socket permissions), and with
/// [`DestinationUnreached`] when the table was printed but the destination
/// never replied.
pub async fn run(args: TraceArgs, cancel: CancellationToken) -> Result<()> {
    let policy = SafetyPolicy {
        allow_private: args.allow_private_targets,
    };
    // Reject bad parameters before touching the network.
    let numeric_family = match args.family {
        Family::Any => 0,
        Family::Ipv4 => 1,
        Family::Ipv6 => 2,
    };
    let (multipath, multipath_note) = effective_multipath(args.protocol, args.multipath);
    if let Some(note) = multipath_note {
        eprintln!("{note}");
    }
    let params = parse_probe_params(
        proto_value(args.protocol),
        u32::from(args.port),
        args.rounds,
        args.max_ttl,
        multipath_value(multipath),
        numeric_family,
    );
    let params = match params {
        Ok(p) => p,
        Err(e) => bail!("{e}"),
    };
    safety::validate_host(&args.host, &policy).map_err(|e| anyhow::anyhow!("{e}"))?;
    let ip = match resolve_host(&args.host, params.family, &policy).await {
        Ok(ip) => ip,
        Err(e) => bail!("{e}"),
    };

    let prober = TrippyProber::new(args.privilege_mode);
    if let Some(reason) = prober.unsupported(params.protocol) {
        bail!("{reason}");
    }
    let asn = Arc::new(AsnResolver::new(None, !args.no_asn_lookup));
    eprintln!(
        "tracing {} ({}) with {} rounds, protocol {}",
        args.host,
        ip,
        params.rounds,
        params.protocol.as_str()
    );
    let observation = prober
        .trace(ProbeRequest {
            target_id: "local".to_string(),
            flow_key: "local".to_string(),
            first_sequence: None,
            ip,
            protocol: params.protocol,
            port: params.port,
            rounds: params.rounds,
            max_ttl: params.max_ttl,
            multipath: params.multipath,
            cancel: cancel.clone(),
            on_round: None,
            hold: None,
        })
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let mut hops = observation.hops;
    asn.enrich(&mut hops).await;
    let mut names = HashMap::new();
    asn.enrich_hostnames(&mut hops, &mut names).await;
    print!(
        "{}",
        render(&args.host, ip, &hops, observation.dest_reached)
    );
    finish(observation.dest_reached)
}

/// The command's result once the table is out.
fn finish(dest_reached: bool) -> Result<()> {
    if dest_reached {
        Ok(())
    } else {
        Err(DestinationUnreached.into())
    }
}

fn proto_value(p: Proto) -> i32 {
    match p {
        Proto::Icmp => mtr_proto::Protocol::Icmp as i32,
        Proto::Udp => mtr_proto::Protocol::Udp as i32,
        Proto::Tcp => mtr_proto::Protocol::Tcp as i32,
    }
}

fn multipath_value(m: Multipath) -> i32 {
    match m {
        Multipath::Classic => mtr_proto::MultipathStrategy::Classic as i32,
        Multipath::Paris => mtr_proto::MultipathStrategy::Paris as i32,
        Multipath::Dublin => mtr_proto::MultipathStrategy::Dublin as i32,
    }
}

fn ms(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_string(), |v| format!("{v:.1}"))
}

fn label(ip: IpAddr, hostname: Option<&str>, asn: Option<u32>) -> String {
    let name = hostname.map_or_else(|| ip.to_string(), |h| format!("{h} ({ip})"));
    match asn {
        Some(a) => format!("AS{a} {name}"),
        None => name,
    }
}

/// Formats hops as an mtr-style report.
pub fn render(host: &str, ip: IpAddr, hops: &[HopObservation], dest_reached: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "Start: {host} ({ip})");
    let _ = writeln!(
        out,
        "{:>3}  {:<52} {:>6} {:>4} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "#", "Host", "Loss%", "Snt", "Last", "Avg", "Best", "Wrst", "StDev"
    );
    for hop in hops {
        let first = hop.addrs.first();
        let host_col = first.map_or_else(
            || "???".to_string(),
            |a| label(a.ip, a.hostname.as_deref(), a.asn),
        );
        let _ = writeln!(
            out,
            "{:>3}. {:<52} {:>5.1}% {:>4} {:>7} {:>7} {:>7} {:>7} {:>7}",
            hop.ttl,
            host_col,
            hop.loss_pct(),
            hop.sent,
            ms(hop.last_ms),
            ms(hop.avg_ms),
            ms(hop.best_ms),
            ms(hop.worst_ms),
            ms(hop.stdev_ms)
        );
        for extra in hop.addrs.iter().skip(1) {
            let _ = writeln!(
                out,
                "     {}",
                label(extra.ip, extra.hostname.as_deref(), extra.asn)
            );
        }
    }
    if !dest_reached {
        let _ = writeln!(out, "(destination did not reply)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mtr_core::AddrObservation;

    #[test]
    fn renders_a_table() {
        let hops = vec![
            HopObservation {
                ttl: 1,
                addrs: vec![AddrObservation {
                    ip: "192.0.2.1".parse().expect("ip"),
                    replies: 3,
                    asn: Some(64500),
                    hostname: Some("gw.example".to_string()),
                }],
                sent: 3,
                recv: 3,
                last_ms: Some(1.0),
                best_ms: Some(0.5),
                avg_ms: Some(1.2),
                worst_ms: Some(2.0),
                stdev_ms: Some(0.3),
            },
            HopObservation {
                ttl: 2,
                addrs: vec![],
                sent: 3,
                recv: 0,
                last_ms: None,
                best_ms: None,
                avg_ms: None,
                worst_ms: None,
                stdev_ms: None,
            },
        ];
        let text = render(
            "example.org",
            "198.51.100.7".parse().expect("ip"),
            &hops,
            false,
        );
        assert!(text.contains("AS64500 gw.example (192.0.2.1)"), "{text}");
        assert!(text.contains("???"));
        assert!(text.contains("100.0%"));
        assert!(text.contains("destination did not reply"));
    }

    #[test]
    fn unreached_destination_is_an_error() {
        assert!(finish(true).is_ok());
        let err = finish(false).expect_err("unreached must fail");
        assert!(err.downcast_ref::<DestinationUnreached>().is_some());
    }

    #[test]
    fn multipath_only_applies_to_udp() {
        let (m, note) = effective_multipath(Proto::Icmp, None);
        assert!(matches!(m, Multipath::Paris) && note.is_none());
        let (_, note) = effective_multipath(Proto::Icmp, Some(Multipath::Dublin));
        assert!(note.expect("note").contains("no effect on ICMP"));
        let (_, note) = effective_multipath(Proto::Tcp, Some(Multipath::Classic));
        assert!(note.is_some());
        let (m, note) = effective_multipath(Proto::Udp, Some(Multipath::Dublin));
        assert!(matches!(m, Multipath::Dublin) && note.is_none());
    }
}
