//! Limits failed join attempts per address.
//!
//! Join codes are only four letters, so someone could try codes until one
//! works. Each address gets a token bucket: every *failed* attempt (unknown
//! code, wrong rejoin secret) takes a token, and tokens refill steadily.
//! Successful joins cost nothing, so normal use never hits the limit.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
};

/// Above this many tracked addresses, full buckets are forgotten.
const PRUNE_ABOVE: usize = 1024;

/// Who a bucket belongs to. One IPv6 connection usually has a whole /64 to
/// pick addresses from, so those count as one.
fn source(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & !u128::from(u64::MAX))),
        ip => ip,
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated_ms: u64,
}

#[derive(Debug)]
pub(crate) struct JoinLimiter {
    /// Failed attempts allowed in a burst, and refilled per minute.
    per_minute: f64,
    buckets: HashMap<IpAddr, Bucket>,
}

impl JoinLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            per_minute: f64::from(per_minute.max(1)),
            buckets: HashMap::new(),
        }
    }

    /// Tokens `ip` has at `now_ms`.
    fn tokens(&self, ip: IpAddr, now_ms: u64) -> f64 {
        self.buckets.get(&ip).map_or(self.per_minute, |bucket| {
            refilled(*bucket, self.per_minute, now_ms)
        })
    }

    /// Whether `ip` may attempt a join now.
    pub fn allows(&self, ip: IpAddr, now_ms: u64) -> bool {
        self.tokens(source(ip), now_ms) >= 1.0
    }

    /// Record a failed attempt from `ip`.
    pub fn failed(&mut self, ip: IpAddr, now_ms: u64) {
        let ip = source(ip);
        let bucket = Bucket {
            tokens: (self.tokens(ip, now_ms) - 1.0).max(0.0),
            updated_ms: now_ms,
        };
        self.buckets.insert(ip, bucket);
        if self.buckets.len() > PRUNE_ABOVE {
            let per_minute = self.per_minute;
            self.buckets
                .retain(|_, bucket| refilled(*bucket, per_minute, now_ms) < per_minute);
        }
    }
}

fn refilled(bucket: Bucket, per_minute: f64, now_ms: u64) -> f64 {
    let minutes = now_ms.saturating_sub(bucket.updated_ms) as f64 / 60_000.0;
    (bucket.tokens + minutes * per_minute).min(per_minute)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    #[test]
    fn failures_use_up_the_burst_and_refill_over_time() {
        let (one, other) = (ip("192.0.2.1"), ip("192.0.2.2"));
        let mut limiter = JoinLimiter::new(3);
        for _ in 0..3 {
            assert!(limiter.allows(one, 0));
            limiter.failed(one, 0);
        }
        assert!(!limiter.allows(one, 0));
        assert!(limiter.allows(other, 0), "limits are per address");

        // One token comes back every 20 s at 3 per minute.
        assert!(!limiter.allows(one, 19_000));
        assert!(limiter.allows(one, 21_000));
        limiter.failed(one, 21_000);
        assert!(!limiter.allows(one, 21_000));
    }

    #[test]
    fn one_ipv6_network_shares_a_limit() {
        let mut limiter = JoinLimiter::new(1);
        limiter.failed(ip("2001:db8:0:1::1"), 0);
        assert!(!limiter.allows(ip("2001:db8:0:1:ffff::2"), 0));
        assert!(limiter.allows(ip("2001:db8:0:2::1"), 0));
        // IPv4 written as IPv6 stays one address.
        limiter.failed(ip("::ffff:192.0.2.1"), 0);
        assert!(!limiter.allows(ip("192.0.2.1"), 0));
        assert!(limiter.allows(ip("::ffff:192.0.2.2"), 0));
    }
}
