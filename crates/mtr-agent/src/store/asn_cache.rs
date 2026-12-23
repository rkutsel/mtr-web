//! Persistent cache for ASN lookups (`asn_cache` table).

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// Entries older than this are looked up again.
pub const REFRESH_MS: i64 = 7 * 24 * 3600 * 1000;
/// Entries not refreshed for this long are removed by retention.
pub const GC_MS: i64 = 30 * 24 * 3600 * 1000;

/// A cached lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedAsn {
    /// `None` is a cached negative answer (the IP is not announced).
    pub asn: Option<u32>,
    /// AS name when known.
    pub as_name: Option<String>,
}

/// Returns a fresh cache entry for `ip`, or `None` when absent or stale.
///
/// # Errors
/// Fails on database errors.
pub fn get(conn: &Connection, ip: &str, now_ms: i64) -> Result<Option<CachedAsn>> {
    let row: Option<(Option<i64>, Option<String>, i64)> = conn
        .query_row(
            "SELECT asn, as_name, fetched_at FROM asn_cache WHERE ip = ?1",
            [ip],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(asn, as_name, fetched)| {
        (now_ms.saturating_sub(fetched) < REFRESH_MS).then(|| CachedAsn {
            asn: asn.and_then(|a| u32::try_from(a).ok()),
            as_name,
        })
    }))
}

/// Stores (or refreshes) an entry.
///
/// # Errors
/// Fails on database errors.
pub fn put(
    conn: &Connection,
    ip: &str,
    asn: Option<u32>,
    as_name: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO asn_cache (ip, asn, as_name, fetched_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(ip) DO UPDATE SET
           asn = excluded.asn, as_name = excluded.as_name, fetched_at = excluded.fetched_at",
        params![ip, asn.map(i64::from), as_name, now_ms],
    )?;
    Ok(())
}

/// Deletes entries not refreshed within [`GC_MS`]. Returns the number removed.
///
/// # Errors
/// Fails on database errors.
pub fn gc(conn: &Connection, now_ms: i64) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM asn_cache WHERE fetched_at < ?1",
        [now_ms - GC_MS],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::temp_store;

    #[test]
    fn put_get_negative_stale_and_gc() {
        let (_d, store) = temp_store();
        store
            .with(|c| {
                let now = 1_000_000_000_000;
                assert!(get(c, "1.1.1.1", now)?.is_none());
                put(c, "1.1.1.1", Some(13335), Some("CLOUDFLARENET"), now)?;
                put(c, "10.1.1.1", None, None, now)?;
                assert_eq!(
                    get(c, "1.1.1.1", now + 1000)?,
                    Some(CachedAsn {
                        asn: Some(13335),
                        as_name: Some("CLOUDFLARENET".into())
                    })
                );
                assert_eq!(get(c, "10.1.1.1", now)?.unwrap().asn, None);
                // stale after the refresh window
                assert!(get(c, "1.1.1.1", now + REFRESH_MS + 1)?.is_none());
                // gc removes only old ones
                put(c, "8.8.8.8", Some(15169), None, now + GC_MS)?;
                assert_eq!(gc(c, now + GC_MS + 10)?, 2);
                assert!(get(c, "8.8.8.8", now + GC_MS + 10)?.is_some());
                Ok(())
            })
            .unwrap();
    }
}
