//! Rate limiters: a sliding window for failed logins and enrollments, and
//! keyed token buckets for per-agent limits.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Allows `max` FAILED attempts per `window` for each client.
///
/// Logins use [`try_begin`](Self::try_begin), which counts an attempt when it
/// begins, so parallel requests cannot slip past the limit while their
/// passwords are still being verified; a success clears the client's attempts.
/// Enrollments use [`check`](Self::check) and [`record`](Self::record), which
/// count only real failures, so a fleet that enrolls at once from behind one
/// address is never refused. IPv6 clients are grouped by /64, the smallest
/// network a single client usually controls.
#[derive(Debug)]
pub struct FailureLimiter {
    max: usize,
    window: Duration,
    failures: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl FailureLimiter {
    /// Logins: 10 failures per 60 seconds, as specified by the contract.
    pub fn login() -> Self {
        Self::new(10, Duration::from_secs(60))
    }

    /// Enrollments: 30 failures per 60 seconds.
    pub fn enrollment() -> Self {
        Self::new(30, Duration::from_secs(60))
    }

    /// A limiter with explicit limits.
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Counts an attempt that is about to be verified. `Err(retry_after)`
    /// when the client already used up its `max` attempts within the window;
    /// a refused attempt is not counted, so it does not extend the block.
    pub fn try_begin(&self, ip: IpAddr) -> Result<(), Duration> {
        self.try_begin_at(ip, Instant::now())
    }

    /// Like [`try_begin`](Self::try_begin) with an explicit clock (for tests).
    pub fn try_begin_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut map = self.lock();
        // Forget idle clients so the map cannot grow without bound.
        if map.len() > 1024 {
            map.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.saturating_duration_since(*t) < self.window)
            });
        }
        let q = map.entry(client_key(ip)).or_default();
        self.expire(q, now);
        if let Some(retry_after) = self.refusal(q, now) {
            return Err(retry_after);
        }
        q.push_back(now);
        Ok(())
    }

    /// `Err(retry_after)` when the client used up its failures within the
    /// window. Counts nothing.
    pub fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        self.check_at(ip, Instant::now())
    }

    /// Like [`check`](Self::check) with an explicit clock (for tests).
    pub fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut map = self.lock();
        let Some(q) = map.get_mut(&client_key(ip)) else {
            return Ok(());
        };
        self.expire(q, now);
        self.refusal(q, now).map_or(Ok(()), Err)
    }

    /// Counts a failure that was let through by [`check`](Self::check).
    pub fn record(&self, ip: IpAddr) {
        // A client that is already at the limit needs no further entries.
        let _ = self.try_begin(ip);
    }

    /// Forgets the failures of `ip` (after a successful login).
    pub fn clear(&self, ip: IpAddr) {
        self.lock().remove(&client_key(ip));
    }

    /// How long a client with these failures has to wait, if at all.
    fn refusal(&self, q: &VecDeque<Instant>, now: Instant) -> Option<Duration> {
        if q.len() < self.max {
            return None;
        }
        let oldest = q.front().copied().unwrap_or(now);
        Some(
            self.window
                .saturating_sub(now.saturating_duration_since(oldest)),
        )
    }

    fn expire(&self, q: &mut VecDeque<Instant>, now: Instant) {
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= self.window)
        {
            q.pop_front();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, VecDeque<Instant>>> {
        self.failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What identifies a client: its IPv4 address (also when IPv4-mapped) or its
/// IPv6 /64 network.
fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let network = u128::from(v6) & !u128::from(u64::MAX);
            IpAddr::V6(network.into())
        }
        v4 @ IpAddr::V4(_) => v4,
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

/// Token buckets per key: `burst` tokens, refilled at `per_sec`.
#[derive(Debug)]
pub struct KeyedBuckets<K> {
    burst: f64,
    per_sec: f64,
    buckets: Mutex<HashMap<K, Bucket>>,
}

impl<K: Hash + Eq + Clone> KeyedBuckets<K> {
    /// Buckets holding `burst` tokens that refill at `per_sec` tokens/s.
    pub fn new(burst: u32, per_sec: f64) -> Self {
        Self {
            burst: f64::from(burst),
            per_sec,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Takes one token for `key`; `false` when the bucket is empty.
    pub fn try_take(&self, key: &K) -> bool {
        self.try_take_at(key, Instant::now())
    }

    /// Like [`try_take`](Self::try_take) with an explicit clock.
    pub fn try_take_at(&self, key: &K, now: Instant) -> bool {
        let mut map = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() > 4096 {
            // Full buckets carry no information.
            let (burst, per_sec) = (self.burst, self.per_sec);
            map.retain(|_, b| {
                let refilled =
                    b.tokens + now.saturating_duration_since(b.last).as_secs_f64() * per_sec;
                refilled < burst
            });
        }
        let b = map.entry(key.clone()).or_insert(Bucket {
            tokens: self.burst,
            last: now,
        });
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        b.tokens = (b.tokens + elapsed * self.per_sec).min(self.burst);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Forgets `key` (the agent was deleted).
    pub fn forget(&self, key: &K) {
        self.buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 0, 2, last])
    }

    #[test]
    fn blocks_the_eleventh_attempt_after_ten_failures() {
        let l = FailureLimiter::login();
        let t0 = Instant::now();
        for i in 0..10 {
            assert!(l.try_begin_at(ip(1), t0 + Duration::from_secs(i)).is_ok());
        }
        let retry = l
            .try_begin_at(ip(1), t0 + Duration::from_secs(10))
            .expect_err("11th attempt is limited");
        assert_eq!(retry, Duration::from_secs(50));
    }

    #[test]
    fn success_clears_failures() {
        let l = FailureLimiter::new(3, Duration::from_secs(60));
        for _ in 0..3 {
            assert!(l.try_begin(ip(1)).is_ok());
        }
        assert!(l.try_begin(ip(1)).is_err());
        l.clear(ip(1));
        assert!(l.try_begin(ip(1)).is_ok());
    }

    #[test]
    fn window_slides_and_clients_are_independent() {
        let l = FailureLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.try_begin_at(ip(1), t0).is_ok());
        assert!(l.try_begin_at(ip(1), t0).is_ok());
        assert!(l.try_begin_at(ip(1), t0).is_err());
        assert!(l.try_begin_at(ip(2), t0).is_ok());
        assert!(l.try_begin_at(ip(1), t0 + Duration::from_secs(61)).is_ok());
    }

    #[test]
    fn blocked_attempts_do_not_extend_the_block() {
        let l = FailureLimiter::new(1, Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(l.try_begin_at(ip(1), t0).is_ok());
        for s in 1..10 {
            assert!(l.try_begin_at(ip(1), t0 + Duration::from_secs(s)).is_err());
        }
        assert!(l.try_begin_at(ip(1), t0 + Duration::from_secs(10)).is_ok());
    }

    #[test]
    fn check_counts_nothing_and_record_does() {
        let l = FailureLimiter::new(2, Duration::from_secs(60));
        for _ in 0..5 {
            assert!(l.check(ip(1)).is_ok());
        }
        l.record(ip(1));
        assert!(l.check(ip(1)).is_ok());
        l.record(ip(1));
        assert!(l.check(ip(1)).is_err());
        assert!(l.check(ip(2)).is_ok());
        let later = Instant::now() + Duration::from_secs(61);
        assert!(l.check_at(ip(1), later).is_ok());
    }

    #[test]
    fn ipv6_clients_share_the_limit_of_their_64() {
        let l = FailureLimiter::new(1, Duration::from_secs(60));
        let v6 = |s: &str| s.parse::<IpAddr>().expect("ip");
        assert!(l.try_begin(v6("2001:db8:0:1::1")).is_ok());
        assert!(l.try_begin(v6("2001:db8:0:1:ffff::2")).is_err());
        assert!(l.try_begin(v6("2001:db8:0:2::1")).is_ok());
        assert!(l.try_begin(v6("::ffff:192.0.2.1")).is_ok());
        assert!(
            l.try_begin(ip(1)).is_err(),
            "IPv4-mapped is the same client"
        );
    }

    #[test]
    fn buckets_allow_a_burst_then_refill() {
        let b = KeyedBuckets::<u8>::new(2, 1.0);
        let t0 = Instant::now();
        assert!(b.try_take_at(&1, t0));
        assert!(b.try_take_at(&1, t0));
        assert!(!b.try_take_at(&1, t0));
        assert!(b.try_take_at(&2, t0), "keys are independent");
        assert!(b.try_take_at(&1, t0 + Duration::from_millis(1100)));
        assert!(!b.try_take_at(&1, t0 + Duration::from_millis(1200)));
    }
}
