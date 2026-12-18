//! NXDN reflector client: links to one talkgroup like a gateway, polling every few seconds, and
//! exchanges data frames. Only group frames for the linked talkgroup are accepted.

use crate::frame::{Callsign, DataFrame, Packet};
use crate::{Event, Output, StreamIds};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub callsign: String,
    pub reflector: SocketAddr,
    pub tg: u16,
    pub poll_interval: Duration,
    /// Unlinked after this long without hearing from the reflector.
    pub link_timeout: Duration,
}

impl ClientConfig {
    pub fn new(callsign: &str, reflector: SocketAddr, tg: u16) -> ClientConfig {
        ClientConfig { callsign: callsign.into(), reflector, tg, poll_interval: Duration::from_secs(5), link_timeout: Duration::from_secs(30) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Linking,
    Linked,
}

pub struct Client {
    cfg: ClientConfig,
    call: Callsign,
    state: LinkState,
    last_poll: Option<Instant>,
    last_rx: Option<Instant>,
    ids: StreamIds,
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Client {
        let call = Callsign::new(&cfg.callsign);
        Client { cfg, call, state: LinkState::Linking, last_poll: None, last_rx: None, ids: StreamIds::new() }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }

    pub fn tg(&self) -> u16 {
        self.cfg.tg
    }

    /// Point the link at a new address (the reflector's hostname resolved differently). A link
    /// in progress or up is dropped; the next tick links again at the new address.
    pub fn set_reflector(&mut self, addr: SocketAddr) {
        if addr != self.cfg.reflector {
            self.cfg.reflector = addr;
            self.state = LinkState::Linking;
            self.last_poll = None;
            self.last_rx = None;
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.state == LinkState::Linked && self.last_rx.is_none_or(|t| now.duration_since(t) > self.cfg.link_timeout) {
            self.state = LinkState::Linking;
            out.push(Output::Event(Event::Unlinked { reason: "no reply from reflector".into() }));
        }
        if self.last_poll.is_none_or(|t| now.duration_since(t) >= self.cfg.poll_interval) {
            self.last_poll = Some(now);
            out.push(Output::Send(self.cfg.reflector, Packet::Poll { callsign: self.call, tg: self.cfg.tg }.encode()));
        }
        out
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if from != self.cfg.reflector {
            return out;
        }
        let Some(p) = Packet::parse(data) else {
            return out;
        };
        self.last_rx = Some(now);
        if self.state == LinkState::Linking && matches!(p, Packet::Poll { .. } | Packet::Data(_)) {
            self.state = LinkState::Linked;
            out.push(Output::Event(Event::Linked));
        }
        if let Packet::Data(mut f) = p {
            if f.is_group() && f.dst == self.cfg.tg {
                self.ids.assign(from, &mut f, now);
                out.push(Output::Received(f));
            }
        }
        out
    }

    /// Send a routed frame to the reflector, addressed to the linked talkgroup.
    pub fn send_frame(&mut self, f: &DataFrame) -> Vec<Output> {
        if self.state != LinkState::Linked {
            return vec![];
        }
        let mut g = f.clone();
        g.set_group_destination(self.cfg.tg);
        vec![Output::Send(self.cfg.reflector, g.encode())]
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = if self.state == LinkState::Linked {
            let u = Packet::Unlink { callsign: self.call, tg: self.cfg.tg }.encode();
            vec![Output::Send(self.cfg.reflector, u.clone()), Output::Send(self.cfg.reflector, u)]
        } else {
            vec![]
        };
        self.state = LinkState::Linking;
        out
    }
}
