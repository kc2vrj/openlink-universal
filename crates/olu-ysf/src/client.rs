//! YSF reflector client: links like a gateway by polling a reflector, and exchanges data frames.

use crate::frame::{Callsign, DataFrame, Packet};
use crate::{Event, Output, StreamIds};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub callsign: String,
    pub reflector: SocketAddr,
    pub options: Option<String>,
    pub poll_interval: Duration,
    /// Unlinked after this long without hearing from the reflector.
    pub link_timeout: Duration,
}

impl ClientConfig {
    pub fn new(callsign: &str, reflector: SocketAddr) -> ClientConfig {
        ClientConfig { callsign: callsign.into(), reflector, options: None, poll_interval: Duration::from_secs(5), link_timeout: Duration::from_secs(60) }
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
    reflector_name: String,
    ids: StreamIds,
    counter: u8,
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Client {
        let call = Callsign::new(&cfg.callsign);
        Client { cfg, call, state: LinkState::Linking, last_poll: None, last_rx: None, reflector_name: String::new(), ids: StreamIds::new(), counter: 0 }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }

    pub fn reflector_name(&self) -> &str {
        &self.reflector_name
    }

    fn poll(&self) -> Vec<Output> {
        vec![Output::Send(self.cfg.reflector, Packet::Poll(self.call).encode())]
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
            out.extend(self.poll());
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
        match p {
            Packet::Poll(name) => {
                if self.state == LinkState::Linking {
                    self.state = LinkState::Linked;
                    self.reflector_name = name.text();
                    out.push(Output::Event(Event::Linked { reflector: name.text() }));
                    if let Some(o) = &self.cfg.options {
                        out.push(Output::Send(from, Packet::Options { callsign: self.call, options: o.clone() }.encode()));
                    }
                }
            }
            Packet::Data(mut f) if self.state == LinkState::Linked => {
                self.ids.assign(from, &mut f, now);
                out.push(Output::Received(f));
            }
            _ => {}
        }
        out
    }

    /// Send a routed frame to the reflector with this link's callsign as the gateway.
    pub fn send_frame(&mut self, f: &DataFrame) -> Vec<Output> {
        if self.state != LinkState::Linked {
            return vec![];
        }
        let mut g = f.clone();
        g.gateway = self.call;
        g.counter = self.counter;
        self.counter = if g.eot { 0 } else { (self.counter + 1) & 0x7F };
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
