//! D-STAR reflector (server) speaking DExtra, DCS or DPlus. DPlus stations receive every
//! module and talk on the module named in their header's RPT2. Stations link to a module; the reflector polls every few seconds
//! and drops silent stations. A module carries one stream at a time. Outgoing headers name the
//! reflector module in RPT2, with the CRC recomputed. Incoming header CRCs are not enforced:
//! some reflectors forward stale or zero CRCs after rewriting fields, and UDP already checks the
//! datagram.

use crate::dsvt::DvFrame;
use crate::header::Call;
use crate::link::{Codec, Msg, Proto};
use crate::{Event, Output};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ReflectorConfig {
    /// Reflector callsign, up to 7 characters (e.g. "XRF999").
    pub callsign: String,
    pub modules: Vec<u8>,
    pub max_clients: usize,
    pub keepalive: Duration,
    pub client_timeout: Duration,
    pub stream_timeout: Duration,
    pub proto: Proto,
}

impl ReflectorConfig {
    pub fn new(callsign: &str, modules: &[u8]) -> ReflectorConfig {
        ReflectorConfig {
            callsign: callsign.into(),
            modules: modules.to_vec(),
            max_clients: 250,
            keepalive: Duration::from_secs(3),
            client_timeout: Duration::from_secs(30),
            stream_timeout: Duration::from_secs(1),
            proto: Proto::DExtra,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkedStation {
    pub callsign: String,
    pub address: SocketAddr,
    pub module: char,
    #[serde(skip)]
    last_heard: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Active {
    stream_id: u16,
    from: Option<SocketAddr>,
    last: Instant,
}

pub struct Reflector {
    cfg: ReflectorConfig,
    clients: HashMap<SocketAddr, LinkedStation>,
    active: HashMap<u8, Active>,
    last_keepalive: Option<Instant>,
    codec: Codec,
    /// Station callsign (with module) per address, for DCS keepalives and replies.
    calls: HashMap<SocketAddr, Call>,
    /// DCS: the reflector name a station linked to, when it is another accepted name for this
    /// reflector (e.g. XLX999 for DCS999); replies to that station use it.
    names: HashMap<SocketAddr, String>,
}

/// Prefixes under which a reflector numbered NNN is also known (an XLX reflector answers as
/// XLXNNN, DCSNNN, XRFNNN and REFNNN).
const ALIAS_PREFIXES: [&str; 4] = ["XLX", "DCS", "XRF", "REF"];

/// `asked` if it is this reflector under another accepted name: one of ALIAS_PREFIXES and the
/// same three-character number.
fn alias(own: &str, asked: &Call) -> Option<String> {
    let own = own.trim();
    // The callsign is the first 7 bytes; some gateways put the module letter in the 8th.
    let asked = Call::from_slice(&[&asked.0[..7], b" "].concat()).text();
    let asked = asked.trim();
    if own.len() != 6 || asked.len() != 6 || asked == own || !ALIAS_PREFIXES.contains(&&own[..3]) {
        return None;
    }
    (ALIAS_PREFIXES.contains(&&asked[..3]) && asked[3..] == own[3..]).then(|| asked.to_string())
}

impl Reflector {
    pub fn new(mut cfg: ReflectorConfig) -> Reflector {
        if cfg.proto == Proto::DPlus {
            cfg.keepalive = cfg.keepalive.min(Duration::from_secs(1));
        }
        let codec = Codec::new(cfg.proto);
        Reflector { cfg, clients: HashMap::new(), active: HashMap::new(), last_keepalive: None, codec, calls: HashMap::new(), names: HashMap::new() }
    }

    pub fn clients(&self) -> impl Iterator<Item = &LinkedStation> {
        self.clients.values()
    }

    pub fn linked_station(&self, address: SocketAddr) -> Option<&LinkedStation> {
        self.clients.get(&address)
    }

    /// May `stream_id` (from `from`, or the router when None) use `module` now?
    fn claim(&mut self, module: u8, f: &DvFrame, from: Option<SocketAddr>, now: Instant) -> bool {
        let sid = f.stream_id();
        match self.active.get_mut(&module) {
            Some(a) if a.stream_id == sid && a.from == from => a.last = now,
            Some(a) if now.duration_since(a.last) < self.cfg.stream_timeout => return false,
            _ => {
                // A stream may only start with its header.
                if !matches!(f, DvFrame::Header { .. }) {
                    return false;
                }
                self.active.insert(module, Active { stream_id: sid, from, last: now });
            }
        }
        if f.is_last() {
            self.active.remove(&module);
        }
        true
    }

    fn fan_out(&mut self, module: u8, f: &DvFrame, except: Option<SocketAddr>) -> Vec<Output> {
        let mut f = f.clone();
        if let DvFrame::Header { header, .. } = &mut f {
            header.rpt2 = Call::with_module(&self.cfg.callsign, module);
            header.fix_crc();
        }
        let Some(bytes) = self.codec.encode_dv(&f) else {
            return vec![];
        };
        let all = self.cfg.proto.all_modules();
        let dcs = self.cfg.proto == Proto::Dcs && bytes.len() == crate::dcs::VOICE_LEN;
        self.clients
            .values()
            .filter(|c| (all || c.module as u8 == module) && Some(c.address) != except)
            .map(|c| match self.names.get(&c.address) {
                // RPT2 (bytes 7..15 of a DCS voice packet) names the reflector and module.
                Some(n) if dcs => {
                    let mut b = bytes.clone();
                    b[7..14].copy_from_slice(&Call::new(n).0[..7]);
                    Output::Send(c.address, b)
                }
                _ => Output::Send(c.address, bytes.clone()),
            })
            .collect()
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        for m in self.codec.decode(from, data) {
            out.extend(self.handle_msg(m, from, now));
        }
        out
    }

    fn handle_msg(&mut self, m: Msg, from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        match m {
            Msg::Connect => {
                if self.cfg.proto == Proto::DPlus {
                    out.push(Output::Send(from, self.codec.connect_reply()));
                }
            }
            Msg::Link { call, target, reflector } => {
                let reason = if !call.is_plausible() {
                    Some("invalid callsign")
                } else if !self.cfg.proto.all_modules() && !self.cfg.modules.contains(&target) {
                    Some("no such module")
                } else if !self.clients.contains_key(&from) && self.clients.len() >= self.cfg.max_clients {
                    Some("reflector full")
                } else if !self.clients.contains_key(&from) && !olu_core::net::address_has_room(self.clients.iter(), from) {
                    Some("too many clients from this address")
                } else {
                    None
                };
                if let Some(r) = reason {
                    out.push(Output::Send(from, self.codec.ack(call, target, false)));
                    out.push(Output::Event(Event::LinkRejected { callsign: call.text(), reason: r.into() }));
                } else {
                    self.clients.insert(from, LinkedStation { callsign: call.text(), address: from, module: target as char, last_heard: now });
                    self.calls.insert(from, call);
                    match reflector.as_ref().and_then(|r| alias(&self.cfg.callsign, r)) {
                        Some(n) => {
                            self.names.insert(from, n);
                        }
                        None => {
                            self.names.remove(&from);
                        }
                    }
                    out.push(Output::Send(from, self.codec.ack(call, target, true)));
                    out.push(Output::Event(Event::ClientLinked { callsign: call.text(), module: target as char }));
                }
            }
            Msg::Unlink { call } => {
                if let Some(c) = self.clients.remove(&from) {
                    self.calls.remove(&from);
                    self.names.remove(&from);
                    self.codec.forget(from);
                    out.push(Output::Send(from, self.codec.unlinked(call)));
                    out.push(Output::Event(Event::ClientUnlinked { callsign: c.callsign, reason: "station unlinked".into() }));
                }
            }
            Msg::Keepalive { .. } => {
                if let Some(c) = self.clients.get_mut(&from) {
                    c.last_heard = now;
                }
            }
            Msg::Dv(f) => {
                let Some(c) = self.clients.get_mut(&from) else {
                    return out;
                };
                c.last_heard = now;
                if self.cfg.proto.all_modules() {
                    if let DvFrame::Header { header, .. } = &f {
                        let m = header.rpt2.module();
                        if !self.cfg.modules.contains(&m) {
                            return out;
                        }
                        c.module = m as char;
                    }
                }
                let module = c.module as u8;
                if !self.cfg.modules.contains(&module) {
                    return out;
                }
                if !self.claim(module, &f, Some(from), now) {
                    return out;
                }
                out.extend(self.fan_out(module, &f, Some(from)));
                out.push(Output::Received { module, frame: f });
            }
            Msg::Ack | Msg::Nak | Msg::Disconnected => {}
        }
        out
    }

    pub fn send_to_module(&mut self, module: u8, f: &DvFrame, now: Instant) -> Vec<Output> {
        if !self.cfg.modules.contains(&module) || !self.claim(module, f, None, now) {
            return vec![];
        }
        self.fan_out(module, f, None)
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.last_keepalive.is_none_or(|t| now.duration_since(t) >= self.cfg.keepalive) {
            self.last_keepalive = Some(now);
            for c in self.clients.values() {
                let call = self.calls.get(&c.address).copied().unwrap_or_else(|| Call::new(&c.callsign));
                let name = self.names.get(&c.address).unwrap_or(&self.cfg.callsign);
                out.push(Output::Send(c.address, self.codec.reflector_keepalive(name, c.module as u8, &call)));
            }
        }
        let timeout = self.cfg.client_timeout;
        let dead: Vec<SocketAddr> = self.clients.values().filter(|c| now.duration_since(c.last_heard) > timeout).map(|c| c.address).collect();
        for a in dead {
            let c = self.clients.remove(&a).expect("listed");
            self.calls.remove(&a);
            self.names.remove(&a);
            self.codec.forget(a);
            out.push(Output::Event(Event::ClientUnlinked { callsign: c.callsign, reason: "keepalive timeout".into() }));
        }
        let st = self.cfg.stream_timeout;
        self.active.retain(|_, a| now.duration_since(a.last) < st);
        out
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let out = self
            .clients
            .values()
            .map(|c| {
                let call = self.calls.get(&c.address).copied().unwrap_or_else(|| Call::with_module(&self.cfg.callsign, c.module as u8));
                Output::Send(c.address, self.codec.unlink(call))
            })
            .collect();
        self.calls.clear();
        self.names.clear();
        self.clients.clear();
        out
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use crate::dcs;

    #[test]
    fn accepted_names() {
        let a = |asked: &str| alias("DCS999", &Call::new(asked));
        assert_eq!(a("XLX999"), Some("XLX999".into()));
        assert_eq!(alias("DCS999", &Call::from_slice(b"XLX999 C")), Some("XLX999".into()), "module letter in byte 8");
        assert_eq!(a("REF999"), Some("REF999".into()));
        assert_eq!(a("DCS999"), None, "its own name needs no alias");
        assert_eq!(a("XLX998"), None, "another number");
        assert_eq!(a("ABC999"), None, "unknown prefix");
        assert_eq!(alias("MYREFL", &Call::new("XLX999")), None, "only for NNN-style names");
    }

    fn station(asked: &str) -> (Reflector, SocketAddr) {
        let mut cfg = ReflectorConfig::new("DCS999", b"ABC");
        cfg.proto = Proto::Dcs;
        let mut r = Reflector::new(cfg);
        let from: SocketAddr = "192.0.2.5:30051".parse().unwrap();
        let mut c = Call::new("N0CALL");
        c.0[7] = b'B';
        let link = dcs::Packet::Link { call: c, target: b'C', reflector: Call::new(asked) }.encode();
        let out = r.handle(&link, from, Instant::now());
        assert!(out.iter().any(|o| matches!(o, Output::Event(Event::ClientLinked { .. }))));
        (r, from)
    }

    #[test]
    fn replies_use_the_name_the_station_linked_to() {
        for (asked, want) in [("XLX999", b"XLX999 "), ("DCS999", b"DCS999 ")] {
            let (mut r, from) = station(asked);
            // Keepalive: reflector (7) + module first.
            let ka = r.tick(Instant::now());
            let b = ka.iter().find_map(|o| match o { Output::Send(a, b) if *a == from => Some(b.clone()), _ => None }).unwrap();
            assert_eq!(&b[..7], want, "keepalive for {asked}");
            // Voice from the network: RPT2 in every DCS voice packet.
            let h = crate::header::Header { flags: [0; 3], rpt2: Call::new("DCS999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new("N0CALL"), suffix: *b"    ", crc: [0, 0] };
            let hdr = DvFrame::Header { stream_id: 7, header: Box::new(h) };
            assert!(r.send_to_module(b'C', &hdr, Instant::now()).is_empty(), "DCS sends the header with the voice");
            let v = DvFrame::Voice { stream_id: 7, seq: 0, ambe: [0; 9], data: [0; 3] };
            let out = r.send_to_module(b'C', &v, Instant::now());
            let b = out.iter().find_map(|o| match o { Output::Send(a, b) if *a == from => Some(b.clone()), _ => None }).unwrap();
            assert_eq!(&b[7..14], want, "voice for {asked}");
            assert_eq!(b[14], b'C');
        }
    }
}

