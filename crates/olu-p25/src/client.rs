//! P25 reflector client: links to a reflector like a gateway, polling every few seconds, and
//! exchanges voice records. Outgoing calls are addressed to the configured talkgroup.

use crate::frame::{Callsign, DataFrame, Packet};
use crate::{EncryptionGuard, Event, Output, StreamIds, Verdict};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub callsign: String,
    pub reflector: SocketAddr,
    pub tg: u32,
    pub poll_interval: Duration,
    /// Unlinked after this long without hearing from the reflector.
    pub link_timeout: Duration,
}

impl ClientConfig {
    pub fn new(callsign: &str, reflector: SocketAddr, tg: u32) -> ClientConfig {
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
    guard: EncryptionGuard,
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Client {
        let call = Callsign::new(&cfg.callsign);
        Client { cfg, call, state: LinkState::Linking, last_poll: None, last_rx: None, ids: StreamIds::new(), guard: EncryptionGuard::default() }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }

    pub fn tg(&self) -> u32 {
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
            out.push(Output::Send(self.cfg.reflector, Packet::Poll(self.call).encode()));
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
        if self.state == LinkState::Linking && matches!(p, Packet::Poll(_) | Packet::Data(_)) {
            self.state = LinkState::Linked;
            out.push(Output::Event(Event::Linked));
        }
        if let Packet::Data(mut f) = p {
            self.ids.assign(from, &mut f, now);
            match self.guard.check(*f) {
                Verdict::Pass(v) => out.extend(v.into_iter().map(|f| Output::Received(Box::new(f)))),
                Verdict::Hold => {}
                Verdict::Blocked(e) => out.extend(e.map(Output::Event)),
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
            let u = Packet::Unlink(self.call).encode();
            vec![Output::Send(self.cfg.reflector, u.clone()), Output::Send(self.cfg.reflector, u)]
        } else {
            vec![]
        };
        self.state = LinkState::Linking;
        out
    }
}
