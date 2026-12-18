//! What reaches a system's protocol code: a UDP socket that drops packets from denied
//! addresses and from sources sending faster than the system allows.
//!
//! The rate limit is a token bucket per source address. Its state is bounded: idle sources are
//! forgotten, and when a flood from very many (often spoofed) addresses fills the table, new
//! sources share one bucket instead of each getting a fresh one.

use crate::status::Shared;
use olu_core::net::{canonical, IpNet};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

/// Sources tracked at once per system.
pub const MAX_SOURCES: usize = 16_384;
/// A source not heard for this long is forgotten (its bucket would be full anyway).
const IDLE: Duration = Duration::from_secs(10);
const PRUNE_EVERY: Duration = Duration::from_secs(5);
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const LOG_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Denied,
    Limited,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    fn take(&mut self, now: Instant, rate: f64, burst: f64) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + dt * rate).min(burst);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub struct Guard {
    allow: Vec<IpNet>,
    deny: Vec<IpNet>,
    rate: f64,
    burst: f64,
    buckets: HashMap<IpAddr, Bucket>,
    /// Shared by sources that arrive while the table is full.
    overflow: Bucket,
    last_prune: Instant,
}

impl Guard {
    /// `pps` 0: no rate limit.
    pub fn new(allow: Vec<IpNet>, deny: Vec<IpNet>, pps: u32, now: Instant) -> Guard {
        let rate = f64::from(pps);
        let burst = (rate * 2.0).max(1.0);
        Guard { allow, deny, rate, burst, buckets: HashMap::new(), overflow: Bucket { tokens: burst, last: now }, last_prune: now }
    }

    pub fn check(&mut self, ip: IpAddr, now: Instant) -> Verdict {
        let ip = canonical(ip);
        if self.deny.iter().any(|n| n.contains(ip)) || (!self.allow.is_empty() && !self.allow.iter().any(|n| n.contains(ip))) {
            return Verdict::Denied;
        }
        if self.rate == 0.0 {
            return Verdict::Pass;
        }
        if now.saturating_duration_since(self.last_prune) >= PRUNE_EVERY {
            self.buckets.retain(|_, b| now.saturating_duration_since(b.last) < IDLE);
            self.last_prune = now;
        }
        let (rate, burst) = (self.rate, self.burst);
        let ok = if let Some(b) = self.buckets.get_mut(&ip) {
            b.take(now, rate, burst)
        } else if self.buckets.len() < MAX_SOURCES {
            let mut b = Bucket { tokens: burst, last: now };
            let ok = b.take(now, rate, burst);
            self.buckets.insert(ip, b);
            ok
        } else {
            self.overflow.take(now, rate, burst)
        };
        if ok {
            Verdict::Pass
        } else {
            Verdict::Limited
        }
    }

    pub fn tracked(&self) -> usize {
        self.buckets.len()
    }
}

/// Drop counts not yet added to the status, and what was last logged.
struct Drops {
    denied: u64,
    limited: u64,
    last_flush: Instant,
    /// Drops since the last log line, and an example source.
    log_denied: u64,
    log_limited: u64,
    log_example: Option<IpAddr>,
    last_log: Option<Instant>,
}

/// A system's UDP socket, behind its guard.
pub struct Socket {
    sock: UdpSocket,
    guard: Mutex<(Guard, Drops)>,
    name: String,
    status: Shared,
}

impl Socket {
    /// Binds the system's listen address with its allow/deny lists and rate limit.
    pub async fn bind(s: &olu_config::System, g: &olu_config::Global, status: &Shared) -> anyhow::Result<Socket> {
        Socket::bind_at(s, g, status, &s.listen).await
    }

    /// Like [`Socket::bind`], on another address (a system with a second port).
    pub async fn bind_at(s: &olu_config::System, g: &olu_config::Global, status: &Shared, addr: &str) -> anyhow::Result<Socket> {
        use anyhow::Context;
        let (allow, deny) = s.ip_lists()?;
        let sock = UdpSocket::bind(addr).await.with_context(|| format!("system {}: binding {addr}", s.name))?;
        Ok(Socket::new(sock, Guard::new(allow, deny, s.pps_limit(g), Instant::now()), &s.name, status))
    }

    pub fn new(sock: UdpSocket, guard: Guard, name: &str, status: &Shared) -> Socket {
        let now = Instant::now();
        let drops = Drops { denied: 0, limited: 0, last_flush: now, log_denied: 0, log_limited: 0, log_example: None, last_log: None };
        Socket { sock, guard: Mutex::new((guard, drops)), name: name.into(), status: status.clone() }
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    pub async fn send_to(&self, buf: &[u8], to: SocketAddr) -> io::Result<usize> {
        self.sock.send_to(buf, to).await
    }

    /// The next packet the guard lets through. Cancel-safe: a packet is either returned or
    /// dropped before the next wait.
    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let (n, from) = self.sock.recv_from(buf).await?;
            if self.admit(from.ip(), Instant::now()) {
                return Ok((n, from));
            }
        }
    }

    fn admit(&self, ip: IpAddr, now: Instant) -> bool {
        let mut g = self.guard.lock().expect("guard");
        let (guard, d) = &mut *g;
        let v = guard.check(ip, now);
        match v {
            Verdict::Pass => {}
            Verdict::Denied => {
                d.denied += 1;
                d.log_denied += 1;
            }
            Verdict::Limited => {
                d.limited += 1;
                d.log_limited += 1;
            }
        }
        if v != Verdict::Pass {
            d.log_example = Some(canonical(ip));
            // The first drop is logged at once, then at most once a minute.
            if d.last_log.is_none_or(|t| now.saturating_duration_since(t) >= LOG_EVERY) {
                tracing::warn!(system = %self.name, denied = d.log_denied, rate_limited = d.log_limited, example = ?d.log_example, tracked_sources = guard.tracked(), "dropping packets (allow/deny lists, rate limit)");
                d.log_denied = 0;
                d.log_limited = 0;
                d.last_log = Some(now);
            }
        }
        // Counters reach the shared status at most once a second, so a flood does not
        // contend for its lock.
        if (d.denied > 0 || d.limited > 0) && now.saturating_duration_since(d.last_flush) >= FLUSH_EVERY {
            let (den, lim) = (std::mem::take(&mut d.denied), std::mem::take(&mut d.limited));
            d.last_flush = now;
            crate::bump(&self.status, &self.name, |s| {
                s.dropped_denied += den;
                s.dropped_rate_limited += lim;
            });
        }
        v == Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn lists_and_rates() {
        let t0 = Instant::now();
        let mut g = Guard::new(vec!["192.0.2.0/24".parse().unwrap()], vec!["192.0.2.66".parse().unwrap()], 10, t0);
        assert_eq!(g.check(ip("198.51.100.1"), t0), Verdict::Denied);
        assert_eq!(g.check(ip("192.0.2.66"), t0), Verdict::Denied);
        assert_eq!(g.check(ip("::ffff:192.0.2.66"), t0), Verdict::Denied);
        // A burst of twice the rate, then the rate.
        let a = ip("192.0.2.1");
        assert_eq!((0..25).filter(|_| g.check(a, t0) == Verdict::Pass).count(), 20);
        assert_eq!(g.check(a, t0 + Duration::from_millis(100)), Verdict::Pass);
        assert_eq!(g.check(a, t0 + Duration::from_millis(100)), Verdict::Limited);
        // Another source has its own bucket.
        assert_eq!(g.check(ip("192.0.2.2"), t0), Verdict::Pass);
        // No limit.
        let mut open = Guard::new(vec![], vec![], 0, t0);
        assert!((0..10_000).all(|_| open.check(a, t0) == Verdict::Pass));
    }

    #[test]
    fn a_flood_from_many_sources_is_bounded() {
        let t0 = Instant::now();
        let mut g = Guard::new(vec![], vec![], 50, t0);
        let mut passed = 0;
        for i in 0..(MAX_SOURCES as u32 * 2) {
            let a = IpAddr::from(std::net::Ipv4Addr::from(0x0A00_0000 + i));
            if g.check(a, t0) == Verdict::Pass {
                passed += 1;
            }
        }
        assert_eq!(g.tracked(), MAX_SOURCES);
        // The table's sources each pass; those beyond it share one bucket (burst 100).
        assert_eq!(passed, MAX_SOURCES + 100);
        // Idle sources are forgotten.
        let later = t0 + IDLE + PRUNE_EVERY;
        g.check(ip("192.0.2.1"), later);
        assert_eq!(g.tracked(), 1);
    }
}
