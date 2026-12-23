//! Host resolution shared by scheduled and ad-hoc traces.

use std::net::IpAddr;
use std::time::Duration;

use mtr_core::safety::{SafetyPolicy, check_ip};

use crate::config::Family;

/// Upper bound for a DNS lookup of a target host.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Resolves `host` honouring the address family, then applies the safety
/// policy to the chosen address.
///
/// With [`Family::Any`] IPv4 is preferred and IPv6 is the fallback.
///
/// # Errors
/// Returns a human-readable reason (DNS failure, no address of the requested
/// family, or a destination the safety policy forbids).
pub async fn resolve_host(
    host: &str,
    family: Family,
    policy: &SafetyPolicy,
) -> Result<IpAddr, String> {
    let candidates: Vec<IpAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => {
            match tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, 0))).await {
                Ok(Ok(addrs)) => addrs.map(|a| a.ip()).collect(),
                Ok(Err(e)) => return Err(format!("cannot resolve {host}: {e}")),
                Err(_) => return Err(format!("resolving {host} timed out")),
            }
        }
    };
    let ip = pick(&candidates, family)
        .ok_or_else(|| format!("{host} has no {} address", family_name(family)))?;
    check_ip(ip, policy).map_err(|e| e.to_string())?;
    Ok(ip)
}

fn family_name(f: Family) -> &'static str {
    match f {
        Family::Any => "usable",
        Family::Ipv4 => "IPv4",
        Family::Ipv6 => "IPv6",
    }
}

/// Picks the address to probe among `candidates`.
fn pick(candidates: &[IpAddr], family: Family) -> Option<IpAddr> {
    let v4 = candidates.iter().copied().find(IpAddr::is_ipv4);
    let v6 = candidates.iter().copied().find(IpAddr::is_ipv6);
    match family {
        Family::Any => v4.or(v6),
        Family::Ipv4 => v4,
        Family::Ipv6 => v6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("ip")
    }

    #[test]
    fn family_selection() {
        let c = [ip("2001:db8::1"), ip("192.0.2.1")];
        assert_eq!(pick(&c, Family::Any), Some(ip("192.0.2.1")));
        assert_eq!(pick(&c, Family::Ipv6), Some(ip("2001:db8::1")));
        assert_eq!(pick(&c[..1], Family::Ipv4), None);
        assert_eq!(pick(&c[..1], Family::Any), Some(ip("2001:db8::1")));
    }

    #[tokio::test]
    async fn literals_are_checked_against_policy() {
        let strict = SafetyPolicy {
            allow_private: false,
        };
        let lab = SafetyPolicy {
            allow_private: true,
        };
        assert!(
            resolve_host("10.1.2.3", Family::Any, &strict)
                .await
                .is_err()
        );
        assert_eq!(
            resolve_host("10.1.2.3", Family::Any, &lab).await,
            Ok(ip("10.1.2.3"))
        );
        assert!(
            resolve_host("1.1.1.1", Family::Ipv6, &strict)
                .await
                .is_err()
        );
        assert_eq!(
            resolve_host("1.1.1.1", Family::Ipv4, &strict).await,
            Ok(ip("1.1.1.1"))
        );
    }
}
