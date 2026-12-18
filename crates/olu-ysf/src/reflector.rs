//! YSF reflector (server): one room. Gateways link and stay linked by polling ("YSFP") every few
//! seconds; the reflector answers each poll. One gateway talks at a time; its frames are relayed
//! unchanged to every other linked gateway and handed to the router.

use crate::frame::{Callsign, DataFrame, Packet, Status};
use crate::{Event, Output, StreamIds};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ReflectorConfig {
    /// Name in status replies (16 characters max).
    pub name: String,
    /// Description in status replies (14 characters max).
    pub description: String,
    /// Text in poll replies (10 characters max).
    pub poll_name: String,
    pub max_clients: usize,
    /// A gateway that has not polled for this long is dropped.
    pub client_timeout: Duration,
    /// The room is free again this long after the active talker's last frame.
    pub talker_timeout: Duration,
    /// 5-digit status ID; None derives it from the name.
    pub id: Option<u32>,
}

impl ReflectorConfig {
    pub fn new(name: &str) -> ReflectorConfig {
        ReflectorConfig {
            name: name.into(),
            description: String::new(),
            poll_name: "OLU".into(),
            max_clients: 250,
            client_timeout: Duration::from_secs(60),
            talker_timeout: Duration::from_millis(1500),
            id: None,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkedGateway {
    pub callsign: String,
    pub address: SocketAddr,
    #[serde(skip)]
    last_heard: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Talker {
    stream_id: u32,
    last: Instant,
}

pub struct Reflector {
    cfg: ReflectorConfig,
    clients: HashMap<SocketAddr, LinkedGateway>,
    talker: Option<Talker>,
    ids: StreamIds,
}

/// One-at-a-time hash of the 16-byte name, used for the 5-digit status ID.
fn status_id(name: &str) -> u32 {
    let mut b = name.as_bytes().to_vec();
    b.resize(16, b' ');
    let mut h: u32 = 0;
    for x in b {
        h = h.wrapping_add(u32::from(x));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    h % 100_000
}

impl Reflector {
    pub fn new(cfg: ReflectorConfig) -> Reflector {
        Reflector { cfg, clients: HashMap::new(), talker: None, ids: StreamIds::new() }
    }

    pub fn clients(&self) -> impl Iterator<Item = &LinkedGateway> {
        self.clients.values()
    }

    fn busy(&self, stream_id: u32, now: Instant) -> bool {
        self.talker.is_some_and(|t| t.stream_id != stream_id && now.duration_since(t.last) < self.cfg.talker_timeout)
    }

    fn take_floor(&mut self, f: &DataFrame, now: Instant) {
        self.talker = if f.is_end() { None } else { Some(Talker { stream_id: f.stream_id, last: now }) };
    }

    fn relay(&self, f: &DataFrame, except: Option<SocketAddr>) -> Vec<Output> {
        let bytes = f.encode();
        self.clients.keys().filter(|a| Some(**a) != except).map(|&a| Output::Send(a, bytes.clone())).collect()
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let Some(p) = Packet::parse(data) else {
            return vec![];
        };
        let mut out = Vec::new();
        match p {
            Packet::Poll(call) => {
                if let Some(c) = self.clients.get_mut(&from) {
                    c.last_heard = now;
                } else if self.clients.len() >= self.cfg.max_clients {
                    out.push(Output::Event(Event::LinkRejected { callsign: call.text(), reason: "reflector full".into() }));
                    return out;
                } else if !olu_core::net::address_has_room(self.clients.iter(), from) {
                    out.push(Output::Event(Event::LinkRejected { callsign: call.text(), reason: "too many clients from this address".into() }));
                    return out;
                } else {
                    self.clients.insert(from, LinkedGateway { callsign: call.text(), address: from, last_heard: now });
                    out.push(Output::Event(Event::GatewayLinked { callsign: call.text(), address: from.to_string() }));
                }
                out.push(Output::Send(from, Packet::Poll(Callsign::new(&self.cfg.poll_name)).encode()));
            }
            Packet::Unlink(_) => {
                if let Some(c) = self.clients.remove(&from) {
                    out.push(Output::Event(Event::GatewayUnlinked { callsign: c.callsign, reason: "gateway unlinked".into() }));
                }
            }
            Packet::StatusRequest => {
                let st = Status { id: self.cfg.id.unwrap_or_else(|| status_id(&self.cfg.name)), name: self.cfg.name.clone(), description: self.cfg.description.clone(), count: self.clients.len() as u32 };
                out.push(Output::Send(from, Packet::StatusReply(st).encode()));
            }
            Packet::Data(mut f) => {
                let Some(c) = self.clients.get_mut(&from) else {
                    return out;
                };
                c.last_heard = now;
                self.ids.assign(from, &mut f, now);
                if self.busy(f.stream_id, now) {
                    return out;
                }
                self.take_floor(&f, now);
                out.extend(self.relay(&f, Some(from)));
                out.push(Output::Received(f));
            }
            Packet::Options { .. } | Packet::StatusReply(_) | Packet::Ignored(_) => {}
        }
        out
    }

    /// A frame routed in from another system: relay to every linked gateway unless a local
    /// gateway holds the room.
    pub fn send_to_room(&mut self, f: &DataFrame, now: Instant) -> Vec<Output> {
        if self.busy(f.stream_id, now) {
            return vec![];
        }
        self.take_floor(f, now);
        self.relay(f, None)
    }

    /// Call about once a second: drops gateways that stopped polling.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let timeout = self.cfg.client_timeout;
        let dead: Vec<SocketAddr> = self.clients.values().filter(|c| now.duration_since(c.last_heard) > timeout).map(|c| c.address).collect();
        let mut out = Vec::new();
        for a in dead {
            let c = self.clients.remove(&a).expect("listed");
            out.push(Output::Event(Event::GatewayUnlinked { callsign: c.callsign, reason: "poll timeout".into() }));
        }
        if self.talker.is_some_and(|t| now.duration_since(t.last) >= self.cfg.talker_timeout) {
            self.talker = None;
        }
        out
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    fn status(cfg: ReflectorConfig) -> Vec<u8> {
        let mut r = Reflector::new(cfg);
        let from: SocketAddr = "127.0.0.1:42013".parse().unwrap();
        match r.handle(b"YSFS", from, Instant::now()).pop() {
            Some(Output::Send(a, b)) if a == from => b,
            o => panic!("no status reply: {o:?}"),
        }
    }

    #[test]
    fn status_reports_the_listed_id_when_set() {
        let mut c = ReflectorConfig::new("US-NC 440");
        c.description = "Linked System".into();
        c.id = Some(12345);
        let b = status(c);
        assert_eq!(&b[..9], b"YSFS12345");
        assert_eq!(&b[9..25], b"US-NC 440       ");
        assert_eq!(&b[25..39], b"Linked System ");
        // Unset: the ID comes from the name, as before.
        let b = status(ReflectorConfig::new("US-NC 440"));
        assert_eq!(&b[4..9], format!("{:05}", status_id("US-NC 440")).as_bytes());
    }
}
