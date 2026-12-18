//! Homebrew peer (client): connects OLU to a Homebrew master.

use crate::acl::AclSet;
use crate::hbp::{login_hash, Dmrd, Packet, PeerConfig};
use crate::{Event, Output};
use std::net::SocketAddr;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct PeerClientConfig {
    pub radio_id: u32,
    pub master: SocketAddr,
    pub passphrase: Vec<u8>,
    pub config: PeerConfig,
    /// RPTO options string (e.g. "TS1=3100;TS2=91"), sent after config if set.
    pub options: Option<String>,
    /// Accept acks/naks that carry a different ID (needed by some masters).
    pub loose: bool,
    pub max_missed: u32,
    pub acls: Vec<AclSet>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkState {
    Disconnected,
    LoginSent,
    AuthSent,
    ConfigSent,
    OptionsSent,
    Connected,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct UplinkStats {
    pub pings_sent: u64,
    pub pongs_received: u64,
    pub outstanding: u32,
}

pub struct PeerClient {
    cfg: PeerClientConfig,
    state: UplinkState,
    ping_outstanding: bool,
    stats: UplinkStats,
    connected_at: Option<Instant>,
}

impl PeerClient {
    pub fn new(cfg: PeerClientConfig) -> PeerClient {
        PeerClient { cfg, state: UplinkState::Disconnected, ping_outstanding: false, stats: UplinkStats::default(), connected_at: None }
    }

    pub fn state(&self) -> UplinkState {
        self.state
    }
    pub fn stats(&self) -> &UplinkStats {
        &self.stats
    }
    pub fn connected_at(&self) -> Option<Instant> {
        self.connected_at
    }

    fn send(&self, p: Packet) -> Output {
        Output::Send(self.cfg.master, p.encode())
    }

    fn id_ok(&self, id: u32) -> bool {
        self.cfg.loose || id == self.cfg.radio_id
    }

    fn lose(&mut self, reason: &str, out: &mut Vec<Output>) {
        if self.state == UplinkState::Connected {
            out.push(Output::Event(Event::UplinkLost { reason: reason.to_string() }));
        }
        self.state = UplinkState::Disconnected;
        self.connected_at = None;
    }

    /// Point the uplink at a new master address (its hostname resolved differently). The link is
    /// dropped; the next tick logs in again at the new address.
    pub fn set_master(&mut self, addr: SocketAddr) -> Vec<Output> {
        let mut out = Vec::new();
        if addr != self.cfg.master {
            self.cfg.master = addr;
            self.lose("master address changed", &mut out);
            self.ping_outstanding = false;
            self.stats = UplinkStats::default();
        }
        out
    }

    /// Call every ping interval: (re)logs in when disconnected or when too many pings went
    /// unanswered, otherwise sends RPTPING.
    pub fn tick(&mut self, _now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.ping_outstanding {
            self.stats.outstanding += 1;
        }
        if self.state != UplinkState::Connected || self.stats.outstanding >= self.cfg.max_missed {
            if self.state == UplinkState::Connected {
                self.lose("pings unanswered", &mut out);
            }
            self.stats = UplinkStats::default();
            self.ping_outstanding = false;
            self.state = UplinkState::LoginSent;
            out.push(self.send(Packet::Login { peer_id: self.cfg.radio_id }));
            return out;
        }
        out.push(self.send(Packet::Ping { peer_id: self.cfg.radio_id }));
        self.stats.pings_sent += 1;
        self.ping_outstanding = true;
        out
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if from != self.cfg.master {
            return out;
        }
        let Ok(pkt) = Packet::parse(data) else {
            return out;
        };
        let id = self.cfg.radio_id;
        match pkt {
            Packet::Ack { value } => match self.state {
                UplinkState::LoginSent => {
                    let hash = login_hash(value, &self.cfg.passphrase);
                    out.push(self.send(Packet::Key { peer_id: id, hash }));
                    self.state = UplinkState::AuthSent;
                }
                UplinkState::AuthSent if self.id_ok(value) => {
                    out.push(self.send(Packet::Config { peer_id: id, config: self.cfg.config.clone() }));
                    self.state = UplinkState::ConfigSent;
                }
                UplinkState::ConfigSent if self.id_ok(value) => {
                    if let Some(o) = self.cfg.options.clone() {
                        out.push(self.send(Packet::Options { peer_id: id, options: o }));
                        self.state = UplinkState::OptionsSent;
                    } else {
                        self.state = UplinkState::Connected;
                    }
                }
                UplinkState::OptionsSent if self.id_ok(value) => self.state = UplinkState::Connected,
                UplinkState::AuthSent | UplinkState::ConfigSent | UplinkState::OptionsSent => {
                    self.state = UplinkState::Disconnected;
                }
                _ => {}
            },
            Packet::Nak { peer_id } if self.id_ok(peer_id) => self.lose("master sent MSTNAK", &mut out),
            Packet::MasterClose { peer_id } if self.id_ok(peer_id) => self.lose("master closing (MSTCL)", &mut out),
            Packet::Pong { peer_id } if self.id_ok(peer_id) => {
                self.ping_outstanding = false;
                self.stats.outstanding = 0;
                self.stats.pongs_received += 1;
            }
            Packet::Dmrd(d) if self.state == UplinkState::Connected && AclSet::check_all(&self.cfg.acls, &d).is_ok() => {
                out.push(Output::Received(d));
            }
            _ => {}
        }
        if self.state == UplinkState::Connected && self.connected_at.is_none() {
            self.connected_at = Some(now);
            out.push(Output::Event(Event::UplinkConnected));
        }
        out
    }

    /// Frame to the master, with our radio ID as peer ID. Nothing is sent while not connected.
    pub fn send_dmrd(&self, d: &Dmrd) -> Vec<Output> {
        if self.state != UplinkState::Connected {
            return vec![];
        }
        let mut f = d.clone();
        f.peer_id = self.cfg.radio_id;
        vec![Output::Send(self.cfg.master, f.encode(true))]
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = if self.state == UplinkState::Connected { vec![self.send(Packet::PeerClose { peer_id: self.cfg.radio_id })] } else { vec![] };
        self.state = UplinkState::Disconnected;
        out
    }
}
