//! M17 reflector client: links one module of a remote reflector and keeps the link alive.

use crate::address::Address;
use crate::frame::{Packet, StreamFrame};
use crate::reflector::reject_reason;
use crate::{Event, Output};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub callsign: Address,
    pub reflector: SocketAddr,
    pub module: char,
    pub listen_only: bool,
    /// Reflector name for the destination field ("M17-XXX"); learned from PING if not set.
    pub reflector_name: Option<String>,
    pub retry: Duration,
    pub link_timeout: Duration,
}

impl ClientConfig {
    pub fn new(callsign: Address, reflector: SocketAddr, module: char) -> ClientConfig {
        ClientConfig { callsign, reflector, module, listen_only: false, reflector_name: None, retry: Duration::from_secs(3), link_timeout: Duration::from_secs(60) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Unlinked,
    Connecting,
    Linked,
    Rejected,
}

pub struct Client {
    cfg: ClientConfig,
    state: LinkState,
    last_tx: Option<Instant>,
    last_rx: Option<Instant>,
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Client {
        Client { cfg, state: LinkState::Unlinked, last_tx: None, last_rx: None }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }

    fn conn(&self) -> Output {
        let p = if self.cfg.listen_only {
            Packet::Lstn { callsign: self.cfg.callsign, module: self.cfg.module }
        } else {
            Packet::Conn { callsign: self.cfg.callsign, module: self.cfg.module }
        };
        Output::Send(self.cfg.reflector, p.encode())
    }

    /// Call about once a second.
    /// Point the link at a new address (the reflector's hostname resolved differently). A link
    /// in progress or up is dropped; the next tick links again at the new address.
    pub fn set_reflector(&mut self, addr: SocketAddr) {
        if addr != self.cfg.reflector {
            self.cfg.reflector = addr;
            self.state = LinkState::Unlinked;
            self.last_tx = None;
            self.last_rx = None;
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let since = |t: Option<Instant>| t.map(|t| now.duration_since(t));
        match self.state {
            LinkState::Linked => {
                if since(self.last_rx).is_none_or(|d| d > self.cfg.link_timeout) {
                    self.state = LinkState::Connecting;
                    out.push(Output::Event(Event::Unlinked { reason: "link timeout".into() }));
                    out.push(self.conn());
                    self.last_tx = Some(now);
                }
            }
            LinkState::Unlinked | LinkState::Connecting => {
                if since(self.last_tx).is_none_or(|d| d >= self.cfg.retry) {
                    self.state = LinkState::Connecting;
                    out.push(self.conn());
                    self.last_tx = Some(now);
                }
            }
            // A rejected link is retried slowly so a misconfiguration does not hammer the reflector.
            LinkState::Rejected => {
                if since(self.last_tx).is_none_or(|d| d >= self.cfg.link_timeout) {
                    self.state = LinkState::Connecting;
                    out.push(self.conn());
                    self.last_tx = Some(now);
                }
            }
        }
        out
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if from != self.cfg.reflector {
            return out;
        }
        let Ok(pkt) = Packet::parse(data) else {
            return out;
        };
        match pkt {
            Packet::Ackn if self.state == LinkState::Connecting => {
                self.state = LinkState::Linked;
                self.last_rx = Some(now);
                out.push(Output::Event(Event::Linked));
            }
            Packet::Nack => {
                self.state = LinkState::Rejected;
                out.push(Output::Event(Event::Unlinked { reason: "reflector refused the link (NACK)".into() }));
            }
            Packet::Disc { .. } if self.state == LinkState::Linked => {
                self.state = LinkState::Unlinked;
                self.last_tx = Some(now);
                out.push(Output::Event(Event::Unlinked { reason: "reflector sent DISC".into() }));
            }
            Packet::Ping { callsign } if self.state == LinkState::Linked => {
                self.last_rx = Some(now);
                if self.cfg.reflector_name.is_none() {
                    let name = callsign.to_string();
                    if !name.is_empty() {
                        self.cfg.reflector_name = Some(name);
                    }
                }
                out.push(Output::Send(from, Packet::Pong { callsign: self.cfg.callsign }.encode()));
            }
            Packet::Stream(f) if self.state == LinkState::Linked => {
                self.last_rx = Some(now);
                if reject_reason(&f).is_none() {
                    out.push(Output::Received { module: self.cfg.module, frame: f });
                }
            }
            _ => {}
        }
        out
    }

    /// Send a routed frame to the reflector (nothing while unlinked or listen-only).
    pub fn send_frame(&self, f: &StreamFrame) -> Vec<Output> {
        if self.state != LinkState::Linked || self.cfg.listen_only {
            return vec![];
        }
        let mut g = f.clone();
        let name = self.cfg.reflector_name.as_deref().unwrap_or("");
        g.lsf.dst = Address::parse(&format!("{:<8}{}", &name[..name.len().min(8)], self.cfg.module)).unwrap_or(Address::Broadcast);
        vec![Output::Send(self.cfg.reflector, g.encode())]
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = if self.state == LinkState::Linked {
            vec![Output::Send(self.cfg.reflector, Packet::Disc { callsign: Some(self.cfg.callsign) }.encode())]
        } else {
            vec![]
        };
        self.state = LinkState::Unlinked;
        out
    }
}
