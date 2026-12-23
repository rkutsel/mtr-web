//! Trusted reverse proxies (`MTR_TRUSTED_PROXIES`): the only peers whose
//! `X-Forwarded-For` / `X-Forwarded-Proto` headers are believed.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

/// One trusted network: an address and a prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (ip, prefix) = match s.split_once('/') {
            Some((ip, p)) => (ip, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = ip
            .parse()
            .map_err(|_| format!("invalid proxy address {s:?}"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("invalid prefix length in {s:?}"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, normalise(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                masked(u32::from(net).into(), u32::from(ip).into(), self.prefix, 32)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                masked(u128::from(net), u128::from(ip), self.prefix, 128)
            }
            _ => false,
        }
    }
}

/// Whether the first `prefix` of `bits` bits of `a` and `b` agree.
fn masked(a: u128, b: u128, prefix: u8, bits: u32) -> bool {
    let prefix = u32::from(prefix);
    if prefix == 0 {
        return true;
    }
    let shift = bits - prefix;
    (a >> shift) == (b >> shift)
}

/// Maps IPv4-mapped IPv6 addresses (`::ffff:1.2.3.4`) to IPv4.
fn normalise(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// An `X-Forwarded-For` entry: an address, which some proxies write with the
/// client port (`192.0.2.1:4711`, `[2001:db8::1]:4711`).
fn parse_forwarded(entry: &str) -> Option<IpAddr> {
    entry
        .parse::<IpAddr>()
        .or_else(|_| entry.parse::<SocketAddr>().map(|a| a.ip()))
        .ok()
}

/// The set of trusted proxies. Empty by default: nothing is trusted.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies(Vec<Net>);

impl TrustedProxies {
    /// Parses IPs and CIDRs (`10.0.0.0/8`, `::1`, `fd00::/8`).
    ///
    /// # Errors
    /// The first entry that is neither an IP nor a CIDR.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self, String> {
        entries
            .iter()
            .map(AsRef::as_ref)
            .filter(|e| !e.trim().is_empty())
            .map(Net::parse)
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    /// Whether `ip` is a trusted proxy.
    pub fn contains(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|n| n.contains(ip))
    }

    /// The client address: the TCP peer, unless the peer is a trusted proxy,
    /// in which case the right-most `X-Forwarded-For` entry that is not
    /// itself a trusted proxy. Everything left of an unreadable entry could
    /// have been written by the client, so the search stops there.
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        if !self.contains(peer) {
            return peer;
        }
        let mut client = peer;
        for value in headers.get_all("x-forwarded-for").iter().rev() {
            let Ok(value) = value.to_str() else {
                return client;
            };
            for entry in value.rsplit(',').map(str::trim).filter(|e| !e.is_empty()) {
                let Some(ip) = parse_forwarded(entry) else {
                    return client;
                };
                client = ip;
                if !self.contains(ip) {
                    return client;
                }
            }
        }
        client
    }

    /// Whether the original request used HTTPS: `X-Forwarded-Proto: https`
    /// set by a trusted proxy. Untrusted peers can never claim it.
    pub fn forwarded_https(&self, peer: IpAddr, headers: &HeaderMap) -> bool {
        if !self.contains(peer) {
            return false;
        }
        headers
            .get_all("x-forwarded-proto")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .next_back()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("ip")
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, v.parse().expect("header value"));
        }
        h
    }

    #[test]
    fn parses_ips_and_cidrs() {
        let t =
            TrustedProxies::parse(&["10.0.0.0/8", " 192.168.1.5 ", "fd00::/8", ""]).expect("ok");
        assert!(t.contains(ip("10.9.8.7")));
        assert!(t.contains(ip("192.168.1.5")));
        assert!(!t.contains(ip("192.168.1.6")));
        assert!(t.contains(ip("fd12::1")));
        assert!(t.contains(ip("::ffff:10.1.1.1")));
        assert!(!t.contains(ip("11.0.0.1")));
        assert!(TrustedProxies::parse(&["nope"]).is_err());
        assert!(TrustedProxies::parse(&["10.0.0.0/33"]).is_err());
        assert!(
            TrustedProxies::parse(&["0.0.0.0/0"])
                .expect("ok")
                .contains(ip("1.2.3.4"))
        );
    }

    #[test]
    fn untrusted_peers_cannot_forward() {
        let t = TrustedProxies::parse(&["10.0.0.1"]).expect("ok");
        let h = headers(&[
            ("x-forwarded-for", "1.1.1.1"),
            ("x-forwarded-proto", "https"),
        ]);
        assert_eq!(t.client_ip(ip("203.0.113.9"), &h), ip("203.0.113.9"));
        assert!(!t.forwarded_https(ip("203.0.113.9"), &h));
        assert!(TrustedProxies::default().client_ip(ip("10.0.0.1"), &h) == ip("10.0.0.1"));
    }

    #[test]
    fn trusted_peers_use_the_rightmost_untrusted_entry() {
        let t = TrustedProxies::parse(&["10.0.0.0/8"]).expect("ok");
        let h = headers(&[("x-forwarded-for", "9.9.9.9, 198.51.100.7, 10.0.0.2")]);
        assert_eq!(t.client_ip(ip("10.0.0.1"), &h), ip("198.51.100.7"));
        let spoof = headers(&[
            ("x-forwarded-for", "6.6.6.6"),
            ("x-forwarded-for", "198.51.100.7"),
        ]);
        assert_eq!(t.client_ip(ip("10.0.0.1"), &spoof), ip("198.51.100.7"));
        assert_eq!(
            t.client_ip(ip("10.0.0.1"), &HeaderMap::new()),
            ip("10.0.0.1")
        );
        let h = headers(&[("x-forwarded-proto", "https")]);
        assert!(t.forwarded_https(ip("10.0.0.1"), &h));
        let h = headers(&[("x-forwarded-proto", "http")]);
        assert!(!t.forwarded_https(ip("10.0.0.1"), &h));
    }

    #[test]
    fn spoofed_entries_left_of_an_unusual_one_are_not_used() {
        let t = TrustedProxies::parse(&["10.0.0.0/8"]).expect("ok");
        let client = |v: &str| t.client_ip(ip("10.0.0.1"), &headers(&[("x-forwarded-for", v)]));
        assert_eq!(client("9.9.9.9, 198.51.100.7:4711"), ip("198.51.100.7"));
        assert_eq!(client("9.9.9.9, [fd00::1]:4711"), ip("fd00::1"));
        assert_eq!(client("9.9.9.9, unknown"), ip("10.0.0.1"));
        assert_eq!(client("9.9.9.9, unknown, 10.0.0.2"), ip("10.0.0.2"));
        assert_eq!(client("10.0.0.3, 10.0.0.2"), ip("10.0.0.3"));
    }
}
