//! Non-integrated fixed-window remote connection admission primitive.
//! This is not a complete network DoS defense. A future listener must apply it
//! before TLS handshakes, bound concurrent work, use timeouts, and validate the
//! directly connected socket address rather than trusting forwarded headers.
use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Bucket {
    started: Instant,
    accepted: u32,
}

/// Bounded state, serialized by the caller. A full table fails closed rather
/// than evicting active entries. Fixed windows are intentionally conservative.
pub struct Admission {
    buckets: HashMap<IpAddr, Bucket>,
    max_ips: usize,
    per_window: u32,
    window: Duration,
}
impl Admission {
    pub fn new(max_ips: usize, per_window: u32, window: Duration) -> Option<Self> {
        if max_ips == 0
            || max_ips > 4096
            || per_window == 0
            || per_window > 10_000
            || window.is_zero()
            || window > Duration::from_secs(3600)
        {
            return None;
        }
        Some(Self {
            buckets: HashMap::new(),
            max_ips,
            per_window,
            window,
        })
    }
    /// Returns whether this connection attempt is admitted. IP addresses must
    /// be taken from the socket, not HTTP headers. IPv4-mapped IPv6 addresses
    /// share the equivalent IPv4 bucket.
    pub fn admit(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        // Fail closed on an impossible monotonic-clock reversal instead of
        // resetting a quota. Expired entries may be reclaimed safely.
        self.buckets.retain(|_, bucket| {
            now.checked_duration_since(bucket.started)
                .is_none_or(|elapsed| elapsed < self.window)
        });
        if let Some(bucket) = self.buckets.get_mut(&ip) {
            if now < bucket.started || bucket.accepted >= self.per_window {
                return false;
            }
            bucket.accepted += 1;
            return true;
        }
        if self.buckets.len() >= self.max_ips {
            return false;
        }
        self.buckets.insert(
            ip,
            Bucket {
                started: now,
                accepted: 1,
            },
        );
        true
    }
}
