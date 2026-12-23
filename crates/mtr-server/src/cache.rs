//! A tiny in-process TTL cache with a hard entry bound.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Values live for `ttl`; at most `max_entries` are kept (expired entries go
/// first, then the oldest).
#[derive(Debug)]
pub struct TtlCache<K, V> {
    ttl: Duration,
    max_entries: usize,
    map: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Hash + Eq + Clone, V: Clone> TtlCache<K, V> {
    /// An empty cache.
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries,
            map: Mutex::new(HashMap::new()),
        }
    }

    /// The cached value if it is still fresh.
    pub fn get(&self, key: &K) -> Option<V> {
        self.get_at(key, Instant::now())
    }

    /// Like [`get`](Self::get) with an explicit clock.
    pub fn get_at(&self, key: &K, now: Instant) -> Option<V> {
        let map = self.lock();
        let (at, value) = map.get(key)?;
        (now.saturating_duration_since(*at) < self.ttl).then(|| value.clone())
    }

    /// Stores a value.
    pub fn put(&self, key: K, value: V) {
        self.put_at(key, value, Instant::now());
    }

    /// Like [`put`](Self::put) with an explicit clock.
    pub fn put_at(&self, key: K, value: V, now: Instant) {
        let mut map = self.lock();
        if map.len() >= self.max_entries && !map.contains_key(&key) {
            let ttl = self.ttl;
            map.retain(|_, (at, _)| now.saturating_duration_since(*at) < ttl);
            while map.len() >= self.max_entries {
                let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                map.remove(&oldest);
            }
        }
        map.insert(key, (now, value));
    }

    /// Number of stored entries (fresh or not).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, (Instant, V)>> {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_expire_and_the_cache_is_bounded() {
        let c = TtlCache::new(Duration::from_secs(10), 3);
        let t0 = Instant::now();
        c.put_at(1, "a", t0);
        assert_eq!(c.get_at(&1, t0 + Duration::from_secs(9)), Some("a"));
        assert_eq!(c.get_at(&1, t0 + Duration::from_secs(10)), None);
        for i in 2..=10 {
            c.put_at(i, "x", t0 + Duration::from_secs(i));
        }
        assert!(c.len() <= 3);
        assert_eq!(c.get_at(&10, t0 + Duration::from_secs(11)), Some("x"));
    }
}
