//! Homebrew master: accepts repeaters, hotspots and other Homebrew peers.
//!
//! Login: RPTL → RPTACK(salt) → RPTK(sha256(salt‖pass)) → RPTACK(id) → RPTC(config) → RPTACK(id)
//! → connected. Peers ping with RPTPING and get MSTPONG; silent peers are removed after
//! `ping_time * max_missed`. Every message must come from the address the peer logged in from.

use crate::acl::AclSet;
use crate::hbp::{login_hash, Dmrd, Packet, PeerConfig};
use crate::{Event, Output};
use olu_core::Acl;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct MasterConfig {
    pub passphrase: Vec<u8>,
    pub max_peers: usize,
    /// Repeat each peer's traffic to the other peers of this master.
    pub repeat: bool,
    /// Registration ACLs on peer IDs (global, then system).
    pub reg_acls: Vec<Acl>,
    /// Traffic ACLs (global, then system).
    pub acls: Vec<AclSet>,
    pub ping_time: Duration,
    pub max_missed: u32,
}

impl Default for MasterConfig {
    fn default() -> Self {
        MasterConfig {
            passphrase: Vec::new(),
            max_peers: 10,
            repeat: true,
            reg_acls: vec![],
            acls: vec![],
            ping_time: Duration::from_secs(5),
            max_missed: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerState {
    ChallengeSent,
    WaitingConfig,
    Connected,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PeerEntry {
    pub peer_id: u32,
    pub addr: SocketAddr,
    pub state: PeerState,
    #[serde(skip)]
    pub salt: u32,
    pub config: Option<PeerConfig>,
    pub options: Option<String>,
    #[serde(skip)]
    pub connected_at: Instant,
    #[serde(skip)]
    pub last_ping: Instant,
    pub pings_received: u64,
}

/// Bad passphrases from one address within `FAIL_WINDOW` before it is locked out.
pub const MAX_LOGIN_FAILURES: u32 = 5;
const FAIL_WINDOW: Duration = Duration::from_secs(60);
/// How long an address that guessed too often is ignored.
pub const LOCKOUT: Duration = Duration::from_secs(300);
/// Addresses whose failures are remembered at once.
const MAX_FAIL_ENTRIES: usize = 4096;
/// A login that has not answered its challenge within this long is dropped.
const PENDING_TIMEOUT: Duration = Duration::from_secs(10);

struct Failures {
    count: u32,
    first: Instant,
    locked_until: Option<Instant>,
}

pub struct Master {
    cfg: MasterConfig,
    peers: HashMap<u32, PeerEntry>,
    failures: HashMap<IpAddr, Failures>,
    /// Last stream ID dropped per slot, to log an ACL drop once per stream.
    last_dropped: [u32; 2],
    salt_source: Box<dyn FnMut() -> u32 + Send>,
}

impl Master {
    pub fn new(cfg: MasterConfig) -> Master {
        Master::with_salt_source(cfg, Box::new(rand::random::<u32>))
    }

    /// Deterministic salts for tests.
    pub fn with_salt_source(cfg: MasterConfig, salt_source: Box<dyn FnMut() -> u32 + Send>) -> Master {
        Master { cfg, peers: HashMap::new(), failures: HashMap::new(), last_dropped: [0; 2], salt_source }
    }

    pub fn peers(&self) -> impl Iterator<Item = &PeerEntry> {
        self.peers.values()
    }

    /// A credential file can rotate even when the master's configuration is unchanged.
    pub fn same_passphrase(&self, other: &Master) -> bool {
        constant_time_eq(&self.cfg.passphrase, &other.cfg.passphrase)
    }

    pub fn connected_peer_ids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.peers.values().filter(|p| p.state == PeerState::Connected).map(|p| p.peer_id).collect();
        v.sort_unstable();
        v
    }

    fn registered(&self, peer_id: u32, from: SocketAddr, state: PeerState) -> bool {
        self.peers.get(&peer_id).is_some_and(|p| p.state == state && p.addr == from)
    }

    fn nak(peer_id: u32, to: SocketAddr) -> Output {
        Output::Send(to, Packet::Nak { peer_id }.encode())
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let pkt = match Packet::parse(data) {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!(%from, error = %e, "malformed HBP packet dropped");
                return vec![];
            }
        };
        let mut out = Vec::new();
        match pkt {
            Packet::Dmrd(d) => self.on_dmrd(d, from, &mut out),
            Packet::Login { peer_id } => {
                if self.locked(from.ip(), now) {
                    // No answer: a locked-out address gets nothing to work with.
                    return out;
                }
                let known = self.peers.contains_key(&peer_id);
                // Logins still answering their challenge do not count against max_peers (a flood
                // of them would lock real peers out); they have a cap of their own instead.
                let established = self.peers.values().filter(|p| p.state != PeerState::ChallengeSent).count();
                if !known {
                    self.make_room_for_pending(now);
                }
                if !known && established >= self.cfg.max_peers {
                    out.push(Self::nak(peer_id, from));
                    out.push(Output::Event(Event::LoginRejected { peer_id, reason: "max peers reached".into() }));
                } else if !self.cfg.reg_acls.iter().all(|a| a.check(peer_id)) {
                    out.push(Self::nak(peer_id, from));
                    out.push(Output::Event(Event::LoginRejected { peer_id, reason: "registration ACL".into() }));
                } else {
                    // A re-login from a known ID with a different address is only allowed once the old
                    // session has timed out; otherwise anyone could hijack a registered peer ID.
                    if let Some(p) = self.peers.get(&peer_id) {
                        if p.addr != from && p.state != PeerState::ChallengeSent {
                            out.push(Self::nak(peer_id, from));
                            out.push(Output::Event(Event::LoginRejected { peer_id, reason: "peer ID in use from another address".into() }));
                            return out;
                        }
                    }
                    let salt = (self.salt_source)();
                    self.peers.insert(
                        peer_id,
                        PeerEntry {
                            peer_id,
                            addr: from,
                            state: PeerState::ChallengeSent,
                            salt,
                            config: None,
                            options: None,
                            connected_at: now,
                            last_ping: now,
                            pings_received: 0,
                        },
                    );
                    out.push(Output::Send(from, Packet::Ack { value: salt }.encode()));
                }
            }
            Packet::Key { peer_id, hash } => {
                if self.registered(peer_id, from, PeerState::ChallengeSent) {
                    let p = self.peers.get_mut(&peer_id).expect("checked");
                    let want = login_hash(p.salt, &self.cfg.passphrase);
                    if constant_time_eq(&want, &hash) {
                        p.state = PeerState::WaitingConfig;
                        p.last_ping = now;
                        out.push(Output::Send(from, Packet::Ack { value: peer_id }.encode()));
                    } else {
                        self.peers.remove(&peer_id);
                        out.push(Self::nak(peer_id, from));
                        let reason = if self.failed(from.ip(), now) { format!("bad passphrase; {} locked out for {} s after {MAX_LOGIN_FAILURES} failures", from.ip(), LOCKOUT.as_secs()) } else { "bad passphrase".into() };
                        out.push(Output::Event(Event::LoginRejected { peer_id, reason }));
                    }
                } else {
                    out.push(Self::nak(peer_id, from));
                }
            }
            Packet::Config { peer_id, config } => {
                if self.registered(peer_id, from, PeerState::WaitingConfig) {
                    let p = self.peers.get_mut(&peer_id).expect("checked");
                    p.state = PeerState::Connected;
                    p.connected_at = now;
                    p.last_ping = now;
                    let callsign = config.callsign.clone();
                    p.config = Some(config);
                    out.push(Output::Send(from, Packet::Ack { value: peer_id }.encode()));
                    out.push(Output::Event(Event::PeerConnected { peer_id, callsign }));
                } else {
                    out.push(Self::nak(peer_id, from));
                }
            }
            Packet::Options { peer_id, options } => {
                if self.registered(peer_id, from, PeerState::Connected) {
                    self.peers.get_mut(&peer_id).expect("checked").options = Some(options);
                    out.push(Output::Send(from, Packet::Ack { value: peer_id }.encode()));
                }
            }
            Packet::Ping { peer_id } => {
                if self.registered(peer_id, from, PeerState::Connected) {
                    let p = self.peers.get_mut(&peer_id).expect("checked");
                    p.pings_received += 1;
                    p.last_ping = now;
                    out.push(Output::Send(from, Packet::Pong { peer_id }.encode()));
                } else {
                    out.push(Self::nak(peer_id, from));
                }
            }
            Packet::PeerClose { peer_id } => {
                if self.registered(peer_id, from, PeerState::Connected) {
                    self.peers.remove(&peer_id);
                    out.push(Self::nak(peer_id, from));
                    out.push(Output::Event(Event::PeerRemoved { peer_id, reason: "peer closed".into() }));
                }
            }
            Packet::TalkerAlias { .. } | Packet::Beacon { .. } => {}
            Packet::Ack { .. } | Packet::Nak { .. } | Packet::Pong { .. } | Packet::MasterClose { .. } => {
                tracing::debug!(%from, "master received a master-to-peer opcode; ignored");
            }
        }
        out
    }

    fn on_dmrd(&mut self, d: Dmrd, from: SocketAddr, out: &mut Vec<Output>) {
        if !self.registered(d.peer_id, from, PeerState::Connected) {
            return;
        }
        if let Err(reason) = AclSet::check_all(&self.cfg.acls, &d) {
            let si = d.slot().index();
            if self.last_dropped[si] != d.stream_id {
                self.last_dropped[si] = d.stream_id;
                out.push(Output::Event(Event::Dropped { peer_id: d.peer_id, stream_id: d.stream_id, reason }));
            }
            return;
        }
        if self.cfg.repeat {
            for p in self.peers.values().filter(|p| p.state == PeerState::Connected && p.peer_id != d.peer_id) {
                let mut f = d.clone();
                f.peer_id = p.peer_id;
                out.push(Output::Send(p.addr, f.encode(true)));
            }
        }
        out.push(Output::Received(d));
    }

    /// Send a routed frame to every connected peer (the peer-ID field is set per destination).
    pub fn send_to_peers(&self, d: &Dmrd) -> Vec<Output> {
        self.peers
            .values()
            .filter(|p| p.state == PeerState::Connected)
            .map(|p| {
                let mut f = d.clone();
                f.peer_id = p.peer_id;
                Output::Send(p.addr, f.encode(true))
            })
            .collect()
    }

    /// Remove silent peers. Call every `ping_time`.
    /// True while `ip` is locked out for guessing.
    fn locked(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.failures.get(&ip).and_then(|f| f.locked_until).is_some_and(|t| now < t)
    }

    /// Records a bad passphrase; true if the address is now locked out.
    fn failed(&mut self, ip: IpAddr, now: Instant) -> bool {
        if !self.failures.contains_key(&ip) && self.failures.len() >= MAX_FAIL_ENTRIES {
            self.failures.retain(|_, f| f.locked_until.is_some_and(|t| now < t));
            if self.failures.len() >= MAX_FAIL_ENTRIES {
                return false;
            }
        }
        let f = self.failures.entry(ip).or_insert(Failures { count: 0, first: now, locked_until: None });
        if now.duration_since(f.first) > FAIL_WINDOW {
            f.count = 0;
            f.first = now;
        }
        f.count += 1;
        if f.count >= MAX_LOGIN_FAILURES {
            f.locked_until = Some(now + LOCKOUT);
            f.count = 0;
            f.first = now;
            return true;
        }
        false
    }

    /// Drops stale pending logins, and the oldest one when the pending cap is reached.
    fn make_room_for_pending(&mut self, now: Instant) {
        self.peers.retain(|_, p| p.state != PeerState::ChallengeSent || now.duration_since(p.connected_at) < PENDING_TIMEOUT);
        let cap = self.cfg.max_peers.max(1) * 2 + 8;
        let pending: Vec<(u32, Instant)> = self.peers.values().filter(|p| p.state == PeerState::ChallengeSent).map(|p| (p.peer_id, p.connected_at)).collect();
        if pending.len() >= cap {
            if let Some((id, _)) = pending.iter().min_by_key(|(_, t)| *t) {
                self.peers.remove(id);
            }
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let limit = self.cfg.ping_time * self.cfg.max_missed;
        self.failures.retain(|_, f| f.locked_until.is_some_and(|t| now < t) || now.duration_since(f.first) <= FAIL_WINDOW);
        // A login that never answered its challenge goes quietly.
        self.peers.retain(|_, p| p.state != PeerState::ChallengeSent || now.duration_since(p.connected_at) < PENDING_TIMEOUT);
        let dead: Vec<u32> = self.peers.values().filter(|p| now.duration_since(p.last_ping) > limit).map(|p| p.peer_id).collect();
        dead.into_iter()
            .map(|id| {
                self.peers.remove(&id);
                Output::Event(Event::PeerRemoved { peer_id: id, reason: "timed out".into() })
            })
            .collect()
    }

    /// MSTCL to every peer, then forget them.
    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = self.peers.values().map(|p| Output::Send(p.addr, Packet::MasterClose { peer_id: p.peer_id }.encode())).collect();
        self.peers.clear();
        out
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

