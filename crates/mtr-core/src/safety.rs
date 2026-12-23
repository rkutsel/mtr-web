//! What an agent is allowed to probe. Enforced on the server when targets are
//! saved and again on the agent before every probe (defence in depth): a
//! compromised server or a malicious user must not be able to turn agents into
//! a scanner of internal networks or a packet cannon.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::{Ipv4Net, Ipv6Net};
use thiserror::Error;

/// Hard limits shared by server and agent.
pub mod limits {
    pub const MIN_INTERVAL_S: u32 = 10;
    /// Upper bound for a schedule interval (24 h). Not part of the wire
    /// contract; the UI validation uses the same value.
    pub const MAX_INTERVAL_S: u32 = 86_400;
    pub const MIN_ROUNDS: u32 = 1;
    pub const MAX_ROUNDS: u32 = 100;
    pub const MIN_TTL: u32 = 1;
    pub const MAX_TTL: u32 = 64;
    pub const MAX_TARGETS_PER_AGENT: usize = 500;
    pub const MAX_ADHOC_CONCURRENT_PER_AGENT: usize = 2;
    pub const MAX_QUERY_LIMIT: u32 = 500;
    pub const MAX_HOST_LEN: usize = 253;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafetyPolicy {
    /// Allow private, loopback, link-local, CGNAT and ULA destinations (lab use).
    /// Multicast, broadcast, unspecified and reserved space are never allowed.
    pub allow_private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TargetError {
    #[error("destination {ip} is not allowed: {reason}")]
    Disallowed { ip: IpAddr, reason: &'static str },
    #[error("invalid host: {0}")]
    InvalidHost(String),
    #[error("invalid parameter: {0}")]
    InvalidParam(String),
}

/// Checks a resolved destination address against the policy.
///
/// Always rejected: unspecified (0.0.0.0, ::), 0.0.0.0/8, multicast
/// (224.0.0.0/4, ff00::/8), limited broadcast 255.255.255.255, reserved
/// 240.0.0.0/4, documentation (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24,
/// 2001:db8::/32), benchmarking 198.18.0.0/15, IETF protocol assignments
/// 192.0.0.0/24 and 2001::/23 (includes Teredo 2001::/32), deprecated 6to4
/// relay anycast 192.88.99.0/24, discard-only 100::/64 and 3fff::/20.
/// Rejected unless `allow_private`: loopback (127.0.0.0/8, ::1), RFC 1918,
/// CGNAT 100.64.0.0/10, link-local (169.254.0.0/16, fe80::/10), ULA fc00::/7
/// (and the deprecated site-local fec0::/10).
/// Other space inside the IANA-reserved ::/8 is rejected as well.
/// IPv4-mapped (::ffff:a.b.c.d), NAT64 (64:ff9b::a.b.c.d) and 6to4
/// (2002:aabb:ccdd::/48) addresses are judged by the embedded IPv4 address,
/// because a host with a matching tunnel route would send the packets there.
pub fn check_ip(ip: IpAddr, policy: &SafetyPolicy) -> Result<(), TargetError> {
    let class = match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    };
    match class {
        Class::Public => Ok(()),
        Class::Private(_) if policy.allow_private => Ok(()),
        Class::Private(reason) | Class::Never(reason) => {
            Err(TargetError::Disallowed { ip, reason })
        }
    }
}

/// How an address is treated by the policy.
#[derive(Debug, Clone, Copy)]
enum Class {
    Public,
    /// Allowed only with `allow_private`.
    Private(&'static str),
    /// Never allowed.
    Never(&'static str),
}

const fn v4net(a: u8, b: u8, c: u8, d: u8, prefix: u8) -> Ipv4Net {
    Ipv4Net::new_assert(Ipv4Addr::new(a, b, c, d), prefix)
}

const fn v6net(first: u16, second: u16, prefix: u8) -> Ipv6Net {
    Ipv6Net::new_assert(Ipv6Addr::new(first, second, 0, 0, 0, 0, 0, 0), prefix)
}

/// IPv4 ranges, most specific first; the first match wins.
const V4_RANGES: &[(Ipv4Net, Class)] = &[
    (
        v4net(255, 255, 255, 255, 32),
        Class::Never("limited broadcast address"),
    ),
    (
        v4net(0, 0, 0, 0, 8),
        Class::Never("this-network address (0.0.0.0/8)"),
    ),
    (v4net(224, 0, 0, 0, 4), Class::Never("multicast address")),
    (
        v4net(240, 0, 0, 0, 4),
        Class::Never("reserved address space (240.0.0.0/4)"),
    ),
    (v4net(192, 0, 2, 0, 24), Class::Never("documentation range")),
    (
        v4net(198, 51, 100, 0, 24),
        Class::Never("documentation range"),
    ),
    (
        v4net(203, 0, 113, 0, 24),
        Class::Never("documentation range"),
    ),
    (
        v4net(198, 18, 0, 0, 15),
        Class::Never("benchmarking range (198.18.0.0/15)"),
    ),
    (
        v4net(192, 0, 0, 0, 24),
        Class::Never("IETF protocol assignments (192.0.0.0/24)"),
    ),
    (
        v4net(192, 88, 99, 0, 24),
        Class::Never("deprecated 6to4 relay anycast (192.88.99.0/24)"),
    ),
    (v4net(127, 0, 0, 0, 8), Class::Private("loopback address")),
    (
        v4net(10, 0, 0, 0, 8),
        Class::Private("private network (RFC 1918)"),
    ),
    (
        v4net(172, 16, 0, 0, 12),
        Class::Private("private network (RFC 1918)"),
    ),
    (
        v4net(192, 168, 0, 0, 16),
        Class::Private("private network (RFC 1918)"),
    ),
    (
        v4net(100, 64, 0, 0, 10),
        Class::Private("carrier-grade NAT range (100.64.0.0/10)"),
    ),
    (
        v4net(169, 254, 0, 0, 16),
        Class::Private("link-local address"),
    ),
];

/// IPv6 ranges (after embedded IPv4 handling); the first match wins.
const V6_RANGES: &[(Ipv6Net, Class)] = &[
    (
        v6net(0, 0, 8),
        Class::Never("reserved address space (::/8)"),
    ),
    (v6net(0xff00, 0, 8), Class::Never("multicast address")),
    (
        v6net(0x0100, 0, 64),
        Class::Never("discard-only range (100::/64)"),
    ),
    (
        v6net(0x2001, 0, 23),
        Class::Never("IETF protocol assignments (2001::/23, includes Teredo)"),
    ),
    (
        v6net(0x3fff, 0, 20),
        Class::Never("documentation range (3fff::/20)"),
    ),
    (
        v6net(0x2001, 0x0db8, 32),
        Class::Never("documentation range"),
    ),
    (v6net(0xfe80, 0, 10), Class::Private("link-local address")),
    (v6net(0xfc00, 0, 7), Class::Private("unique local address")),
    (v6net(0xfec0, 0, 10), Class::Private("site-local address")),
];

fn classify_v4(ip: Ipv4Addr) -> Class {
    if ip.is_unspecified() {
        return Class::Never("unspecified address");
    }
    V4_RANGES
        .iter()
        .find(|(net, _)| net.contains(&ip))
        .map_or(Class::Public, |&(_, class)| class)
}

fn classify_v6(ip: Ipv6Addr) -> Class {
    if let Some(v4) = embedded_v4(ip) {
        return classify_v4(v4);
    }
    if ip.is_unspecified() {
        return Class::Never("unspecified address");
    }
    if ip.is_loopback() {
        return Class::Private("loopback address");
    }
    V6_RANGES
        .iter()
        .find(|(net, _)| net.contains(&ip))
        .map_or(Class::Public, |&(_, class)| class)
}

/// The IPv4 address embedded in an IPv4-mapped (`::ffff:0:0/96`), NAT64
/// well-known-prefix (`64:ff9b::/96`) or 6to4 (`2002::/16`) address.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let seg = ip.segments();
    let mapped = seg[..5] == [0, 0, 0, 0, 0] && seg[5] == 0xffff;
    let nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0];
    let word = |hi: u16, lo: u16| {
        let [a, b] = hi.to_be_bytes();
        let [c, d] = lo.to_be_bytes();
        Ipv4Addr::new(a, b, c, d)
    };
    if mapped || nat64 {
        Some(word(seg[6], seg[7]))
    } else if seg[0] == 0x2002 {
        Some(word(seg[1], seg[2]))
    } else {
        None
    }
}

/// Syntactic check only (no DNS): an IPv4/IPv6 literal, or an RFC 1123
/// hostname (labels 1..=63 chars of [A-Za-z0-9-], not starting or ending with
/// '-', total <= 253, at least one dot unless it is "localhost"). A single
/// trailing dot (fully qualified form) is accepted. IP literals are also run
/// through [`check_ip`], and `localhost` / `*.localhost` count as loopback
/// destinations, so they need `allow_private`.
///
/// Additionally, a hostname whose last label is all digits or looks like a
/// hex number (`0x..`) is rejected: no such top-level domain exists, and some
/// resolvers would read `127.1` or `0x7f.1` as an IPv4 literal.
pub fn validate_host(host: &str, policy: &SafetyPolicy) -> Result<(), TargetError> {
    let invalid = |msg: &str| TargetError::InvalidHost(format!("{msg}: {}", display_host(host)));
    if host.is_empty() {
        return Err(TargetError::InvalidHost("host is empty".into()));
    }
    if host.len() > limits::MAX_HOST_LEN {
        return Err(TargetError::InvalidHost(format!(
            "host is longer than {} characters",
            limits::MAX_HOST_LEN
        )));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return check_ip(ip, policy);
    }
    if !host.is_ascii() {
        return Err(invalid("non-ASCII characters"));
    }
    // One trailing dot marks a fully qualified name; the checks below see the
    // name without it.
    let name = host.strip_suffix('.').unwrap_or(host);
    if name
        .rsplit('.')
        .next()
        .is_some_and(|last| last.eq_ignore_ascii_case("localhost"))
    {
        // Resolvers map these to loopback, which the agent would refuse later.
        return check_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), policy);
    }
    if !name.contains('.') {
        return Err(invalid("hostname needs at least one dot"));
    }
    for label in name.split('.') {
        if label.is_empty() {
            return Err(invalid("empty label"));
        }
        if label.len() > MAX_LABEL_LEN {
            return Err(invalid("label longer than 63 characters"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(invalid("label starts or ends with '-'"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(invalid("illegal character"));
        }
    }
    let tld = name.rsplit('.').next().unwrap_or_default();
    if tld.bytes().all(|b| b.is_ascii_digit()) || is_hex_literal(tld) {
        return Err(invalid("numeric top-level label"));
    }
    Ok(())
}

const MAX_LABEL_LEN: usize = 63;

fn is_hex_literal(label: &str) -> bool {
    label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
        .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Host text for error messages: bounded and free of control characters.
fn display_host(host: &str) -> String {
    host.chars()
        .take(64)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Range checks for schedule/probe parameters, using [`limits`].
/// `interval_s` is `None` for ad-hoc runs.
pub fn validate_params(
    interval_s: Option<u32>,
    rounds: u32,
    max_ttl: u32,
) -> Result<(), TargetError> {
    if let Some(i) = interval_s {
        check_range(
            "interval_s",
            i,
            limits::MIN_INTERVAL_S,
            limits::MAX_INTERVAL_S,
        )?;
    }
    check_range("rounds", rounds, limits::MIN_ROUNDS, limits::MAX_ROUNDS)?;
    check_range("max_ttl", max_ttl, limits::MIN_TTL, limits::MAX_TTL)
}

fn check_range(name: &str, value: u32, min: u32, max: u32) -> Result<(), TargetError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(TargetError::InvalidParam(format!(
            "{name} must be between {min} and {max}, got {value}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strict() -> SafetyPolicy {
        SafetyPolicy {
            allow_private: false,
        }
    }

    fn lab() -> SafetyPolicy {
        SafetyPolicy {
            allow_private: true,
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn assert_public(s: &str) {
        assert!(check_ip(ip(s), &strict()).is_ok(), "{s} strict");
        assert!(check_ip(ip(s), &lab()).is_ok(), "{s} lab");
    }

    fn assert_private(s: &str) {
        assert!(
            matches!(
                check_ip(ip(s), &strict()),
                Err(TargetError::Disallowed { .. })
            ),
            "{s} strict"
        );
        assert!(check_ip(ip(s), &lab()).is_ok(), "{s} lab");
    }

    fn assert_never(s: &str) {
        for p in [strict(), lab()] {
            assert!(
                matches!(check_ip(ip(s), &p), Err(TargetError::Disallowed { .. })),
                "{s} {p:?}"
            );
        }
    }

    #[test]
    fn public_addresses_are_allowed() {
        for s in [
            "1.1.1.1",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "126.255.255.255",
            "128.0.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.255",
            "192.0.3.0",
            "192.167.255.255",
            "192.169.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.255",
            "198.51.101.0",
            "203.0.112.255",
            "203.0.114.0",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2001:db7::1",
            "2001:db9::1",
            "2a00::1",
            "2001:200::1",
            "2001:4860::1",
            "3ffe::1",
            "4000::1",
            "100:0:0:1::1",
            "192.88.98.255",
            "192.88.100.0",
            "2002:0808:0808::1",
        ] {
            assert_public(s);
        }
    }

    #[test]
    fn private_ranges_need_allow_private() {
        for s in [
            "127.0.0.1",
            "127.255.255.255",
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "169.254.0.1",
            "169.254.169.254",
            "::1",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fd12:3456::1",
            "fdff::1",
            "fec0::1",
        ] {
            assert_private(s);
        }
    }

    #[test]
    fn never_allowed_ranges() {
        for s in [
            "0.0.0.0",
            "0.0.0.1",
            "0.255.255.255",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.0",
            "250.1.1.1",
            "255.255.255.254",
            "255.255.255.255",
            "192.0.2.0",
            "192.0.2.255",
            "198.51.100.7",
            "203.0.113.200",
            "198.18.0.0",
            "198.19.255.255",
            "::",
            "ff02::1",
            "ff00::",
            "ffff::1",
            "2001:db8::",
            "2001:db8:ffff::1",
            "::1.2.3.4",
            "::7f00:1",
            "192.0.0.0",
            "192.0.0.8",
            "192.0.0.170",
            "192.0.0.255",
            "192.88.99.0",
            "192.88.99.1",
            "100::",
            "100::1",
            "100:0:0:0:ffff::1",
            "2001::1",
            "2001:1::1",
            "2001:1ff:ffff::1",
            "3fff::1",
            "3fff:fff:ffff::1",
        ] {
            assert_never(s);
        }
    }

    #[test]
    fn six_to_four_uses_embedded_address() {
        assert_public("2002:0808:0808::1");
        assert_private("2002:0a00:0001::1");
        assert_private("2002:7f00:0001::1");
        assert_private("2002:a9fe:a9fe::1");
        assert_never("2002:0000:0000::1");
        assert_never("2002:c000:0201::1");
        assert_never("2002:ffff:ffff::1");
    }

    #[test]
    fn teredo_is_rejected() {
        assert_never("2001:0:4136:e378:8000:63bf:3fff:fdd2");
        assert_never("2001:0:0a00:0001::1");
    }

    #[test]
    fn ipv4_mapped_uses_embedded_address() {
        assert_public("::ffff:8.8.8.8");
        assert_private("::ffff:10.0.0.1");
        assert_private("::ffff:127.0.0.1");
        assert_private("::ffff:169.254.169.254");
        assert_never("::ffff:0.0.0.0");
        assert_never("::ffff:255.255.255.255");
        assert_never("::ffff:224.0.0.1");
        assert_never("::ffff:192.0.2.1");
    }

    #[test]
    fn nat64_uses_embedded_address() {
        assert_public("64:ff9b::8.8.8.8");
        assert_private("64:ff9b::10.1.2.3");
        assert_private("64:ff9b::7f00:1");
        assert_never("64:ff9b::c000:201");
        assert_never("64:ff9b::0.0.0.0");
        // outside the /96 well-known prefix: still inside reserved ::/8
        assert_never("64:ff9b:1::1");
        assert_never("64:ff9a::1");
    }

    #[test]
    fn error_names_the_address() {
        match check_ip(ip("10.1.2.3"), &strict()) {
            Err(TargetError::Disallowed { ip: got, reason }) => {
                assert_eq!(got, ip("10.1.2.3"));
                assert!(!reason.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        let msg = check_ip(ip("::ffff:10.1.2.3"), &strict())
            .unwrap_err()
            .to_string();
        assert!(msg.contains("not allowed"), "{msg}");
    }

    #[test]
    fn default_policy_is_strict() {
        assert!(check_ip(ip("10.0.0.1"), &SafetyPolicy::default()).is_err());
    }

    #[test]
    fn host_accepts_valid_names() {
        for h in [
            "example.com",
            "a.b",
            "EXAMPLE.com",
            "sub-domain.example.org",
            "xn--bcher-kva.example",
            "a-b.c-d.e",
            "1host.example.com",
            "example.com.",
            "a.b.",
            "8.8.8.8",
            "2606:4700:4700::1111",
        ] {
            assert!(validate_host(h, &strict()).is_ok(), "{h}");
        }
    }

    #[test]
    fn localhost_names_need_allow_private() {
        for h in [
            "localhost",
            "LocalHost",
            "localhost.",
            "foo.localhost",
            "a.b.LOCALHOST",
            "foo.localhost.",
        ] {
            assert!(
                matches!(
                    validate_host(h, &strict()),
                    Err(TargetError::Disallowed { .. })
                ),
                "{h}"
            );
            assert!(validate_host(h, &lab()).is_ok(), "{h}");
        }
        // Only the last label counts.
        assert!(validate_host("localhost.example.com", &strict()).is_ok());
        assert!(validate_host("mylocalhost", &strict()).is_err());
    }

    #[test]
    fn host_checks_ip_literals_against_policy() {
        assert!(validate_host("10.0.0.1", &strict()).is_err());
        assert!(validate_host("10.0.0.1", &lab()).is_ok());
        assert!(validate_host("::1", &strict()).is_err());
        assert!(validate_host("::1", &lab()).is_ok());
        assert!(validate_host("0.0.0.0", &lab()).is_err());
        assert!(validate_host("::ffff:10.0.0.1", &strict()).is_err());
        assert!(matches!(
            validate_host("169.254.169.254", &strict()),
            Err(TargetError::Disallowed { .. })
        ));
    }

    #[test]
    fn host_rejects_malformed_names() {
        let long_label = format!("{}.com", "a".repeat(64));
        let long_host = format!("{}.com", vec!["a".repeat(60); 5].join("."));
        for h in [
            "",
            "nodots",
            ".example.com",
            "example.com..",
            ".",
            "exa..mple.com",
            "-a.example.com",
            "a-.example.com",
            "a_b.example.com",
            "exa mple.com",
            "example.com/path",
            "user@example.com",
            "example.com:80",
            "http://example.com",
            "bücher.example",
            "例え.jp",
            "a\nb.example",
            "a\0b.example",
            " example.com",
            "[::1]",
            "fe80::1%eth0",
            "1.2.3",
            "127.1",
            "1.2.3.4.5",
            "0x7f.1",
            "0x7f.0x0.0x0.0x1",
            "1.2.3.4.",
            "10.0.0.1:80",
            &long_label,
            &long_host,
        ] {
            assert!(
                matches!(validate_host(h, &lab()), Err(TargetError::InvalidHost(_))),
                "{h:?}"
            );
        }
    }

    #[test]
    fn host_length_boundaries() {
        let label63 = "a".repeat(63);
        assert!(validate_host(&format!("{label63}.com"), &strict()).is_ok());
        assert!(validate_host(&format!("{}.com", "a".repeat(64)), &strict()).is_err());
        // exactly 253 characters
        let host253 = format!("{0}.{0}.{0}.{1}", "a".repeat(63), "b".repeat(61));
        assert_eq!(host253.len(), 253);
        assert!(validate_host(&host253, &strict()).is_ok());
        let host254 = format!("{host253}c");
        assert_eq!(host254.len(), 254);
        assert!(validate_host(&host254, &strict()).is_err());
    }

    #[test]
    fn host_error_message_is_bounded_and_sanitised() {
        let evil = format!("\u{1b}[31m{}\n", "x".repeat(1000));
        let TargetError::InvalidHost(msg) = validate_host(&evil, &strict()).unwrap_err() else {
            panic!("wrong variant");
        };
        assert!(msg.len() < 200, "{}", msg.len());
        assert!(!msg.chars().any(char::is_control));
    }

    #[test]
    fn params_boundaries() {
        assert!(validate_params(Some(10), 1, 1).is_ok());
        assert!(validate_params(Some(86_400), 100, 64).is_ok());
        assert!(validate_params(None, 1, 1).is_ok());
        assert!(validate_params(None, 100, 64).is_ok());
        for (i, r, t) in [
            (Some(9), 10, 30),
            (Some(0), 10, 30),
            (Some(86_401), 10, 30),
            (Some(u32::MAX), 10, 30),
            (None, 0, 30),
            (Some(60), 101, 30),
            (None, u32::MAX, 30),
            (None, 10, 0),
            (None, 10, 65),
            (Some(60), 10, u32::MAX),
        ] {
            assert!(
                matches!(validate_params(i, r, t), Err(TargetError::InvalidParam(_))),
                "{i:?} {r} {t}"
            );
        }
    }

    #[test]
    fn params_error_names_the_field() {
        let msg = |r: Result<(), TargetError>| r.unwrap_err().to_string();
        assert!(msg(validate_params(Some(1), 5, 5)).contains("interval_s"));
        assert!(msg(validate_params(None, 0, 5)).contains("rounds"));
        assert!(msg(validate_params(None, 5, 99)).contains("max_ttl"));
    }

    #[test]
    fn adhoc_ignores_interval() {
        assert!(validate_params(None, 5, 5).is_ok());
    }
}
