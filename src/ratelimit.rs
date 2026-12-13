//! Per-client token bucket.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct RateLimiter {
    rate: f64,
    burst: f64,
    buckets: HashMap<Ipv4Addr, Bucket>,
}

impl RateLimiter {
    pub fn new(rate_per_sec: f64, burst: f64) -> Self {
        Self {
            rate: rate_per_sec,
            burst,
            buckets: HashMap::new(),
        }
    }

    /// Take one token for `key`. Returns false if the client is over its rate.
    pub fn allow(&mut self, key: Ipv4Addr, now: Instant) -> bool {
        let (rate, burst) = (self.rate, self.burst);
        let b = self.buckets.entry(key).or_insert(Bucket {
            tokens: burst,
            last: now,
        });
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        b.tokens = (b.tokens + elapsed * rate).min(burst);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Drop buckets idle for longer than `idle` (they would be full anyway).
    pub fn prune(&mut self, now: Instant, idle: Duration) {
        self.buckets
            .retain(|_, b| now.saturating_duration_since(b.last) < idle);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.buckets.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 50);
    const B: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 191);

    #[test]
    fn burst_then_refill() {
        let t0 = Instant::now();
        let mut rl = RateLimiter::new(20.0, 40.0);
        for i in 0..40 {
            assert!(rl.allow(A, t0), "token {i}");
        }
        assert!(!rl.allow(A, t0));
        // Other clients are independent.
        assert!(rl.allow(B, t0));
        // 20/s => one token per 50 ms.
        assert!(!rl.allow(A, t0 + Duration::from_millis(40)));
        // 100 ms after t0 two tokens have refilled.
        let t = t0 + Duration::from_millis(100);
        assert!(rl.allow(A, t));
        assert!(rl.allow(A, t));
        assert!(!rl.allow(A, t));
        // A full second refills 20, never more than burst.
        let t1 = t0 + Duration::from_secs(1) + Duration::from_millis(100);
        let mut n = 0;
        while rl.allow(A, t1) {
            n += 1;
        }
        assert_eq!(n, 20);
        let t2 = t1 + Duration::from_secs(60);
        let mut n = 0;
        while rl.allow(A, t2) {
            n += 1;
        }
        assert_eq!(n, 40);
    }

    #[test]
    fn prune_idle() {
        let t0 = Instant::now();
        let mut rl = RateLimiter::new(20.0, 40.0);
        rl.allow(A, t0);
        rl.allow(B, t0 + Duration::from_secs(50));
        rl.prune(t0 + Duration::from_secs(61), Duration::from_secs(60));
        assert_eq!(rl.len(), 1);
    }
}
