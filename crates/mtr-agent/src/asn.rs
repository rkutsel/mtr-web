//! ASN enrichment (Team Cymru DNS origin lookups) and reverse DNS.
//!
//! Lookups never fail a run: any error leaves the ASN unset. Definitive
//! answers (including "not announced") are cached in SQLite; transient
//! failures are not.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RData;
use mtr_core::HopObservation;
use mtr_core::safety::{SafetyPolicy, check_ip};
use tokio::sync::OnceCell;

use crate::config::now_ms;
use crate::store::{Store, asn_cache};

/// Maximum number of concurrent DNS queries per enrichment pass.
const CONCURRENCY: usize = 8;

/// Lazily constructed system DNS resolver.
#[derive(Default)]
pub struct Dns {
    resolver: OnceCell<Option<TokioResolver>>,
}

impl Dns {
    async fn get(&self) -> Option<&TokioResolver> {
        self.resolver
            .get_or_init(|| async {
                let built = TokioResolver::builder_tokio().and_then(|mut b| {
                    let opts = b.options_mut();
                    opts.timeout = Duration::from_secs(3);
                    opts.attempts = 2;
                    b.build()
                });
                match built {
                    Ok(r) => Some(r),
                    Err(e) => {
                        tracing::warn!(error = %e, "cannot initialise DNS resolver");
                        None
                    }
                }
            })
            .await
            .as_ref()
    }
}

/// Outcome of one origin lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// The IP is announced by this ASN.
    Found(u32),
    /// Definitively not announced (NXDOMAIN or empty answer).
    NotAnnounced,
    /// Transient failure; do not cache.
    Failed,
}

enum Backend {
    Disabled,
    Dns(Arc<Dns>),
    #[cfg(test)]
    Static(HashMap<IpAddr, u32>),
}

/// Resolves origin ASNs and reverse DNS names.
pub struct AsnResolver {
    store: Option<Store>,
    backend: Backend,
    dns: Arc<Dns>,
}

impl AsnResolver {
    /// Creates a resolver. With `enabled == false` ASN lookups are skipped
    /// (reverse DNS still works for ad-hoc traces).
    pub fn new(store: Option<Store>, enabled: bool) -> Self {
        let dns = Arc::new(Dns::default());
        let backend = if enabled {
            Backend::Dns(Arc::clone(&dns))
        } else {
            Backend::Disabled
        };
        Self {
            store,
            backend,
            dns,
        }
    }

    #[cfg(test)]
    /// A resolver that never looks anything up.
    pub fn disabled() -> Self {
        Self::new(None, false)
    }

    /// Test resolver backed by a fixed table.
    #[cfg(test)]
    pub fn with_static(store: Option<Store>, table: HashMap<IpAddr, u32>) -> Self {
        Self {
            store,
            backend: Backend::Static(table),
            dns: Arc::new(Dns::default()),
        }
    }

    /// Sets `asn` on every address of `hops` that is publicly routable and
    /// resolvable. Never fails.
    pub async fn enrich(&self, hops: &mut [HopObservation]) {
        if matches!(self.backend, Backend::Disabled) {
            return;
        }
        let unique: HashSet<IpAddr> = hops
            .iter()
            .flat_map(|h| h.addrs.iter().map(|a| a.ip))
            .filter(|ip| is_public(*ip))
            .collect();
        if unique.is_empty() {
            return;
        }
        let results: HashMap<IpAddr, Option<u32>> = stream::iter(unique)
            .map(|ip| async move { (ip, self.resolve(ip).await) })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        for addr in hops.iter_mut().flat_map(|h| h.addrs.iter_mut()) {
            if let Some(Some(asn)) = results.get(&addr.ip) {
                addr.asn = Some(*asn);
            }
        }
    }

    /// Cache-aware lookup of a single IP.
    async fn resolve(&self, ip: IpAddr) -> Option<u32> {
        let key = ip.to_string();
        if let Some(store) = &self.store {
            let k = key.clone();
            match store.run(move |c| asn_cache::get(c, &k, now_ms())).await {
                Ok(Some(hit)) => return hit.asn,
                Ok(None) => {}
                Err(e) => tracing::debug!(error = %e, "asn cache read failed"),
            }
        }
        let lookup = self.lookup_uncached(ip).await;
        let (asn, cacheable) = match lookup {
            Lookup::Found(a) => (Some(a), true),
            Lookup::NotAnnounced => (None, true),
            Lookup::Failed => (None, false),
        };
        if cacheable
            && let Some(store) = &self.store
            && let Err(e) = store
                .run(move |c| asn_cache::put(c, &key, asn, None, now_ms()))
                .await
        {
            tracing::debug!(error = %e, "asn cache write failed");
        }
        asn
    }

    async fn lookup_uncached(&self, ip: IpAddr) -> Lookup {
        match &self.backend {
            Backend::Disabled => Lookup::Failed,
            #[cfg(test)]
            Backend::Static(t) => t
                .get(&ip)
                .map_or(Lookup::NotAnnounced, |a| Lookup::Found(*a)),
            Backend::Dns(dns) => cymru_lookup(dns, ip).await,
        }
    }

    /// Reverse DNS for ad-hoc traces. `None` on any failure.
    pub async fn reverse(&self, ip: IpAddr) -> Option<String> {
        let resolver = self.dns.get().await?;
        let lookup = resolver.reverse_lookup(ip).await.ok()?;
        lookup.answers().iter().find_map(|r| match &r.data {
            RData::PTR(ptr) => {
                let name = ptr.0.to_utf8();
                let name = name.trim_end_matches('.');
                (!name.is_empty()).then(|| name.to_string())
            }
            _ => None,
        })
    }

    /// Fills `hostname` of every address in `hops` (ad-hoc only), using
    /// `cache` to avoid repeated lookups within a session.
    pub async fn enrich_hostnames(
        &self,
        hops: &mut [HopObservation],
        cache: &mut HashMap<IpAddr, Option<String>>,
    ) {
        let missing: Vec<IpAddr> = hops
            .iter()
            .flat_map(|h| h.addrs.iter().map(|a| a.ip))
            .filter(|ip| !cache.contains_key(ip))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let found: Vec<(IpAddr, Option<String>)> = stream::iter(missing)
            .map(|ip| async move { (ip, self.reverse(ip).await) })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        cache.extend(found);
        for addr in hops.iter_mut().flat_map(|h| h.addrs.iter_mut()) {
            if let Some(Some(name)) = cache.get(&addr.ip) {
                addr.hostname = Some(name.clone());
            }
        }
    }
}

async fn cymru_lookup(dns: &Dns, ip: IpAddr) -> Lookup {
    let Some(name) = cymru_query_name(ip) else {
        return Lookup::NotAnnounced;
    };
    let Some(resolver) = dns.get().await else {
        return Lookup::Failed;
    };
    match resolver.txt_lookup(name).await {
        Ok(answer) => {
            let parsed = answer.answers().iter().find_map(|r| match &r.data {
                RData::TXT(txt) => {
                    let text: String = txt
                        .txt_data
                        .iter()
                        .map(|part| String::from_utf8_lossy(part).into_owned())
                        .collect();
                    parse_cymru_txt(&text)
                }
                _ => None,
            });
            parsed.map_or(Lookup::NotAnnounced, Lookup::Found)
        }
        Err(e) if e.is_nx_domain() || e.is_no_records_found() => Lookup::NotAnnounced,
        Err(e) => {
            tracing::debug!(%ip, error = %e, "asn lookup failed");
            Lookup::Failed
        }
    }
}

/// True for globally routable addresses (the only ones worth looking up).
pub fn is_public(ip: IpAddr) -> bool {
    check_ip(
        ip,
        &SafetyPolicy {
            allow_private: false,
        },
    )
    .is_ok()
}

/// The Team Cymru origin query name for `ip`, or `None` for IPv4-mapped
/// oddities that cannot be expressed.
pub fn cymru_query_name(ip: IpAddr) -> Option<String> {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            Some(format!(
                "{}.{}.{}.{}.origin.asn.cymru.com.",
                o[3], o[2], o[1], o[0]
            ))
        }
        IpAddr::V6(v6) => {
            let mut nibbles = String::with_capacity(64);
            for byte in v6.octets().iter().rev() {
                nibbles.push(char::from_digit(u32::from(byte & 0x0f), 16)?);
                nibbles.push('.');
                nibbles.push(char::from_digit(u32::from(byte >> 4), 16)?);
                nibbles.push('.');
            }
            Some(format!("{nibbles}origin6.asn.cymru.com."))
        }
    }
}

/// Parses `"13335 | 1.1.1.0/24 | AU | apnic | 2011-08-11"` into the first ASN.
pub fn parse_cymru_txt(txt: &str) -> Option<u32> {
    let first = txt.split('|').next()?;
    first
        .split_whitespace()
        .next()?
        .trim_matches('"')
        .parse::<u32>()
        .ok()
        .filter(|a| *a != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mtr_core::AddrObservation;

    #[test]
    fn query_names() {
        assert_eq!(
            cymru_query_name("1.2.3.4".parse().expect("ip")).as_deref(),
            Some("4.3.2.1.origin.asn.cymru.com.")
        );
        let v6 = cymru_query_name("2001:db8::1".parse().expect("ip")).expect("name");
        assert!(v6.starts_with("1.0.0.0.0.0.0.0."));
        assert!(v6.ends_with("8.b.d.0.1.0.0.2.origin6.asn.cymru.com."));
    }

    #[test]
    fn parses_txt() {
        assert_eq!(
            parse_cymru_txt("13335 | 1.1.1.0/24 | AU | apnic | 2011-08-11"),
            Some(13335)
        );
        assert_eq!(parse_cymru_txt("\"64500 64501 | 10.0.0.0/8\""), Some(64500));
        assert_eq!(parse_cymru_txt("garbage"), None);
        assert_eq!(parse_cymru_txt(""), None);
    }

    #[test]
    fn publicness() {
        assert!(is_public("1.1.1.1".parse().expect("ip")));
        assert!(!is_public("10.0.0.1".parse().expect("ip")));
        assert!(!is_public("127.0.0.1".parse().expect("ip")));
    }

    fn hop(ip: &str) -> HopObservation {
        HopObservation {
            ttl: 1,
            addrs: vec![AddrObservation {
                ip: ip.parse().expect("ip"),
                replies: 1,
                asn: None,
                hostname: None,
            }],
            sent: 1,
            recv: 1,
            last_ms: Some(1.0),
            best_ms: Some(1.0),
            avg_ms: Some(1.0),
            worst_ms: Some(1.0),
            stdev_ms: Some(0.0),
        }
    }

    #[tokio::test]
    async fn enrich_uses_table_cache_and_skips_private() {
        let (_dir, store) = crate::store::testutil::temp_store();
        let table = HashMap::from([("1.1.1.1".parse().expect("ip"), 13335)]);
        let asn = AsnResolver::with_static(Some(store.clone()), table);
        let mut hops = vec![hop("10.0.0.1"), hop("1.1.1.1"), hop("8.8.8.8")];
        asn.enrich(&mut hops).await;
        assert_eq!(hops[0].addrs[0].asn, None);
        assert_eq!(hops[1].addrs[0].asn, Some(13335));
        assert_eq!(hops[2].addrs[0].asn, None);
        // Both definitive answers, including the negative one, are cached.
        let cached = store
            .run(|c| asn_cache::get(c, "8.8.8.8", now_ms()))
            .await
            .expect("get");
        assert_eq!(cached.map(|c| c.asn), Some(None));
        let cached = store
            .run(|c| asn_cache::get(c, "10.0.0.1", now_ms()))
            .await
            .expect("get");
        assert!(cached.is_none());
    }

    #[tokio::test]
    async fn disabled_does_nothing() {
        let asn = AsnResolver::disabled();
        let mut hops = vec![hop("1.1.1.1")];
        asn.enrich(&mut hops).await;
        assert_eq!(hops[0].addrs[0].asn, None);
    }
}
