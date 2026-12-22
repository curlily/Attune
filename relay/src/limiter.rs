//! Limits failed join attempts, and floods of messages and connections.
//!
//! Everything here is a token bucket: what it limits takes tokens, and they
//! refill steadily. The flood limits are far above what people do, however
//! fast they skip or change playlists. In real sessions one listener's app
//! sent up to 6 changes in a minute (2026-12-10), so only a script gets here.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
};

/// Above this many tracked addresses, full buckets are forgotten.
const PRUNE_ABOVE: usize = 1024;

/// Messages one participant may send at once, and per second after that.
const PARTICIPANT_BURST: f64 = 300.0;
const PARTICIPANT_PER_SECOND: f64 = 2.0;
/// Back after a flood only with this much left (30 s of refilling), so it
/// doesn't come and go with every message.
const PARTICIPANT_REJOIN: f64 = 60.0;

/// The same for an address, which a household or a school may share.
const ADDRESS_BURST: f64 = 3_000.0;
const ADDRESS_PER_SECOND: f64 = 5.0;
/// What a connection takes of it: Cloudflare counts one like 20 messages.
const CONNECTION_COST: f64 = 20.0;

/// Large messages cost more: one extra per this many bytes. A full queue
/// (1000 songs, about 250 KiB) takes 8.
const BYTES_PER_TOKEN: usize = 32 * 1024;

fn message_cost(bytes: usize) -> f64 {
    1.0 + (bytes / BYTES_PER_TOKEN) as f64
}

/// Who a bucket belongs to. One IPv6 connection usually has a whole /64 to
/// pick addresses from, so those count as one.
fn source(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & !u128::from(u64::MAX))),
        ip => ip,
    }
}

#[derive(Debug, Clone, Copy)]
struct Rate {
    burst: f64,
    per_ms: f64,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated_ms: u64,
}

impl Bucket {
    fn full(rate: Rate, now_ms: u64) -> Self {
        Self {
            tokens: rate.burst,
            updated_ms: now_ms,
        }
    }

    fn tokens(&self, rate: Rate, now_ms: u64) -> f64 {
        let elapsed = now_ms.saturating_sub(self.updated_ms) as f64;
        (self.tokens + elapsed * rate.per_ms).min(rate.burst)
    }

    /// Take `cost`, down to empty. `false` if there wasn't enough.
    fn take(&mut self, cost: f64, rate: Rate, now_ms: u64) -> bool {
        let left = self.tokens(rate, now_ms) - cost;
        self.tokens = left.max(0.0);
        self.updated_ms = now_ms;
        left >= 0.0
    }
}

/// A bucket per address.
#[derive(Debug)]
struct Buckets {
    rate: Rate,
    buckets: HashMap<IpAddr, Bucket>,
}

impl Buckets {
    fn new(rate: Rate) -> Self {
        Self {
            rate,
            buckets: HashMap::new(),
        }
    }

    fn tokens(&self, source: IpAddr, now_ms: u64) -> f64 {
        self.buckets
            .get(&source)
            .map_or(self.rate.burst, |bucket| bucket.tokens(self.rate, now_ms))
    }

    fn take(&mut self, source: IpAddr, cost: f64, now_ms: u64) -> bool {
        let rate = self.rate;
        let enough = self
            .buckets
            .entry(source)
            .or_insert_with(|| Bucket::full(rate, now_ms))
            .take(cost, rate, now_ms);
        if self.buckets.len() > PRUNE_ABOVE {
            self.buckets
                .retain(|_, bucket| bucket.tokens(rate, now_ms) < rate.burst);
        }
        enough
    }
}

/// Join codes are only four letters, so someone could try codes until one
/// works. Every *failed* attempt (unknown code, wrong rejoin secret) takes a
/// token. Successful joins cost nothing, so normal use never hits the limit.
#[derive(Debug)]
pub(crate) struct JoinLimiter(Buckets);

impl JoinLimiter {
    pub fn new(per_minute: u32) -> Self {
        let per_minute = f64::from(per_minute.max(1));
        Self(Buckets::new(Rate {
            burst: per_minute,
            per_ms: per_minute / 60_000.0,
        }))
    }

    /// Whether `ip` may attempt a join now.
    pub fn allows(&self, ip: IpAddr, now_ms: u64) -> bool {
        self.0.tokens(source(ip), now_ms) >= 1.0
    }

    /// Record a failed attempt from `ip`.
    pub fn failed(&mut self, ip: IpAddr, now_ms: u64) {
        self.0.take(source(ip), 1.0, now_ms);
    }
}

/// Connections and messages per address.
#[derive(Debug)]
pub(crate) struct AddressLimiter {
    max_connections: u32,
    open: HashMap<IpAddr, u32>,
    traffic: Buckets,
}

impl AddressLimiter {
    pub fn new(max_connections: u32) -> Self {
        Self {
            max_connections,
            open: HashMap::new(),
            traffic: Buckets::new(Rate {
                burst: ADDRESS_BURST,
                per_ms: ADDRESS_PER_SECOND / 1_000.0,
            }),
        }
    }

    /// `None` if `ip` isn't limited: a proxy or tunnel on the relay's own
    /// computer brings everyone in from loopback.
    pub fn limited(&self, ip: IpAddr) -> Option<IpAddr> {
        let ip = ip.to_canonical();
        let shared = ip.is_loopback() || ip.is_unspecified();
        (self.max_connections > 0 && !shared).then(|| source(ip))
    }

    /// Whether a new connection from `ip` is let in. If so, call
    /// [`Self::closed`] when it ends.
    pub fn connect(&mut self, ip: IpAddr, now_ms: u64) -> bool {
        let Some(source) = self.limited(ip) else {
            return true;
        };
        let open = self.open.get(&source).copied().unwrap_or(0);
        if !self.traffic.take(source, CONNECTION_COST, now_ms) || open >= self.max_connections {
            return false;
        }
        self.open.insert(source, open + 1);
        true
    }

    pub fn closed(&mut self, ip: IpAddr) {
        let Some(source) = self.limited(ip) else {
            return;
        };
        if let Some(open) = self.open.get_mut(&source) {
            *open -= 1;
            if *open == 0 {
                self.open.remove(&source);
            }
        }
    }

    /// Whether `ip` may send a message of this size now.
    pub fn message(&mut self, ip: IpAddr, bytes: usize, now_ms: u64) -> bool {
        match self.limited(ip) {
            Some(source) => self.traffic.take(source, message_cost(bytes), now_ms),
            None => true,
        }
    }
}

/// One participant's messages, across reconnects.
#[derive(Debug)]
pub(crate) struct ParticipantLimiter(Bucket);

impl ParticipantLimiter {
    const RATE: Rate = Rate {
        burst: PARTICIPANT_BURST,
        per_ms: PARTICIPANT_PER_SECOND / 1_000.0,
    };

    pub fn new(now_ms: u64) -> Self {
        Self(Bucket::full(Self::RATE, now_ms))
    }

    pub fn message(&mut self, bytes: usize, now_ms: u64) -> bool {
        self.0.take(message_cost(bytes), Self::RATE, now_ms)
    }

    pub fn may_rejoin(&self, now_ms: u64) -> bool {
        self.0.tokens(Self::RATE, now_ms) >= PARTICIPANT_REJOIN
    }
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

    #[test]
    fn people_in_a_mood_never_reach_the_limit() {
        // A new playlist of 1000 songs every 4 s for five minutes.
        let mut limiter = ParticipantLimiter::new(0);
        assert!((0..75).all(|i| limiter.message(250 * 1024, i * 4_000)));
        // Thirty playlists as fast as they can be clicked.
        let mut limiter = ParticipantLimiter::new(0);
        assert!((0..30).all(|i| limiter.message(250 * 1024, i * 300)));
        // Five messages a second for a minute, from someone hammering Next.
        let mut limiter = ParticipantLimiter::new(0);
        assert!((0..300).all(|i| limiter.message(200, i * 200)));
    }

    #[test]
    fn a_participant_who_floods_waits_before_coming_back() {
        let mut limiter = ParticipantLimiter::new(0);
        let passed = (0..1_000).take_while(|_| limiter.message(50, 0)).count();
        assert_eq!(passed, 300);
        assert!(!limiter.may_rejoin(29_000));
        assert!(limiter.may_rejoin(30_000));
    }

    #[test]
    fn an_address_is_limited_in_messages_and_connections() {
        let (one, other) = (ip("192.0.2.1"), ip("192.0.2.2"));
        let mut limiter = AddressLimiter::new(2);
        assert!(limiter.connect(one, 0));
        assert!(limiter.connect(one, 0));
        assert!(!limiter.connect(one, 0), "two at a time");
        assert!(limiter.connect(other, 0));
        limiter.closed(one);
        assert!(limiter.connect(one, 0));

        let passed = (0..9_000)
            .take_while(|_| limiter.message(one, 50, 0))
            .count();
        assert_eq!(passed, 3_000 - 4 * 20);
        limiter.closed(one);
        assert!(!limiter.connect(one, 1_000), "nothing left");
        assert!(limiter.message(other, 50, 0));
        assert!(limiter.connect(one, 5_000));
    }

    #[test]
    fn a_proxy_on_the_same_computer_is_not_limited() {
        let mut limiter = AddressLimiter::new(1);
        for address in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "0.0.0.0"] {
            assert!((0..500).all(|_| limiter.connect(ip(address), 0)));
        }
        let mut off = AddressLimiter::new(0);
        assert!((0..500).all(|_| off.connect(ip("192.0.2.1"), 0)));
    }
}
