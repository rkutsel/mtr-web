//! Canonical path form, stable hashing, AS path and noise-tolerant comparison.
//!
//! Rules (the contract both the agent and the server rely on):
//!
//! * A [`Path`] holds, per TTL, the *set* of responding addresses (sorted
//!   ascending, deduplicated). An empty set is a wildcard ("*", no reply).
//! * When the destination was reached, the path ends at the first TTL whose
//!   address set contains the destination IP. When it was not reached,
//!   trailing wildcard hops are trimmed, so the path ends at the last hop that
//!   replied. A path whose destination was not reached is *partial*.
//! * [`Path::hash`] is the first 16 hex chars of SHA-256 over
//!   [`Path::canonical_string`]. Example canonical string:
//!   `"v1|1:10.0.0.1|2:*|3:192.0.2.1,192.0.2.9|R"` (`R` = destination reached,
//!   `P` = partial).
//! * [`Path::as_path`] lists the ASNs of responding hops in TTL order, skipping
//!   unknown (`None`) and private/reserved ASNs (64512..=65534, 4200000000..=4294967294,
//!   0, 23456, 65535), and collapses consecutive duplicates. With several
//!   addresses at one TTL, the ASN of the first address in the set with a known
//!   public ASN is used.
//! * [`hash_as_path`] is the first 16 hex chars of SHA-256 over
//!   `"as1|" + ASNs joined by ","` (so the empty AS path also has a stable hash).
//! * Two paths are [`Path::equivalent`] when, at every TTL both paths cover,
//!   either side is a wildcard or the address sets intersect, AND the lengths
//!   fit: two complete paths have the same length, a partial path is no longer
//!   than a complete one (replies beyond the destination cannot come from that
//!   route), and two partial paths are compared on the common prefix only (a
//!   shorter partial observation is not evidence of a route change).

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::RunObservation;

/// Number of hex characters kept from the SHA-256 digest.
const HASH_HEX_LEN: usize = 16;

/// One TTL of a [`Path`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathHop {
    pub ttl: u8,
    /// Sorted ascending, deduplicated. Empty = wildcard.
    pub addrs: Vec<IpAddr>,
    /// Parallel to `addrs`.
    pub asns: Vec<Option<u32>>,
}

impl PathHop {
    /// True if nothing replied at this TTL.
    pub fn is_wildcard(&self) -> bool {
        self.addrs.is_empty()
    }

    /// True if both hops have at least one address in common.
    fn intersects(&self, other: &PathHop) -> bool {
        self.addrs.iter().any(|a| other.addrs.contains(a))
    }

    /// Fills in ASNs that are unknown here but known for the same address in
    /// `other`. Returns true if anything was filled in.
    fn learn_asns(&mut self, other: &PathHop) -> bool {
        // Stored state may be damaged; keep `asns` parallel to `addrs`.
        self.asns.resize(self.addrs.len(), None);
        let mut changed = false;
        for (addr, asn) in self.addrs.iter().zip(self.asns.iter_mut()) {
            if asn.is_some() {
                continue;
            }
            let learned = other
                .addrs
                .iter()
                .zip(&other.asns)
                .find_map(|(a, theirs)| if a == addr { *theirs } else { None });
            if learned.is_some() {
                *asn = learned;
                changed = true;
            }
        }
        changed
    }

    /// Wildcard on either side, or intersecting address sets.
    fn compatible(&self, other: &PathHop) -> bool {
        self.is_wildcard() || other.is_wildcard() || self.intersects(other)
    }

    /// Both sides replied and the address sets are disjoint.
    fn conflicts(&self, other: &PathHop) -> bool {
        !self.compatible(other)
    }
}

/// The canonical route of one run: per-TTL address sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Path {
    /// Contiguous TTLs starting at 1.
    pub hops: Vec<PathHop>,
    pub dest_reached: bool,
}

impl Path {
    /// Builds the canonical path from one run (see module docs for the rules).
    ///
    /// Tolerates odd input: unsorted or duplicated TTLs (merged), TTL 0 (ignored),
    /// TTL gaps (filled with wildcards) and duplicate addresses within a hop.
    pub fn from_observation(obs: &RunObservation) -> Path {
        // ttl -> ip -> asn. BTreeMaps give the canonical ordering for free.
        let mut by_ttl: BTreeMap<u8, BTreeMap<IpAddr, Option<u32>>> = BTreeMap::new();
        for hop in obs.hops.iter().filter(|h| h.ttl >= 1) {
            let set = by_ttl.entry(hop.ttl).or_default();
            for a in &hop.addrs {
                set.entry(a.ip)
                    .and_modify(|asn| *asn = merge_asn(*asn, a.asn))
                    .or_insert(a.asn);
            }
        }

        let dest_ttl = if obs.dest_reached {
            by_ttl
                .iter()
                .find(|(_, set)| set.contains_key(&obs.resolved_ip))
                .map(|(ttl, _)| *ttl)
        } else {
            None
        };
        let last_ttl = match dest_ttl {
            Some(ttl) => ttl,
            // Partial: end at the last hop that replied.
            None => by_ttl
                .iter()
                .rev()
                .find(|(_, set)| !set.is_empty())
                .map_or(0, |(ttl, _)| *ttl),
        };

        let hops = (1..=last_ttl)
            .map(|ttl| {
                let (addrs, asns) = by_ttl
                    .get(&ttl)
                    .map(|set| set.iter().map(|(ip, asn)| (*ip, *asn)).unzip())
                    .unwrap_or_default();
                PathHop { ttl, addrs, asns }
            })
            .collect();
        Path {
            hops,
            dest_reached: dest_ttl.is_some(),
        }
    }

    /// True if no hop replied at all.
    pub fn is_empty(&self) -> bool {
        self.hops.iter().all(PathHop::is_wildcard)
    }

    /// Stable textual form, e.g. `"v1|1:10.0.0.1|2:*|3:192.0.2.1,192.0.2.9|R"`.
    ///
    /// Addresses within a hop are sorted and deduplicated here as well, so the
    /// result does not depend on the order in which they were stored.
    pub fn canonical_string(&self) -> String {
        let mut out = String::from("v1");
        for hop in &self.hops {
            out.push('|');
            out.push_str(&hop.ttl.to_string());
            out.push(':');
            if hop.addrs.is_empty() {
                out.push('*');
                continue;
            }
            let mut addrs: Vec<IpAddr> = hop.addrs.clone();
            addrs.sort_unstable();
            addrs.dedup();
            for (i, a) in addrs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&a.to_string());
            }
        }
        out.push('|');
        out.push(if self.dest_reached { 'R' } else { 'P' });
        out
    }

    /// 16 lowercase hex chars.
    pub fn hash(&self) -> String {
        short_hash(&self.canonical_string())
    }

    /// AS-level path: ASNs of responding hops in TTL order, collapsed.
    pub fn as_path(&self) -> Vec<u32> {
        let mut out: Vec<u32> = Vec::new();
        for hop in &self.hops {
            let asn = hop
                .asns
                .iter()
                .take(hop.addrs.len())
                .flatten()
                .copied()
                .find(|a| !is_reserved_asn(*a));
            if let Some(asn) = asn
                && out.last() != Some(&asn)
            {
                out.push(asn);
            }
        }
        out
    }

    /// [`hash_as_path`] of [`Path::as_path`].
    pub fn as_path_hash(&self) -> String {
        hash_as_path(&self.as_path())
    }

    /// Noise-tolerant comparison, see the module docs.
    pub fn equivalent(&self, other: &Path) -> bool {
        if self
            .hops
            .iter()
            .zip(&other.hops)
            .any(|(a, b)| a.conflicts(b))
        {
            return false;
        }
        match (self.dest_reached, other.dest_reached) {
            (true, true) => self.hops.len() == other.hops.len(),
            // A partial path ends at its last responding hop, so a longer one
            // has replies past the destination: another route.
            (true, false) => other.hops.len() <= self.hops.len(),
            (false, true) => self.hops.len() <= other.hops.len(),
            // Two partial paths: the common prefix is all we can compare.
            (false, false) => true,
        }
    }

    /// TTLs at which the two paths differ: both replied and the address sets are
    /// disjoint, or the TTL exists in only one of two complete paths.
    pub fn diff_ttls(&self, other: &Path) -> Vec<u8> {
        let mut out: Vec<u8> = self
            .hops
            .iter()
            .zip(&other.hops)
            .filter(|(a, b)| a.conflicts(b))
            .map(|(a, _)| a.ttl)
            .collect();
        if self.dest_reached && other.dest_reached {
            let common = self.hops.len().min(other.hops.len());
            let longer = if self.hops.len() > other.hops.len() {
                self
            } else {
                other
            };
            out.extend(longer.hops.iter().skip(common).map(|h| h.ttl));
        }
        out
    }

    /// Number of TTLs where both paths have non-wildcard hops with intersecting
    /// address sets. Used to pick the best match among equivalent known paths.
    pub fn match_score(&self, other: &Path) -> usize {
        self.hops
            .iter()
            .zip(&other.hops)
            .filter(|(a, b)| !a.is_wildcard() && !b.is_wildcard() && a.intersects(b))
            .count()
    }

    /// Folds the knowledge in `other` into `self`: wildcard hops take the
    /// addresses `other` saw at the same TTL, addresses whose ASN is unknown
    /// learn it from the same address in `other`, and a partial `self` is
    /// extended with the hops `other` has beyond its end. Known addresses and
    /// ASNs are never replaced. Returns true if anything changed. Callers only
    /// do this when the paths are equivalent.
    pub fn refine_with(&mut self, other: &Path) -> bool {
        let mut changed = false;
        for (mine, theirs) in self.hops.iter_mut().zip(&other.hops) {
            if mine.is_wildcard() {
                if !theirs.is_wildcard() {
                    mine.addrs.clone_from(&theirs.addrs);
                    mine.asns.clone_from(&theirs.asns);
                    changed = true;
                }
            } else {
                changed |= mine.learn_asns(theirs);
            }
        }
        if !self.dest_reached && other.hops.len() > self.hops.len() {
            let have = self.hops.len();
            self.hops.extend(other.hops.iter().skip(have).cloned());
            changed = true;
        }
        changed
    }
}

/// Smaller known ASN wins, so merging duplicates does not depend on input order.
fn merge_asn(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// True for ASNs that should not appear in an AS path: 0, AS_TRANS (23456),
/// private use (64512..=65534 and 4200000000..=4294967294) and the reserved
/// 65535 / 4294967295.
pub fn is_reserved_asn(asn: u32) -> bool {
    matches!(asn, 0 | 23456 | 64512..=65535 | 4_200_000_000..=u32::MAX)
}

/// 16 lowercase hex chars of SHA-256 over `"as1|" + ASNs joined by ","`.
pub fn hash_as_path(as_path: &[u32]) -> String {
    let joined = as_path
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    short_hash(&format!("as1|{joined}"))
}

fn short_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = hex::encode(digest);
    hex.truncate(HASH_HEX_LEN);
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AddrObservation, HopObservation};
    use proptest::prelude::*;

    const DEST: &str = "192.0.2.1";

    fn addr(ip: &str, asn: Option<u32>) -> AddrObservation {
        AddrObservation {
            ip: ip.parse().unwrap(),
            replies: 1,
            asn,
            hostname: None,
        }
    }

    fn hop(ttl: u8, addrs: Vec<AddrObservation>) -> HopObservation {
        HopObservation {
            ttl,
            sent: 3,
            recv: if addrs.is_empty() { 0 } else { 3 },
            addrs,
            last_ms: None,
            best_ms: None,
            avg_ms: None,
            worst_ms: None,
            stdev_ms: None,
        }
    }

    /// `spec`: per TTL a list of (ip, asn); an empty list is a wildcard.
    fn obs(reached: bool, spec: &[&[(&str, Option<u32>)]]) -> RunObservation {
        let hops = spec
            .iter()
            .enumerate()
            .map(|(i, s)| {
                hop(
                    (i + 1) as u8,
                    s.iter().map(|(ip, asn)| addr(ip, *asn)).collect(),
                )
            })
            .collect();
        RunObservation {
            target_id: "t".into(),
            started_at_ms: 0,
            duration_ms: 1,
            resolved_ip: DEST.parse().unwrap(),
            dest_reached: reached,
            hops,
        }
    }

    fn path(reached: bool, spec: &[&[(&str, Option<u32>)]]) -> Path {
        Path::from_observation(&obs(reached, spec))
    }

    #[test]
    fn canonical_string_format_and_golden_hash() {
        let p = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[],
                &[("192.0.2.9", None), ("192.0.2.1", None)],
            ],
        );
        assert_eq!(
            p.canonical_string(),
            "v1|1:10.0.0.1|2:*|3:192.0.2.1,192.0.2.9|R"
        );
        assert_eq!(p.hash(), "2b65592312521461");
    }

    #[test]
    fn golden_hashes_for_empty_and_partial() {
        let empty = path(false, &[&[], &[]]);
        assert!(empty.hops.is_empty());
        assert!(empty.is_empty());
        assert_eq!(empty.canonical_string(), "v1|P");
        assert_eq!(empty.hash(), "52b4d199cd45a1b0");
        let partial = path(false, &[&[("10.0.0.1", None)], &[]]);
        assert_eq!(partial.canonical_string(), "v1|1:10.0.0.1|P");
        assert_eq!(partial.hash(), "588c806574660fb1");
    }

    #[test]
    fn golden_as_path_hashes() {
        assert_eq!(hash_as_path(&[]), "376b3d4e66e3898d");
        assert_eq!(hash_as_path(&[64500, 174, 13335]), "ebdb21ff3f09cba9");
        assert_eq!(hash_as_path(&[174]), "f01888fa1c2a376e");
    }

    #[test]
    fn reached_path_trims_hops_after_destination() {
        let p = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[(DEST, None)],
                &[("203.0.113.5", None)],
            ],
        );
        assert_eq!(p.hops.len(), 2);
        assert!(p.dest_reached);
    }

    #[test]
    fn partial_path_trims_trailing_wildcards() {
        let p = path(
            false,
            &[&[("10.0.0.1", None)], &[], &[("10.0.0.3", None)], &[], &[]],
        );
        assert_eq!(p.hops.len(), 3);
        assert!(!p.dest_reached);
        assert!(p.hops[1].is_wildcard());
    }

    #[test]
    fn dest_reached_flag_without_destination_address_is_partial() {
        let p = path(true, &[&[("10.0.0.1", None)]]);
        assert!(!p.dest_reached);
        assert!(p.canonical_string().ends_with("|P"));
    }

    #[test]
    fn nothing_replied_is_empty() {
        assert!(path(false, &[]).is_empty());
        assert!(path(true, &[&[], &[]]).is_empty());
        assert!(!path(false, &[&[("10.0.0.1", None)]]).is_empty());
    }

    #[test]
    fn ecmp_addresses_are_sorted_and_deduplicated() {
        let a = path(
            false,
            &[&[("10.0.0.9", None), ("10.0.0.2", None), ("10.0.0.9", None)]],
        );
        let b = path(false, &[&[("10.0.0.2", None), ("10.0.0.9", None)]]);
        assert_eq!(a.hops[0].addrs.len(), 2);
        assert_eq!(a.hash(), b.hash());
        assert_eq!(a.canonical_string(), "v1|1:10.0.0.2,10.0.0.9|P");
    }

    #[test]
    fn ttl_gaps_duplicates_and_zero_are_tolerated() {
        let mut o = obs(false, &[&[("10.0.0.1", None)]]);
        o.hops.push(hop(4, vec![addr("10.0.0.4", None)]));
        o.hops.push(hop(0, vec![addr("10.9.9.9", None)]));
        o.hops.push(hop(4, vec![addr("10.0.0.5", None)]));
        o.hops.reverse();
        let p = Path::from_observation(&o);
        assert_eq!(p.hops.len(), 4);
        assert!(p.hops[1].is_wildcard() && p.hops[2].is_wildcard());
        assert_eq!(p.hops[3].addrs.len(), 2);
        assert_eq!(
            p.canonical_string(),
            "v1|1:10.0.0.1|2:*|3:*|4:10.0.0.4,10.0.0.5|P"
        );
    }

    #[test]
    fn from_observation_handles_empty_input() {
        let p = path(false, &[]);
        assert!(p.hops.is_empty() && !p.dest_reached);
        let p = path(true, &[]);
        assert!(!p.dest_reached);
    }

    #[test]
    fn ipv6_paths() {
        let mut o = obs(true, &[&[("2001:db8::1", None)]]);
        o.resolved_ip = "2001:db8::99".parse().unwrap();
        o.hops.push(hop(2, vec![addr("2001:db8::99", None)]));
        let p = Path::from_observation(&o);
        assert!(p.dest_reached);
        assert_eq!(p.canonical_string(), "v1|1:2001:db8::1|2:2001:db8::99|R");
    }

    #[test]
    fn same_ip_with_different_asn_is_merged_deterministically() {
        let a = path(
            false,
            &[&[("10.0.0.1", Some(300)), ("10.0.0.1", Some(200))]],
        );
        let b = path(
            false,
            &[&[("10.0.0.1", Some(200)), ("10.0.0.1", Some(300))]],
        );
        assert_eq!(a, b);
        assert_eq!(a.hops[0].asns, vec![Some(200)]);
    }

    #[test]
    fn as_path_skips_unknown_and_reserved_and_collapses() {
        let p = path(
            true,
            &[
                &[("10.0.0.1", Some(64512))],
                &[("198.51.100.1", Some(174))],
                &[("198.51.100.2", None)],
                &[("198.51.100.3", Some(174))],
                &[("198.51.100.4", Some(0))],
                &[("198.51.100.5", Some(23456))],
                &[("198.51.100.6", Some(13335))],
                &[("198.51.100.7", Some(65535))],
                &[("198.51.100.8", Some(4_200_000_000))],
                &[(DEST, Some(174))],
            ],
        );
        assert_eq!(p.as_path(), vec![174, 13335, 174]);
        assert_eq!(p.as_path_hash(), hash_as_path(&[174, 13335, 174]));
    }

    #[test]
    fn as_path_uses_first_public_asn_in_hop() {
        let p = path(
            false,
            &[&[
                ("10.0.0.1", Some(64512)),
                ("10.0.0.2", None),
                ("10.0.0.3", Some(3356)),
                ("10.0.0.4", Some(174)),
            ]],
        );
        assert_eq!(p.as_path(), vec![3356]);
    }

    #[test]
    fn as_path_of_unknown_asns_is_empty() {
        let p = path(false, &[&[("10.0.0.1", None)]]);
        assert!(p.as_path().is_empty());
        assert_eq!(p.as_path_hash(), "376b3d4e66e3898d");
    }

    #[test]
    fn reserved_asn_boundaries() {
        for asn in [0, 23456, 64512, 65534, 65535, 4_200_000_000, u32::MAX - 1] {
            assert!(is_reserved_asn(asn), "{asn}");
        }
        for asn in [1, 174, 64511, 65536, 4_199_999_999] {
            assert!(!is_reserved_asn(asn), "{asn}");
        }
    }

    #[test]
    fn equivalent_wildcards_and_intersections() {
        let full = path(false, &[&[("10.0.0.1", None)], &[("10.0.0.2", None)]]);
        let holey = path(false, &[&[("10.0.0.1", None)], &[], &[("10.0.0.3", None)]]);
        assert!(full.equivalent(&holey));
        assert!(holey.equivalent(&full));
        let other = path(false, &[&[("10.0.0.1", None)], &[("10.0.0.9", None)]]);
        assert!(!full.equivalent(&other));
        let ecmp = path(
            false,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.9", None), ("10.0.0.2", None)],
            ],
        );
        assert!(full.equivalent(&ecmp));
        assert!(other.equivalent(&ecmp));
    }

    #[test]
    fn equivalent_requires_same_length_for_complete_paths() {
        let a = path(true, &[&[("10.0.0.1", None)], &[(DEST, None)]]);
        let b = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        assert!(!a.equivalent(&b));
        let c = path(true, &[&[("10.0.0.1", None)], &[], &[(DEST, None)]]);
        assert!(b.equivalent(&c));
    }

    #[test]
    fn equivalent_partial_is_prefix_compared() {
        let complete = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        let partial = path(false, &[&[("10.0.0.1", None)], &[("10.0.0.2", None)]]);
        assert!(complete.equivalent(&partial));
        assert!(partial.equivalent(&complete));
        let diverging = path(false, &[&[("10.0.0.1", None)], &[("10.0.0.7", None)]]);
        assert!(!complete.equivalent(&diverging));
    }

    #[test]
    fn partial_longer_than_a_complete_path_is_not_equivalent() {
        let complete = path(true, &[&[("10.0.0.1", None)], &[(DEST, None)]]);
        // Replies past the destination's TTL cannot come from this route.
        let beyond = path(false, &[&[("10.0.0.1", None)], &[], &[("9.9.9.9", None)]]);
        assert!(!complete.equivalent(&beyond));
        assert!(!beyond.equivalent(&complete));
        // At most as long as the complete path is fine.
        let same_len = path(false, &[&[("10.0.0.1", None)], &[]]);
        assert!(complete.equivalent(&same_len));
        let shorter = path(false, &[&[("10.0.0.1", None)]]);
        assert!(complete.equivalent(&shorter));
        // Two partial paths are still compared on the common prefix only.
        assert!(beyond.equivalent(&shorter));
    }

    #[test]
    fn equivalent_with_empty_paths() {
        let e = path(false, &[]);
        let p = path(true, &[&[("10.0.0.1", None)], &[(DEST, None)]]);
        assert!(e.equivalent(&p));
        assert!(e.equivalent(&e));
    }

    #[test]
    fn diff_ttls_reports_disjoint_hops_and_length_difference() {
        let a = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        let b = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.8", None)],
                &[(DEST, None)],
            ],
        );
        assert_eq!(a.diff_ttls(&b), vec![2]);
        assert_eq!(a.diff_ttls(&a), Vec::<u8>::new());
        let longer = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[],
                &[(DEST, None)],
            ],
        );
        assert_eq!(a.diff_ttls(&longer), vec![4]);
        assert_eq!(longer.diff_ttls(&a), vec![4]);
        let partial = path(false, &[&[("10.0.0.1", None)]]);
        assert_eq!(a.diff_ttls(&partial), Vec::<u8>::new());
    }

    #[test]
    fn diff_ttls_ignores_wildcards() {
        let a = path(true, &[&[("10.0.0.1", None)], &[], &[(DEST, None)]]);
        let b = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        assert!(a.diff_ttls(&b).is_empty());
    }

    #[test]
    fn match_score_counts_intersecting_hops() {
        let a = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        let b = path(true, &[&[("10.0.0.1", None)], &[], &[(DEST, None)]]);
        assert_eq!(a.match_score(&a), 3);
        assert_eq!(a.match_score(&b), 2);
        assert_eq!(b.match_score(&a), 2);
    }

    #[test]
    fn refine_fills_wildcards_only() {
        let mut known = path(true, &[&[("10.0.0.1", Some(1))], &[], &[(DEST, None)]]);
        let seen = path(
            true,
            &[
                &[("10.0.0.1", Some(1))],
                &[("10.0.0.2", Some(2))],
                &[(DEST, None)],
            ],
        );
        assert!(known.refine_with(&seen));
        assert_eq!(known.hops[1].addrs, seen.hops[1].addrs);
        assert_eq!(known.hops[1].asns, vec![Some(2)]);
        assert!(!known.refine_with(&seen));
        // existing hops are never overwritten
        let mut k2 = seen.clone();
        let other = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None)],
                &[(DEST, None)],
            ],
        );
        assert!(!k2.refine_with(&other));
        assert_eq!(k2, seen);
    }

    #[test]
    fn refine_extends_a_partial_path() {
        let mut short = path(false, &[&[("10.0.0.1", Some(1))]]);
        let long = path(
            false,
            &[&[("10.0.0.1", Some(1))], &[], &[("10.0.0.3", Some(3))]],
        );
        assert!(short.refine_with(&long));
        assert_eq!(short, long);
        assert_eq!(short.as_path(), vec![1, 3]);
        assert!(!short.refine_with(&long));
        // The longer path is never shortened.
        let mut longer = long.clone();
        assert!(!longer.refine_with(&path(false, &[&[("10.0.0.1", Some(1))]])));
        assert_eq!(longer, long);
    }

    #[test]
    fn refine_does_not_extend_a_complete_path() {
        let mut known = path(true, &[&[("10.0.0.1", None)], &[(DEST, None)]]);
        let seen = path(
            false,
            &[
                &[("10.0.0.1", None)],
                &[(DEST, None)],
                &[("10.0.0.3", None)],
            ],
        );
        assert!(!known.refine_with(&seen));
        assert_eq!(known.hops.len(), 2);
    }

    #[test]
    fn refine_learns_unknown_asns_but_never_replaces_known_ones() {
        let mut known = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", Some(7)), ("10.0.0.3", None)],
                &[(DEST, None)],
            ],
        );
        assert!(known.as_path().eq(&[7]));
        let seen = path(
            true,
            &[
                &[("10.0.0.1", Some(1))],
                &[("10.0.0.2", Some(8)), ("10.0.0.3", Some(3))],
                &[(DEST, Some(9))],
            ],
        );
        assert!(known.refine_with(&seen));
        assert_eq!(known.hops[0].asns, vec![Some(1)]);
        assert_eq!(known.hops[1].asns, vec![Some(7), Some(3)]);
        assert_eq!(known.hops[2].asns, vec![Some(9)]);
        assert_eq!(known.as_path(), vec![1, 7, 9]);
        // Addresses are untouched, and a second pass changes nothing.
        assert_eq!(known.hash(), seen.hash());
        assert!(!known.refine_with(&seen));
        // A lookup failure in a later run does not erase anything.
        let blank = path(
            true,
            &[
                &[("10.0.0.1", None)],
                &[("10.0.0.2", None), ("10.0.0.3", None)],
                &[(DEST, None)],
            ],
        );
        assert!(!known.refine_with(&blank));
        assert_eq!(known.as_path(), vec![1, 7, 9]);
    }

    #[test]
    fn refine_repairs_asns_shorter_than_addrs() {
        let mut known = path(true, &[&[("10.0.0.1", None)], &[(DEST, None)]]);
        known.hops[0].asns.clear();
        let seen = path(true, &[&[("10.0.0.1", Some(1))], &[(DEST, None)]]);
        assert!(known.refine_with(&seen));
        assert_eq!(known.hops[0].asns, vec![Some(1)]);
    }

    #[test]
    fn serde_roundtrip() {
        let p = path(true, &[&[("10.0.0.1", Some(5))], &[], &[(DEST, None)]]);
        let json = serde_json::to_string(&p).unwrap();
        let back: Path = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
        assert_eq!(p.hash(), back.hash());
    }

    fn arb_ip() -> impl Strategy<Value = IpAddr> {
        prop_oneof![
            (0u8..4, 0u8..4).prop_map(|(a, b)| IpAddr::from([10, 0, a, b])),
            (0u16..4).prop_map(|a| IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, a])),
        ]
    }

    fn arb_observation() -> impl Strategy<Value = RunObservation> {
        let addr =
            (arb_ip(), proptest::option::of(0u32..70000)).prop_map(|(ip, asn)| AddrObservation {
                ip,
                replies: 1,
                asn,
                hostname: None,
            });
        let hop = (any::<u8>(), proptest::collection::vec(addr, 0..4))
            .prop_map(|(ttl, addrs)| hop(ttl % 12, addrs));
        (
            proptest::collection::vec(hop, 0..14),
            any::<bool>(),
            arb_ip(),
        )
            .prop_map(|(hops, reached, ip)| RunObservation {
                target_id: "t".into(),
                started_at_ms: 0,
                duration_ms: 1,
                resolved_ip: ip,
                dest_reached: reached,
                hops,
            })
    }

    proptest! {
        #[test]
        fn never_panics_and_hash_is_stable(o in arb_observation()) {
            let p = Path::from_observation(&o);
            let h = p.hash();
            prop_assert_eq!(h.len(), 16);
            prop_assert!(h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            prop_assert_eq!(&h, &Path::from_observation(&o).hash());
            prop_assert!(p.equivalent(&p));
            prop_assert!(p.diff_ttls(&p).is_empty());
            let _ = p.as_path_hash();
        }

        #[test]
        fn hash_ignores_hop_and_addr_order(o in arb_observation()) {
            let mut shuffled = o.clone();
            shuffled.hops.reverse();
            for h in &mut shuffled.hops {
                h.addrs.reverse();
            }
            prop_assert_eq!(Path::from_observation(&o).hash(), Path::from_observation(&shuffled).hash());
        }

        #[test]
        fn path_is_contiguous_and_trimmed(o in arb_observation()) {
            let p = Path::from_observation(&o);
            for (i, h) in p.hops.iter().enumerate() {
                prop_assert_eq!(usize::from(h.ttl), i + 1);
                prop_assert_eq!(h.addrs.len(), h.asns.len());
                prop_assert!(h.addrs.windows(2).all(|w| w[0] < w[1]));
            }
            if let Some(last) = p.hops.last() {
                prop_assert!(!last.is_wildcard());
            }
        }

        #[test]
        fn equivalence_is_symmetric(a in arb_observation(), b in arb_observation()) {
            let (pa, pb) = (Path::from_observation(&a), Path::from_observation(&b));
            prop_assert_eq!(pa.equivalent(&pb), pb.equivalent(&pa));
            prop_assert_eq!(pa.match_score(&pb), pb.match_score(&pa));
            if pa.dest_reached && pb.dest_reached && pa.equivalent(&pb) {
                prop_assert!(pa.diff_ttls(&pb).is_empty());
            }
        }

        #[test]
        fn refine_keeps_equivalence(a in arb_observation(), b in arb_observation()) {
            let (mut pa, pb) = (Path::from_observation(&a), Path::from_observation(&b));
            if pa.equivalent(&pb) {
                pa.refine_with(&pb);
                prop_assert!(pa.equivalent(&pb));
            }
        }
    }
}
