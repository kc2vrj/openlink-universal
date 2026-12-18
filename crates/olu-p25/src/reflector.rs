//! P25 reflector (server) for one talkgroup. Gateways link and stay linked by polling (0xF0)
//! every few seconds; the reflector echoes each poll. One gateway talks at a time; its frames are
//! relayed unchanged to every other linked gateway and handed to the router. Frames routed in
//! from other systems are re-addressed to the reflector's talkgroup.

use crate::frame::{DataFrame, Packet};
use crate::{EncryptionGuard, Event, Output, StreamIds, Verdict};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ReflectorConfig {
    pub tg: u32,
    pub max_clients: usize,
    /// A gateway that has not polled for this long is dropped.
    pub client_timeout: Duration,
    /// The room is free again this long after the active talker's last frame.
    pub talker_timeout: Duration,
}

impl ReflectorConfig {
    pub fn new(tg: u32) -> ReflectorConfig {
        ReflectorConfig { tg, max_clients: 250, client_timeout: Duration::from_secs(30), talker_timeout: Duration::from_millis(1500) }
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
    guard: EncryptionGuard,
}

impl Reflector {
    pub fn new(cfg: ReflectorConfig) -> Reflector {
        Reflector { cfg, clients: HashMap::new(), talker: None, ids: StreamIds::new(), guard: EncryptionGuard::default() }
    }

    pub fn tg(&self) -> u32 {
        self.cfg.tg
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
            Packet::Poll(callsign) => {
                if let Some(c) = self.clients.get_mut(&from) {
                    c.last_heard = now;
                } else if self.clients.len() >= self.cfg.max_clients {
                    out.push(Output::Event(Event::LinkRejected { callsign: callsign.text(), reason: "reflector full".into() }));
                    return out;
                } else if !olu_core::net::address_has_room(self.clients.iter(), from) {
                    out.push(Output::Event(Event::LinkRejected { callsign: callsign.text(), reason: "too many clients from this address".into() }));
                    return out;
                } else {
                    self.clients.insert(from, LinkedGateway { callsign: callsign.text(), address: from, last_heard: now });
                    out.push(Output::Event(Event::GatewayLinked { callsign: callsign.text(), address: from.to_string() }));
                }
                out.push(Output::Send(from, data.to_vec()));
            }
            Packet::Unlink(_) => {
                if let Some(c) = self.clients.remove(&from) {
                    out.push(Output::Event(Event::GatewayUnlinked { callsign: c.callsign, reason: "gateway unlinked".into() }));
                }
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
                let id = f.stream_id;
                // The floor is taken while a call's records are held, so no other call starts
                // in that time.
                self.take_floor(&f, now);
                match self.guard.check(*f) {
                    Verdict::Pass(v) => {
                        for f in v {
                            out.extend(self.relay(&f, Some(from)));
                            out.push(Output::Received(Box::new(f)));
                        }
                    }
                    Verdict::Hold => {}
                    Verdict::Blocked(e) => {
                        if self.talker.is_some_and(|t| t.stream_id == id) {
                            self.talker = None;
                        }
                        out.extend(e.map(Output::Event));
                    }
                }
            }
        }
        out
    }

    /// A frame routed in from another system: re-addressed to this talkgroup and relayed to every
    /// linked gateway unless a local gateway holds the room.
    pub fn send_to_room(&mut self, f: &DataFrame, now: Instant) -> Vec<Output> {
        if self.busy(f.stream_id, now) {
            return vec![];
        }
        self.take_floor(f, now);
        let mut g = f.clone();
        g.set_group_destination(self.cfg.tg);
        self.relay(&g, None)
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
