//! M17 reflector (server). Clients link to a module with CONN (or LSTN for listen-only) and are
//! kept alive with PING/PONG. A module carries one stream at a time; frames are relayed to the
//! other clients on the module and handed to the router.

use crate::address::Address;
use crate::frame::{DataType, Packet, StreamFrame};
use crate::{Event, Output};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ReflectorConfig {
    /// Reflector callsign sent in PING, e.g. "M17-OLU".
    pub callsign: Address,
    pub modules: Vec<char>,
    pub max_clients: usize,
    pub ping_interval: Duration,
    pub client_timeout: Duration,
    /// A module is free again this long after the last frame of an unterminated stream.
    pub stream_timeout: Duration,
}

impl ReflectorConfig {
    pub fn new(callsign: Address, modules: Vec<char>) -> ReflectorConfig {
        ReflectorConfig {
            callsign,
            modules,
            max_clients: 250,
            ping_interval: Duration::from_secs(3),
            client_timeout: Duration::from_secs(30),
            stream_timeout: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkedClient {
    pub callsign: String,
    pub address: SocketAddr,
    pub module: char,
    pub listen_only: bool,
    #[serde(skip)]
    callsign_addr: Address,
    #[serde(skip)]
    last_heard: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Active {
    stream_id: u16,
    last: Instant,
}

pub struct Reflector {
    cfg: ReflectorConfig,
    clients: HashMap<SocketAddr, LinkedClient>,
    active: HashMap<char, Active>,
    last_ping: Option<Instant>,
}

impl Reflector {
    pub fn new(cfg: ReflectorConfig) -> Reflector {
        Reflector { cfg, clients: HashMap::new(), active: HashMap::new(), last_ping: None }
    }

    pub fn clients(&self) -> impl Iterator<Item = &LinkedClient> {
        self.clients.values()
    }

    fn module_busy(&self, module: char, stream_id: u16, now: Instant) -> bool {
        self.active.get(&module).is_some_and(|a| a.stream_id != stream_id && now.duration_since(a.last) < self.cfg.stream_timeout)
    }

    fn fan_out(&self, module: char, f: &StreamFrame, except: Option<SocketAddr>) -> Vec<Output> {
        self.clients
            .values()
            .filter(|c| c.module == module && Some(c.address) != except)
            .map(|c| {
                let mut g = f.clone();
                g.lsf.dst = c.callsign_addr;
                Output::Send(c.address, g.encode())
            })
            .collect()
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let Ok(pkt) = Packet::parse(data) else {
            return vec![];
        };
        let mut out = Vec::new();
        match pkt {
            Packet::Conn { callsign, module } | Packet::Lstn { callsign, module } => {
                let listen_only = &data[..4] == b"LSTN";
                let reason = if !callsign.is_valid_source() {
                    Some("invalid callsign")
                } else if !self.cfg.modules.contains(&module) {
                    Some("no such module")
                } else if !self.clients.contains_key(&from) && self.clients.len() >= self.cfg.max_clients {
                    Some("reflector full")
                } else if !self.clients.contains_key(&from) && !olu_core::net::address_has_room(self.clients.iter(), from) {
                    Some("too many clients from this address")
                } else {
                    None
                };
                if let Some(r) = reason {
                    out.push(Output::Send(from, Packet::Nack.encode()));
                    out.push(Output::Event(Event::LinkRejected { callsign: callsign.to_string(), reason: r.into() }));
                } else {
                    self.clients.insert(
                        from,
                        LinkedClient { callsign: callsign.to_string(), address: from, module, listen_only, callsign_addr: callsign, last_heard: now },
                    );
                    out.push(Output::Send(from, Packet::Ackn.encode()));
                    out.push(Output::Event(Event::ClientLinked { callsign: callsign.to_string(), module, listen_only }));
                }
            }
            Packet::Pong { callsign } => {
                if let Some(c) = self.clients.get_mut(&from) {
                    if c.callsign_addr == callsign {
                        c.last_heard = now;
                    }
                }
            }
            Packet::Disc { .. } => {
                if let Some(c) = self.clients.remove(&from) {
                    out.push(Output::Send(from, Packet::Disc { callsign: None }.encode()));
                    out.push(Output::Event(Event::ClientUnlinked { callsign: c.callsign, reason: "client unlinked".into() }));
                }
            }
            Packet::Stream(f) => {
                let Some(c) = self.clients.get_mut(&from) else {
                    return out;
                };
                c.last_heard = now;
                if c.listen_only {
                    return out;
                }
                let module = c.module;
                if let Some(reason) = reject_reason(&f) {
                    out.push(Output::Event(Event::Dropped { reason: reason.into() }));
                    return out;
                }
                if self.module_busy(module, f.stream_id, now) {
                    return out;
                }
                if f.is_last() {
                    self.active.remove(&module);
                } else {
                    self.active.insert(module, Active { stream_id: f.stream_id, last: now });
                }
                out.extend(self.fan_out(module, &f, Some(from)));
                out.push(Output::Received { module, frame: f });
            }
            Packet::Ackn | Packet::Nack | Packet::Ping { .. } => {}
        }
        out
    }

    /// A frame routed in from another system: send it to every client on `module`, unless the
    /// module is busy with a different stream.
    pub fn send_to_module(&mut self, module: char, f: &StreamFrame, now: Instant) -> Vec<Output> {
        if !self.cfg.modules.contains(&module) || self.module_busy(module, f.stream_id, now) {
            return vec![];
        }
        if f.is_last() {
            self.active.remove(&module);
        } else {
            self.active.insert(module, Active { stream_id: f.stream_id, last: now });
        }
        self.fan_out(module, f, None)
    }

    /// Call about once a second: keepalives, client timeouts, stale streams.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.last_ping.is_none_or(|t| now.duration_since(t) >= self.cfg.ping_interval) {
            self.last_ping = Some(now);
            let ping = Packet::Ping { callsign: self.cfg.callsign }.encode();
            for c in self.clients.values() {
                out.push(Output::Send(c.address, ping.clone()));
            }
        }
        let timeout = self.cfg.client_timeout;
        let dead: Vec<SocketAddr> = self.clients.values().filter(|c| now.duration_since(c.last_heard) > timeout).map(|c| c.address).collect();
        for a in dead {
            let c = self.clients.remove(&a).expect("listed");
            out.push(Output::Send(a, Packet::Disc { callsign: None }.encode()));
            out.push(Output::Event(Event::ClientUnlinked { callsign: c.callsign, reason: "keepalive timeout".into() }));
        }
        let st = self.cfg.stream_timeout;
        self.active.retain(|_, a| now.duration_since(a.last) < st);
        out
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = self.clients.keys().map(|&a| Output::Send(a, Packet::Disc { callsign: None }.encode())).collect();
        self.clients.clear();
        out
    }
}

/// Encrypted, non-stream and non-voice frames are not relayed.
pub fn reject_reason(f: &StreamFrame) -> Option<&'static str> {
    let t = f.lsf.type_field;
    if !t.is_stream() {
        Some("not a stream frame")
    } else if t.encryption() != 0 {
        Some("encrypted stream")
    } else if !matches!(t.data_type(), DataType::Voice3200 | DataType::VoiceData1600) {
        Some("not a voice stream")
    } else if !f.lsf.src.is_valid_source() {
        Some("invalid source address")
    } else {
        None
    }
}
