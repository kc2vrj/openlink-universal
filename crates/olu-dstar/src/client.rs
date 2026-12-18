//! D-STAR reflector client (DExtra, DCS or DPlus): links one module of a remote reflector. A
//! DPlus reflector sends every module; the client keeps streams whose RPT2 names its module.

use crate::dsvt::DvFrame;
use crate::header::Call;
use crate::link::{Codec, Msg, Proto};
use crate::{dcs, dextra, dplus, Event, Output};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Station callsign, up to 7 characters.
    pub callsign: String,
    /// This station's own module letter.
    pub own_module: u8,
    pub reflector: SocketAddr,
    /// Reflector module to link.
    pub module: u8,
    /// The linked module plays the caller's transmission back with its original wire ID.
    pub echo_playback: bool,
    /// Reflector callsign for RPT2 (e.g. "XRF999"); learned from keepalives if unset.
    pub reflector_callsign: Option<String>,
    pub keepalive: Duration,
    pub link_timeout: Duration,
    pub proto: Proto,
}

impl ClientConfig {
    pub fn new(callsign: &str, own_module: u8, reflector: SocketAddr, module: u8) -> ClientConfig {
        ClientConfig { callsign: callsign.into(), own_module, reflector, module, echo_playback: false, reflector_callsign: None, keepalive: Duration::from_secs(3), link_timeout: Duration::from_secs(30), proto: Proto::DExtra }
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
    me: Call,
    state: LinkState,
    last_tx: Option<Instant>,
    last_rx: Option<Instant>,
    codec: Codec,
    /// DPlus: streams addressed to our module.
    accepted: HashSet<u16>,
    /// The stream that last ended. Some reflectors send a header copy just after the last frame;
    /// it must not reopen the stream.
    ended: Option<u16>,
}

impl Client {
    pub fn new(mut cfg: ClientConfig) -> Client {
        if cfg.proto == Proto::DPlus {
            cfg.keepalive = cfg.keepalive.min(Duration::from_secs(1));
        }
        let me = Call::with_module(&cfg.callsign, cfg.own_module);
        let codec = Codec::new(cfg.proto);
        Client { cfg, me, state: LinkState::Unlinked, last_tx: None, last_rx: None, codec, accepted: HashSet::new(), ended: None }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }

    pub fn reflector_callsign(&self) -> Option<&str> {
        self.cfg.reflector_callsign.as_deref()
    }

    fn link(&self) -> Output {
        Output::Send(self.cfg.reflector, self.codec.link(self.me, self.cfg.module, self.cfg.reflector_callsign.as_deref().unwrap_or("")))
    }

    /// Point the link at a new address (the reflector's hostname resolved differently). A link
    /// in progress or up is dropped; the next tick links again at the new address.
    pub fn set_reflector(&mut self, addr: SocketAddr) {
        if addr != self.cfg.reflector {
            self.cfg.reflector = addr;
            self.state = LinkState::Unlinked;
            self.last_tx = None;
            self.last_rx = None;
            self.accepted.clear();
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let since = |t: Option<Instant>| t.map(|t| now.duration_since(t));
        match self.state {
            LinkState::Linked => {
                if since(self.last_rx).is_none_or(|d| d > self.cfg.link_timeout) {
                    self.state = LinkState::Connecting;
                    out.push(Output::Event(Event::Unlinked { reason: "keepalive timeout".into() }));
                    out.push(self.link());
                    self.last_tx = Some(now);
                } else if since(self.last_tx).is_none_or(|d| d >= self.cfg.keepalive) {
                    out.push(Output::Send(self.cfg.reflector, self.codec.station_keepalive(&self.me, self.cfg.reflector_callsign.as_deref().unwrap_or(""), self.cfg.module)));
                    self.last_tx = Some(now);
                }
            }
            LinkState::Unlinked | LinkState::Connecting => {
                if since(self.last_tx).is_none_or(|d| d >= self.cfg.keepalive) {
                    self.state = LinkState::Connecting;
                    out.push(self.link());
                    self.last_tx = Some(now);
                }
            }
            LinkState::Rejected => {
                if since(self.last_tx).is_none_or(|d| d >= Duration::from_secs(60)) {
                    self.state = LinkState::Connecting;
                    out.push(self.link());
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
        // A replacement link can reuse the same UDP port. XLX confirms an unlink with
        // a blank-target NAK, and a delayed reply for another module can arrive here.
        if self.cfg.proto == Proto::Dcs && data.len() == 14 {
            match dcs::Packet::parse(data) {
                Some(dcs::Packet::Ack { call, target } | dcs::Packet::Nak { call, target })
                    if call == self.me && target == self.cfg.module => {}
                _ => return out,
            }
        }
        for m in self.codec.decode(from, data) {
            out.extend(self.handle_msg(m, now));
        }
        out
    }

    fn handle_msg(&mut self, m: Msg, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        match m {
            Msg::Connect if self.state == LinkState::Connecting && self.cfg.proto == Proto::DPlus => {
                out.push(Output::Send(self.cfg.reflector, self.codec.login(self.me)));
            }
            Msg::Ack if self.state == LinkState::Connecting => {
                self.state = LinkState::Linked;
                self.last_rx = Some(now);
                out.push(Output::Event(Event::Linked));
            }
            Msg::Nak => {
                self.state = LinkState::Rejected;
                out.push(Output::Event(Event::Unlinked { reason: "reflector refused the link (NAK)".into() }));
            }
            Msg::Disconnected | Msg::Unlink { .. } if self.state == LinkState::Linked => {
                self.state = LinkState::Unlinked;
                self.last_tx = Some(now);
                out.push(Output::Event(Event::Unlinked { reason: "reflector unlinked".into() }));
            }
            Msg::Keepalive { call } if self.state == LinkState::Linked => {
                self.last_rx = Some(now);
                if self.cfg.reflector_callsign.is_none() && call.is_plausible() {
                    self.cfg.reflector_callsign = Some(call.base());
                }
            }
            Msg::Dv(f) if self.state == LinkState::Linked => {
                self.last_rx = Some(now);
                let sid = f.stream_id();
                match &f {
                    DvFrame::Header { .. } if self.ended == Some(sid) => return out,
                    DvFrame::Header { .. } => self.ended = None,
                    _ if f.is_last() => self.ended = Some(sid),
                    _ => {}
                }
                if self.cfg.proto.all_modules() {
                    match &f {
                        DvFrame::Header { header, .. } if header.rpt2.module() == self.cfg.module => {
                            if self.accepted.len() > 64 {
                                self.accepted.clear();
                            }
                            self.accepted.insert(sid);
                        }
                        _ if self.accepted.contains(&sid) => {
                            if f.is_last() {
                                self.accepted.remove(&sid);
                            }
                        }
                        _ => return out,
                    }
                }
                out.push(Output::Received { module: self.cfg.module, frame: f });
            }
            _ => {}
        }
        out
    }

    /// Send a routed frame to the reflector. Headers are re-addressed: RPT1 is this station,
    /// RPT2 the reflector module.
    pub fn send_frame(&mut self, f: &DvFrame) -> Vec<Output> {
        if self.state != LinkState::Linked {
            return vec![];
        }
        let mut f = f.clone();
        if self.cfg.echo_playback {
            // Give the playback a distinct ID before sending it to the echo server.
            // Rotate the nonzero 16-bit IDs so header, voice and end stay together.
            let (DvFrame::Header { stream_id, .. } | DvFrame::Voice { stream_id, .. }) = &mut f;
            *stream_id = (u32::from(*stream_id) + 32767).rem_euclid(65535) as u16 + 1;
        }
        if let DvFrame::Header { header, .. } = &mut f {
            let Some(refl) = &self.cfg.reflector_callsign else {
                return vec![];
            };
            header.rpt1 = self.me;
            header.rpt2 = Call::with_module(refl, self.cfg.module);
            header.fix_crc();
        }
        self.codec.encode_dv(&f).map(|b| Output::Send(self.cfg.reflector, b)).into_iter().collect()
    }

    /// Check a reply on the retiring socket without processing voice or starting a new link.
    pub fn confirms_unlink(&self, data: &[u8], from: SocketAddr) -> bool {
        if from != self.cfg.reflector {
            return false;
        }
        match self.cfg.proto {
            Proto::Dcs => matches!(dcs::Packet::parse(data),
                Some(dcs::Packet::Nak { call, target: b' ' } | dcs::Packet::Unlink { call }) if call == self.me),
            Proto::DExtra => matches!(dextra::Packet::parse(data), Some(dextra::Packet::Disconnected)),
            Proto::DPlus => data == dplus::DISCONNECT,
        }
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        // The reflector may have accepted a pending request even if its ACK was lost.
        let unlink = matches!(self.state, LinkState::Linked | LinkState::Connecting);
        self.state = LinkState::Unlinked;
        if unlink {
            vec![Output::Send(self.cfg.reflector, self.codec.unlink(self.me))]
        } else {
            vec![]
        }
    }
}
