//! EchoLink conference: admits stations, mixes their voice, exchanges audio with the bridge and
//! links out to other nodes. The conference is a pure state machine; the system task at the end
//! does the socket work.

use crate::bump;
use crate::eldir::{DirState, SharedDir};
use crate::guard::Socket;
use crate::hub::{Mixer, BRIDGE};
use crate::pass::PassMsg;
use crate::status::{LastHeard, Shared};
use olu_codec::gsm::{Decoder, Encoder};
use olu_core::PcmFrame;
use olu_echolink::directory::Entry;
use olu_echolink::packet::{self, Control, Text, Voice};
use olu_echolink::wild;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

const CONTROL_PORT: u16 = 5199;
const VOICE_PORT: u16 = 5198;
/// Heartbeat (our SDES) to every station this often; a station's missed heartbeats count in it.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// A refused caller is answered (and logged) at most this often per address.
const REFRESH_GAP: Duration = Duration::from_secs(10);
/// A caller the directory does not list yet (it may have logged in seconds ago) is held this long
/// before it is refused, and the directory asked for a fresh list every `REASK` meanwhile.
const HOLD: Duration = Duration::from_secs(30);
const REASK: Duration = Duration::from_secs(6);
/// A station silent for this long (two heartbeats missed) gives its address up to another callsign
/// calling from there; a caller silent for this long has stopped waiting for the address.
const YIELD: Duration = Duration::from_secs(25);
/// Kept links that are down are dialled again this often; a dial unanswered this long lapses.
const REDIAL: Duration = Duration::from_secs(30);
/// How often connected stations are checked for a link through another system here.
const LOOP_CHECK_EVERY: Duration = Duration::from_secs(1);
/// The talker keeps the floor until it has sent nothing for this long.
const TALK_HOLD: Duration = Duration::from_secs(1);
/// A station that has sent nothing for this long, with nothing left to play, ends its over.
const QUIET: Duration = Duration::from_millis(400);
/// Frames buffered per station before play-out starts (two voice packets, for internet jitter).
const PLAYOUT_FRAMES: usize = 8;
/// Most frames buffered per station; older ones are dropped (it runs fast).
const MAX_QUEUE: usize = 16;
/// Most bridge frames waiting for the next tick.
const BRIDGE_QUEUE: usize = 5;
const FRAME_SAMPLES: usize = 160;
/// Most callers held, and most addresses remembered as recently refused. While that many are, further callers are
/// ignored without a reply, so a flood from spoofed addresses gets bounded replies and memory.
const MAX_REFUSED: usize = 1024;
/// Longest station name, or callsign or chat text in a log line, taken from the network.
const TEXT_MAX: usize = 40;

/// Network-supplied text made safe to log and to show to others: no control characters, at
/// most `max` characters.
fn clean(t: &str, max: usize) -> String {
    t.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The conference's settings.
#[derive(Debug, Clone)]
pub(crate) struct ElSetup {
    pub callsign: String,
    pub sysop_name: String,
    pub max_stations: usize,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// Node numbers or callsigns kept linked.
    pub links: Vec<String>,
    pub welcome: String,
    /// Heartbeat intervals without one before a station is dropped.
    pub rtcp_timeout: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Port {
    Control,
    Voice,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ElOut {
    /// A datagram for the given port's socket.
    Send(Port, SocketAddr, Vec<u8>),
    /// Station audio for the bridge.
    ToBridge(PcmFrame),
    /// Ask the directory for a fresh list (a caller may have logged in since the last one).
    Refresh,
    /// A voice-port packet from an address that is not a station.
    Denied,
}

/// Nodes and conferences can be kept linked; app and PC users cannot.
pub(crate) fn pinnable(callsign: &str) -> bool {
    let c = callsign.to_ascii_uppercase();
    c.ends_with("-L") || c.ends_with("-R") || (c.len() > 2 && c.starts_with('*') && c.ends_with('*'))
}

fn control_addr(ip: IpAddr) -> SocketAddr {
    SocketAddr::new(ip, CONTROL_PORT)
}

fn voice_addr(ip: IpAddr) -> SocketAddr {
    SocketAddr::new(ip, VOICE_PORT)
}

fn to_pcm(s: &[i16]) -> Vec<u8> {
    s.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn from_pcm(b: &[u8]) -> Vec<i16> {
    b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
}

struct Station {
    callsign: String,
    name: String,
    node: u32,
    inbound: bool,
    since_unix_ms: u128,
    /// Last SDES from it.
    heard: Instant,
    /// Last voice packet from it.
    voice_at: Option<Instant>,
    decoder: Decoder,
    /// Decoded 20 ms frames waiting to be mixed.
    queue: VecDeque<Vec<u8>>,
    playing: bool,
    encoder: Encoder,
    /// GSM frames waiting to fill the next voice packet to it.
    pending: Vec<[u8; 33]>,
    seq: u16,
}

/// A link we dialled whose SDES has not come back yet.
struct Dial {
    callsign: String,
    node: u32,
    /// When it was sent; `None` until the next tick sends it.
    at: Option<Instant>,
}

/// A caller the directory does not list yet.
struct Held {
    name: String,
    since: Instant,
    /// When the directory was last asked for a fresh list for it.
    asked: Instant,
    /// Last SDES from it.
    heard: Instant,
}

pub(crate) struct Conference {
    setup: ElSetup,
    dir: SharedDir,
    busy_elsewhere: Box<dyn Fn(u32) -> Option<String> + Send>,
    stations: BTreeMap<IpAddr, Station>,
    dials: HashMap<IpAddr, Dial>,
    /// Kept links, and when each was last dialled.
    dialled: HashMap<String, Instant>,
    /// Kept links already logged as not dialled (this node itself, or a personal station).
    skipped: HashSet<String>,
    /// Addresses refused lately, and when: each is answered once per `REFRESH_GAP`.
    refused: HashMap<IpAddr, Instant>,
    /// Callers waiting to be listed, by address and callsign (a relay has many at one address).
    held: BTreeMap<(IpAddr, String), Held>,
    heartbeat_at: Option<Instant>,
    loop_check_at: Option<Instant>,
    bridge_queue: VecDeque<Vec<u8>>,
    mixer: Mixer,
    /// The stream to the bridge: id and who it is credited to.
    to_bridge: Option<(u32, String)>,
    talker: Option<IpAddr>,
    last_talker: Option<String>,
    ssrc: u32,
    rx_voice: u64,
    tx_voice: u64,
}

impl Conference {
    pub(crate) fn new(setup: ElSetup, dir: SharedDir, busy_elsewhere: Box<dyn Fn(u32) -> Option<String> + Send>) -> Conference {
        Conference {
            setup,
            dir,
            busy_elsewhere,
            stations: BTreeMap::new(),
            dials: HashMap::new(),
            dialled: HashMap::new(),
            skipped: HashSet::new(),
            refused: HashMap::new(),
            held: BTreeMap::new(),
            heartbeat_at: None,
            loop_check_at: None,
            bridge_queue: VecDeque::new(),
            mixer: Mixer::default(),
            to_bridge: None,
            talker: None,
            last_talker: None,
            ssrc: rand::random(),
            rx_voice: 0,
            tx_voice: 0,
        }
    }

    fn our_sdes(&self) -> Vec<u8> {
        packet::sdes(&self.setup.callsign, &self.setup.sysop_name, None)
    }

    fn lookup(&self, f: impl FnOnce(&olu_echolink::directory::Directory) -> Option<Entry>) -> Option<Entry> {
        let d = self.dir.read().unwrap_or_else(|e| e.into_inner());
        f(&d)
    }

    /// The info text every station is shown: the welcome and who is connected.
    fn info(&self) -> Vec<u8> {
        let mut lines = Vec::new();
        if !self.setup.welcome.is_empty() {
            lines.push(self.setup.welcome.clone());
            lines.push(String::new());
        }
        lines.push(format!("Connected to {}:", self.setup.callsign));
        for s in self.stations.values() {
            lines.push(if s.name.is_empty() { s.callsign.clone() } else { format!("{} {}", s.callsign, s.name) });
        }
        packet::info(&lines)
    }

    /// The station list, to every station.
    fn announce(&self) -> Vec<ElOut> {
        let info = self.info();
        self.stations.keys().map(|ip| ElOut::Send(Port::Voice, voice_addr(*ip), info.clone())).collect()
    }

    /// Whether `ip` may be answered now: once per `REFRESH_GAP`, and only while fewer than
    /// `MAX_REFUSED` addresses are remembered. Marks it answered.
    fn answer_refused(&mut self, ip: IpAddr, now: Instant) -> bool {
        if self.refused.get(&ip).is_some_and(|t| now.duration_since(*t) < REFRESH_GAP) {
            return false;
        }
        if self.refused.len() >= MAX_REFUSED {
            self.refused.retain(|_, t| now.duration_since(*t) < REFRESH_GAP);
            if self.refused.len() >= MAX_REFUSED {
                return false;
            }
        }
        self.refused.insert(ip, now);
        true
    }

    /// A BYE for a refused caller, and a log line; at most once per address per `REFRESH_GAP`.
    fn refuse(&mut self, ip: IpAddr, callsign: &str, reason: &str, now: Instant) -> Vec<ElOut> {
        if !self.answer_refused(ip, now) {
            return vec![];
        }
        tracing::info!(callsign = %clean(callsign, TEXT_MAX), %ip, reason, "EchoLink station refused");
        vec![ElOut::Send(Port::Control, control_addr(ip), packet::bye(reason))]
    }

    /// Whether `e` is this node itself (by callsign, or by our node number once listed).
    fn is_self(&self, e: &Entry) -> bool {
        e.callsign.eq_ignore_ascii_case(&self.setup.callsign) || self.own_node().is_some_and(|n| n == e.node)
    }

    fn own_node(&self) -> Option<u32> {
        self.lookup(|d| d.by_callsign(&self.setup.callsign).cloned()).map(|e| e.node)
    }

    /// Why `callsign` may not join (it is not yet a station), if it may not.
    fn full_or_busy(&self, node: u32) -> Option<String> {
        if self.stations.len() >= self.setup.max_stations {
            return Some("the conference is full".into());
        }
        (self.busy_elsewhere)(node).map(|sys| format!("already linked here through {sys}"))
    }

    /// Add a station, greet it and tell the others.
    fn admit(&mut self, ip: IpAddr, callsign: String, name: String, node: u32, inbound: bool, now: Instant) -> Vec<ElOut> {
        tracing::info!(callsign = %callsign, %ip, node, inbound, "EchoLink station connected");
        self.stations.insert(
            ip,
            Station {
                callsign,
                name,
                node,
                inbound,
                since_unix_ms: crate::status::now_ms(),
                heard: now,
                voice_at: None,
                decoder: Decoder::new(),
                queue: VecDeque::new(),
                playing: false,
                encoder: Encoder::new(),
                pending: Vec::new(),
                seq: 0,
            },
        );
        let mut out = vec![ElOut::Send(Port::Control, control_addr(ip), self.our_sdes())];
        out.extend(self.announce());
        out
    }

    fn drop_station(&mut self, ip: IpAddr, why: &str) -> Option<Station> {
        let s = self.stations.remove(&ip)?;
        tracing::info!(callsign = %s.callsign, %ip, why, "EchoLink station disconnected");
        if self.talker == Some(ip) {
            self.talker = None;
        }
        Some(s)
    }

    /// A packet on the control port.
    pub(crate) fn control(&mut self, from: SocketAddr, b: &[u8], now: Instant) -> Vec<ElOut> {
        let ip = from.ip();
        match packet::parse_control(b) {
            Control::Sdes { callsign, name } => self.sdes(ip, callsign, name, now),
            Control::Bye => {
                // A BYE does not say whose it is. With another caller waiting at the station's
                // address it is taken as that one's: if it was the station's, the station falls
                // silent and gives the address up.
                let waiting = self.held.keys().find(|(at, _)| *at == ip).cloned();
                if let (Some(key), true) = (waiting, self.stations.contains_key(&ip)) {
                    self.held.remove(&key);
                    return vec![];
                }
                self.held.retain(|(at, _), _| *at != ip);
                if self.dials.remove(&ip).is_some() {
                    tracing::info!(%ip, "EchoLink link refused by the far end");
                }
                match self.drop_station(ip, "said goodbye") {
                    Some(_) => self.announce(),
                    None => vec![],
                }
            }
            Control::Other => vec![],
        }
    }

    fn sdes(&mut self, ip: IpAddr, callsign: String, name: String, now: Instant) -> Vec<ElOut> {
        let name = clean(&name, TEXT_MAX);
        if let Some(s) = self.stations.get_mut(&ip) {
            if s.callsign.eq_ignore_ascii_case(&callsign) {
                s.heard = now;
                s.name = name;
                return vec![];
            }
        }
        // The link we dialled answered, under the callsign we dialled (another station behind
        // the same address goes through the normal checks, and the dial stays pending).
        let answered = self.dials.get(&ip).is_some_and(|d| callsign.is_empty() || d.callsign.eq_ignore_ascii_case(&callsign));
        // Another callsign at a station's address (phone users share relay addresses): packets
        // are told apart by address only, so it waits until the station leaves or falls silent.
        if let Some(s) = self.stations.get(&ip) {
            if !answered && (now.duration_since(s.heard) < YIELD || self.listed_at(ip, &callsign).is_none()) {
                return self.hold(ip, &callsign, name, now);
            }
        }
        let mut out = Vec::new();
        let replaced = self.drop_station(ip, "another callsign took its address").is_some();
        let dial = if answered { self.dials.remove(&ip) } else { None };
        if let Some(d) = dial {
            match self.full_or_busy(d.node) {
                Some(why) => out.extend(self.refuse(ip, &callsign, &why, now)),
                None => {
                    let call = if callsign.is_empty() { d.callsign } else { callsign };
                    out.extend(self.admit(ip, call, name, d.node, false, now));
                    return out;
                }
            }
        } else {
            match self.listed_at(ip, &callsign) {
                None => out.extend(self.hold(ip, &callsign, name, now)),
                Some(e) => {
                    let (admitted, o) = self.admit_listed(ip, &callsign, e, name, now);
                    out.extend(o);
                    if admitted {
                        return out;
                    }
                }
            }
        }
        if replaced {
            out.extend(self.announce());
        }
        out
    }

    /// The directory's entry for `callsign` at `ip`.
    fn listed_at(&self, ip: IpAddr, callsign: &str) -> Option<Entry> {
        match ip {
            IpAddr::V4(v4) => self.lookup(|d| d.callsigns_at(v4).into_iter().find(|e| e.callsign.eq_ignore_ascii_case(callsign)).cloned()),
            IpAddr::V6(_) => None,
        }
    }

    /// Admit a caller the directory lists, or refuse it; and whether it was admitted.
    fn admit_listed(&mut self, ip: IpAddr, callsign: &str, e: Entry, name: String, now: Instant) -> (bool, Vec<ElOut>) {
        let why = if self.is_self(&e) {
            Some("that is this node".to_string())
        } else if self.setup.deny.iter().any(|p| wild::matches(p, callsign)) {
            Some("denied".to_string())
        } else if !self.setup.allow.is_empty() && !self.setup.allow.iter().any(|p| wild::matches(p, callsign)) {
            Some("not allowed".to_string())
        } else {
            self.full_or_busy(e.node)
        };
        match why {
            Some(why) => (false, self.refuse(ip, callsign, &why, now)),
            None => {
                // One station per address: nobody else there is waited for.
                self.held.retain(|(at, _), _| *at != ip);
                (true, self.admit(ip, e.callsign, name, e.node, true, now))
            }
        }
    }

    /// Hold a caller the directory does not list, and ask for a fresh list. Nothing is said to it
    /// until it is listed or `HOLD` is over.
    fn hold(&mut self, ip: IpAddr, callsign: &str, name: String, now: Instant) -> Vec<ElOut> {
        let key = (ip, clean(callsign, TEXT_MAX).to_ascii_uppercase());
        if let Some(h) = self.held.get_mut(&key) {
            h.heard = now;
            return vec![];
        }
        if self.held.len() >= MAX_REFUSED || self.refused.get(&ip).is_some_and(|t| now.duration_since(*t) < REFRESH_GAP) {
            return vec![];
        }
        tracing::info!(callsign = %key.1, %ip, address_in_use = self.stations.contains_key(&ip), "EchoLink caller waiting");
        self.held.insert(key, Held { name, since: now, asked: now, heard: now });
        vec![ElOut::Refresh]
    }

    /// Held callers: admitted once listed, refused when their time is up.
    fn check_held(&mut self, now: Instant, out: &mut Vec<ElOut>) {
        let keys: Vec<_> = self.held.keys().cloned().collect();
        for key in keys {
            let (ip, callsign) = &key;
            if self.stations.contains_key(ip) {
                // Waiting for the address; its time to be listed starts when that is free.
                if let Some(h) = self.held.get_mut(&key) {
                    h.since = now;
                    if now.duration_since(h.heard) >= YIELD {
                        self.held.remove(&key);
                    }
                }
                continue;
            }
            if let Some(e) = self.listed_at(*ip, callsign) {
                // Already gone if another caller at the address was admitted just now.
                if let Some(h) = self.held.remove(&key) {
                    out.extend(self.admit_listed(*ip, callsign, e, h.name, now).1);
                }
                continue;
            }
            let Some(h) = self.held.get_mut(&key) else { continue };
            if now.duration_since(h.since) >= HOLD {
                self.held.remove(&key);
                out.extend(self.refuse(*ip, callsign, "not in the EchoLink directory", now));
            } else if now.duration_since(h.asked) >= REASK {
                h.asked = now;
                out.push(ElOut::Refresh);
            }
        }
    }

    /// A packet on the voice port: voice, or text.
    pub(crate) fn voice(&mut self, from: SocketAddr, b: &[u8], now: Instant) -> Vec<ElOut> {
        let ip = from.ip();
        let Some(s) = self.stations.get_mut(&ip) else {
            return vec![ElOut::Denied];
        };
        if let Some(v) = packet::parse_voice(b) {
            self.rx_voice += 1;
            s.voice_at = Some(now);
            for f in &v.frames {
                let Some(pcm) = s.decoder.decode(f) else { continue };
                if s.queue.len() >= MAX_QUEUE {
                    s.queue.pop_front();
                }
                s.queue.push_back(to_pcm(&pcm));
            }
            if self.talker.is_none() {
                self.talker = Some(ip);
                self.last_talker = Some(s.callsign.clone());
            }
        } else if let Some(Text::Chat { text, .. }) = packet::parse_text(b) {
            tracing::debug!(callsign = %s.callsign, text = %clean(&text, TEXT_MAX), "EchoLink chat");
        }
        vec![]
    }

    /// Audio from the bridge, heard by every station.
    #[allow(clippy::wrong_self_convention)] // the name says where the audio comes from
    pub(crate) fn from_bridge(&mut self, f: &PcmFrame, _now: Instant) {
        if f.last || f.pcm.len() != olu_core::PCM_FRAME_BYTES || self.stations.is_empty() {
            return;
        }
        if self.bridge_queue.len() >= BRIDGE_QUEUE {
            self.bridge_queue.pop_front();
        }
        self.bridge_queue.push_back(f.pcm.clone());
    }

    /// Every 20 ms: mix, send, heartbeats, timeouts and dialling.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<ElOut> {
        let mut out = Vec::new();
        self.mix(now, &mut out);
        self.loop_guard(now, &mut out);
        self.keepalive(now, &mut out);
        self.dial(now, &mut out);
        self.check_held(now, &mut out);
        self.refused.retain(|_, t| now.duration_since(*t) < REFRESH_GAP);
        out
    }

    fn mix(&mut self, now: Instant, out: &mut Vec<ElOut>) {
        if let Some(pcm) = self.bridge_queue.pop_front() {
            self.mixer.put(BRIDGE, &pcm);
        }
        for (ip, s) in self.stations.iter_mut() {
            if !s.playing && s.queue.len() >= PLAYOUT_FRAMES {
                s.playing = true;
            }
            if s.playing {
                match s.queue.pop_front() {
                    Some(pcm) => self.mixer.put(&ip.to_string(), &pcm),
                    None => s.playing = false,
                }
            }
        }
        // To each station: everyone else, GSM-encoded, four frames to a packet.
        for (ip, s) in self.stations.iter_mut() {
            match self.mixer.take_for(&ip.to_string()) {
                Some(pcm) => s.pending.push(s.encoder.encode(&from_pcm(&pcm))),
                None if !s.pending.is_empty() => s.pending.push(s.encoder.encode(&[0; FRAME_SAMPLES])),
                None => continue,
            }
            if s.pending.len() == 4 {
                let frames = [s.pending[0], s.pending[1], s.pending[2], s.pending[3]];
                s.pending.clear();
                out.push(ElOut::Send(Port::Voice, voice_addr(*ip), packet::voice(&Voice { seq: s.seq, ssrc: self.ssrc, frames })));
                s.seq = s.seq.wrapping_add(1);
                self.tx_voice += 1;
            }
        }
        // To the bridge: the stations, one stream per over, credited to the talker.
        match self.mixer.take_for(BRIDGE) {
            Some(pcm) => {
                let label = self.talker.and_then(|t| self.stations.get(&t)).map(|s| s.callsign.clone()).unwrap_or_default();
                let (id, src) = self.to_bridge.get_or_insert_with(|| (rand::random(), label)).clone();
                out.push(ElOut::ToBridge(PcmFrame { stream_id: id, pcm, last: false, src, dst: String::new(), dtmf: None }));
            }
            None => {
                let busy = self.stations.values().any(|s| !s.queue.is_empty() || s.voice_at.is_some_and(|t| now.duration_since(t) < QUIET));
                if !busy {
                    if let Some((id, src)) = self.to_bridge.take() {
                        out.push(ElOut::ToBridge(PcmFrame { stream_id: id, pcm: vec![], last: true, src, dst: String::new(), dtmf: None }));
                    }
                }
            }
        }
        self.mixer.end_tick();
        if let Some(t) = self.talker {
            let quiet = self.stations.get(&t).and_then(|s| s.voice_at).is_none_or(|v| now.duration_since(v) >= TALK_HOLD);
            if quiet {
                self.talker = None;
            }
        }
    }

    /// A station also linked through another system here would hear itself back: drop it. A kept
    /// link is not dialled again while that lasts (dialling checks the same).
    fn loop_guard(&mut self, now: Instant, out: &mut Vec<ElOut>) {
        if self.loop_check_at.is_some_and(|t| now.duration_since(t) < LOOP_CHECK_EVERY) {
            return;
        }
        self.loop_check_at = Some(now);
        let looped: Vec<(IpAddr, String)> = self.stations.iter().filter_map(|(ip, s)| (self.busy_elsewhere)(s.node).map(|sys| (*ip, sys))).collect();
        for (ip, sys) in &looped {
            if let Some(s) = self.drop_station(*ip, "linked through another system here") {
                tracing::warn!(callsign = %s.callsign, node = s.node, through = %sys, "dropping the EchoLink station: it is linked through another system here too");
            }
            out.push(ElOut::Send(Port::Control, control_addr(*ip), packet::bye(&format!("already linked here through {sys}"))));
        }
        if !looped.is_empty() {
            out.extend(self.announce());
        }
    }

    fn keepalive(&mut self, now: Instant, out: &mut Vec<ElOut>) {
        let limit = HEARTBEAT * self.setup.rtcp_timeout.max(1);
        let gone: Vec<IpAddr> = self.stations.iter().filter(|(_, s)| now.duration_since(s.heard) >= limit).map(|(ip, _)| *ip).collect();
        for ip in &gone {
            self.drop_station(*ip, "heartbeat timeout");
            out.push(ElOut::Send(Port::Control, control_addr(*ip), packet::bye("timed out")));
        }
        if !gone.is_empty() {
            out.extend(self.announce());
        }
        if self.heartbeat_at.is_none_or(|t| now.duration_since(t) >= HEARTBEAT) {
            self.heartbeat_at = Some(now);
            let sdes = self.our_sdes();
            out.extend(self.stations.keys().map(|ip| ElOut::Send(Port::Control, control_addr(*ip), sdes.clone())));
        }
    }

    /// Where a link (node number or callsign) is, from the directory.
    fn resolve(&self, target: &str) -> Option<Entry> {
        let t = target.trim();
        match t.parse::<u32>() {
            Ok(n) if t.bytes().all(|b| b.is_ascii_digit()) => self.lookup(|d| d.by_node(n).cloned()),
            _ => self.lookup(|d| d.by_callsign(t).cloned()),
        }
    }

    fn is_up(&self, e: &Entry) -> bool {
        self.stations.values().any(|s| s.node == e.node || s.callsign.eq_ignore_ascii_case(&e.callsign))
    }

    fn dial(&mut self, now: Instant, out: &mut Vec<ElOut>) {
        // Dials that were never answered lapse (kept links are dialled again below).
        self.dials.retain(|_, d| d.at.is_none_or(|t| now.duration_since(t) < REDIAL));
        let sdes = self.our_sdes();
        // Web-page dials go out on the first tick after `connect`.
        for (ip, d) in self.dials.iter_mut() {
            if d.at.is_none() {
                d.at = Some(now);
                out.push(ElOut::Send(Port::Control, control_addr(*ip), sdes.clone()));
            }
        }
        for link in self.setup.links.clone() {
            if self.dialled.get(&link).is_some_and(|t| now.duration_since(*t) < REDIAL) {
                continue;
            }
            self.dialled.insert(link.clone(), now);
            let Some(e) = self.resolve(&link) else {
                tracing::debug!(link = %link, "EchoLink link not in the directory");
                continue;
            };
            let skip = if self.is_self(&e) {
                Some("it is this node")
            } else if !pinnable(&e.callsign) {
                Some("it is not a node or conference")
            } else {
                None
            };
            if let Some(why) = skip {
                if self.skipped.insert(link.clone()) {
                    tracing::warn!(link = %link, callsign = %e.callsign, why, "EchoLink kept link not dialled");
                }
                continue;
            }
            if self.is_up(&e) {
                continue;
            }
            if let Some(why) = self.full_or_busy(e.node) {
                tracing::info!(link = %link, why = %why, "EchoLink link not dialled");
                continue;
            }
            let ip = IpAddr::V4(e.ip);
            self.dials.insert(ip, Dial { callsign: e.callsign, node: e.node, at: Some(now) });
            out.push(ElOut::Send(Port::Control, control_addr(ip), sdes.clone()));
        }
    }

    /// Link out to `target` (node number or callsign); the SDES goes out on the next tick.
    pub(crate) fn connect(&mut self, target: &str, _now: Instant) -> Result<(), String> {
        if target.trim().eq_ignore_ascii_case(&self.setup.callsign) {
            return Err(format!("{target} is this node"));
        }
        let e = self.resolve(target).ok_or_else(|| format!("{target} is not in the EchoLink directory"))?;
        if self.is_self(&e) {
            return Err(format!("{} is this node", e.callsign));
        }
        if self.is_up(&e) {
            return Err(format!("{} is already connected", e.callsign));
        }
        if let Some(why) = self.full_or_busy(e.node) {
            return Err(format!("cannot link to {}: {why}", e.callsign));
        }
        tracing::info!(callsign = %e.callsign, node = e.node, "EchoLink link requested");
        self.dials.insert(IpAddr::V4(e.ip), Dial { callsign: e.callsign, node: e.node, at: None });
        Ok(())
    }

    /// Drop a station (or a dial still waiting) by callsign, telling it why.
    pub(crate) fn disconnect(&mut self, callsign: &str, now: Instant) -> Vec<ElOut> {
        let mut out = Vec::new();
        self.dials.retain(|ip, d| {
            let hit = d.callsign.eq_ignore_ascii_case(callsign);
            if hit {
                out.push(ElOut::Send(Port::Control, control_addr(*ip), packet::bye("disconnected")));
            }
            !hit
        });
        let ip = self.stations.iter().find(|(_, s)| s.callsign.eq_ignore_ascii_case(callsign)).map(|(ip, _)| *ip);
        if let Some(ip) = ip {
            let s = self.drop_station(ip, "disconnected here");
            out.push(ElOut::Send(Port::Control, control_addr(ip), packet::bye("disconnected")));
            out.extend(self.announce());
            // A kept link waits a full redial interval before it comes back.
            if let Some(s) = s {
                for l in &self.setup.links {
                    if l.eq_ignore_ascii_case(&s.callsign) || l.trim().parse::<u32>().is_ok_and(|n| n == s.node) {
                        self.dialled.insert(l.clone(), now);
                    }
                }
            }
        }
        out
    }

    /// Replace the kept links (pinning and unpinning).
    pub(crate) fn set_links(&mut self, links: Vec<String>) {
        self.dialled.retain(|l, _| links.contains(l));
        self.skipped.clear();
        self.setup.links = links;
    }

    fn kept(&self, s: &Station) -> bool {
        pinnable(&s.callsign)
            && self.setup.links.iter().any(|l| {
                let l = l.trim();
                l.eq_ignore_ascii_case(&s.callsign) || (l.bytes().all(|b| b.is_ascii_digit()) && l.parse::<u32>().is_ok_and(|n| n == s.node))
            })
    }

    /// The station list it looks callers up in (shared with the directory task).
    pub(crate) fn dir(&self) -> SharedDir {
        self.dir.clone()
    }

    /// Stopping: a BYE to every station and every link still being dialled.
    pub(crate) fn shutdown(&mut self) -> Vec<ElOut> {
        let bye = packet::bye("node shutting down");
        let ips: Vec<IpAddr> = self.stations.keys().chain(self.dials.keys()).copied().collect();
        self.stations.clear();
        self.dials.clear();
        self.talker = None;
        ips.into_iter().map(|ip| ElOut::Send(Port::Control, control_addr(ip), bye.clone())).collect()
    }

    pub(crate) fn status(&self) -> serde_json::Value {
        let own = self.own_node();
        let talker = self.talker.and_then(|t| self.stations.get(&t)).map(|s| s.callsign.clone());
        serde_json::json!({
            "node": own,
            "stations": self.stations.iter().map(|(ip, s)| serde_json::json!({
                "callsign": s.callsign,
                "name": s.name,
                "node": s.node,
                "ip": ip.to_string(),
                "inbound": s.inbound,
                "since_unix_ms": s.since_unix_ms,
                "talking": self.talker == Some(*ip),
                "pinned": self.kept(s),
            })).collect::<Vec<_>>(),
            "talker": talker,
            "last_talker": self.last_talker,
            "links": self.setup.links,
            "rx_voice": self.rx_voice,
            "tx_voice": self.tx_voice,
        })
    }
}

// ----- The control registry -----

/// Asked of the running EchoLink system.
#[derive(Debug)]
pub(crate) enum ElCmd {
    /// Link to a node number or callsign.
    Connect(String),
    /// Drop a station by callsign.
    Disconnect(String),
    /// The configuration's kept links changed (applied without a restart).
    SetLinks(Vec<String>),
}

static CONTROLS: Mutex<Option<HashMap<String, mpsc::UnboundedSender<ElCmd>>>> = Mutex::new(None);

pub(crate) fn register_control(system: &str, tx: mpsc::UnboundedSender<ElCmd>) {
    CONTROLS.lock().expect("echolink controls").get_or_insert_with(HashMap::new).insert(system.to_string(), tx);
}

/// Removes `system`'s control if it is still `tx` (a successor may have registered its own).
pub(crate) fn unregister_control(system: &str, tx: &mpsc::UnboundedSender<ElCmd>) {
    if let Some(m) = CONTROLS.lock().expect("echolink controls").as_mut() {
        if m.get(system).is_some_and(|t| t.same_channel(tx)) {
            m.remove(system);
        }
    }
}

static DIRS: Mutex<Option<HashMap<String, SharedDir>>> = Mutex::new(None);

fn register_dir(system: &str, dir: SharedDir) {
    DIRS.lock().expect("echolink directories").get_or_insert_with(HashMap::new).insert(system.to_string(), dir);
}

/// Removes `system`'s directory if it is still `dir`.
fn unregister_dir(system: &str, dir: &SharedDir) {
    if let Some(m) = DIRS.lock().expect("echolink directories").as_mut() {
        if m.get(system).is_some_and(|d| std::sync::Arc::ptr_eq(d, dir)) {
            m.remove(system);
        }
    }
}

/// The station directory of the running EchoLink system `system`, if there is one.
pub(crate) fn directory(system: &str) -> Option<SharedDir> {
    DIRS.lock().expect("echolink directories").as_ref().and_then(|m| m.get(system)).cloned()
}

/// The running EchoLink system `system`'s control, if there is one.
pub(crate) fn control(system: &str) -> Option<mpsc::UnboundedSender<ElCmd>> {
    CONTROLS.lock().expect("echolink controls").as_ref().and_then(|m| m.get(system)).filter(|t| !t.is_closed()).cloned()
}

// ----- Loops through the IAX2 hubs -----

/// Whether `entry` of a hub node's link list (`<mode><node>`, e.g. `T3001234`) names EchoLink node
/// `node`: `3` and the node number zero-padded to six digits. The unpadded form is not accepted: it
/// would also be a five-digit node of the other network.
pub(crate) fn names_node(entry: &str, node: u32) -> bool {
    let num = entry.trim().trim_start_matches(|c: char| c.is_ascii_alphabetic());
    node != 0 && num == format!("3{node:06}")
}

/// The IAX2 hub system here with EchoLink node `node` in one of its linked nodes' link lists.
pub(crate) fn linked_through_hub(status: &Shared, node: u32) -> Option<String> {
    if node == 0 {
        return None;
    }
    let st = status.read().expect("status lock");
    st.systems
        .iter()
        .filter(|(_, s)| s.mode == "iax2")
        .find(|(_, s)| s.hub["nodes"].as_array().is_some_and(|ns| ns.iter().any(|n| n["links"].as_str().is_some_and(|l| l.split(',').any(|e| names_node(e, node))))))
        .map(|(n, _)| n.clone())
}

/// This server's EchoLink node number, once the directory lists it.
pub(crate) fn own_node(status: &Shared) -> Option<u32> {
    let st = status.read().expect("status lock");
    st.systems.values().filter(|s| s.mode == "echolink").find_map(|s| s.echolink["login"]["own_node"].as_u64()).and_then(|n| u32::try_from(n).ok())
}

// ----- The system task -----

/// The status line: the directory login and the station count.
fn state_line(dir: &DirState, stations: usize) -> String {
    if dir.logged_in {
        format!("logged in, {stations} station(s)")
    } else if !dir.error.is_empty() {
        format!("not logged in: {}", dir.error)
    } else if dir.since_unix_ms == 0 {
        "starting".into()
    } else {
        "not logged in".into()
    }
}

/// Station audio for the bridge: one recent-calls entry per over, credited to the talker.
fn record_over(status: &Shared, system: &str, over: &mut Option<(u32, Instant)>, f: &PcmFrame) {
    let current = over.map(|(id, _)| id);
    if f.last {
        if current == Some(f.stream_id) {
            end_over(status, system, over);
        }
        return;
    }
    if current == Some(f.stream_id) {
        return;
    }
    end_over(status, system, over);
    *over = Some((f.stream_id, Instant::now()));
    status.write().expect("status lock").push_heard(LastHeard {
        time_unix_ms: crate::status::now_ms(),
        protocol: "echolink",
        system: system.to_string(),
        src: 0,
        dst: 0,
        src_callsign: Some(f.src.clone()).filter(|c| !c.is_empty()),
        dst_callsign: None,
        src_name: None,
        module: None,
        slot: 0,
        call_type: "group".into(),
        stream_id: f.stream_id,
        duration_ms: None,
        rssi_dbm: None,
    });
}

fn end_over(status: &Shared, system: &str, over: &mut Option<(u32, Instant)>) {
    if let Some((id, t)) = over.take() {
        status.write().expect("status lock").end_heard("echolink", system, id, t.elapsed().as_millis() as u64);
    }
}

async fn send(name: &str, voice: &Socket, ctrl: &Socket, status: &Shared, port: Port, to: SocketAddr, b: &[u8]) {
    let sock = match port {
        Port::Voice => voice,
        Port::Control => ctrl,
    };
    if sock.send_to(b, to).await.is_ok() {
        bump(status, name, |s| s.tx_packets += 1);
    }
}

#[allow(clippy::too_many_arguments)] // one per socket, channel and shared handle, as in the other system tasks
pub(crate) async fn system_task(
    name: String,
    voice: Socket,
    ctrl: Socket,
    mut conf: Conference,
    dir_state: watch::Receiver<DirState>,
    refresh: mpsc::UnboundedSender<()>,
    mut outbox: mpsc::Receiver<(String, PcmFrame)>,
    to_router: mpsc::Sender<PassMsg<PcmFrame>>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    register_control(&name, cmd_tx.clone());
    register_dir(&name, conf.dir());
    let control_listen = ctrl.local_addr().map(|a| a.to_string()).unwrap_or_default();
    let (mut vbuf, mut cbuf) = (vec![0u8; 2048], vec![0u8; 2048]);
    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The over being sent to the bridge: its stream, and when it began.
    let mut over: Option<(u32, Instant)> = None;
    let mut published: Option<(String, serde_json::Value)> = None;
    loop {
        let out: Vec<ElOut> = tokio::select! {
            r = voice.recv_from(&mut vbuf) => match r {
                Ok((n, from)) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    conf.voice(from, &vbuf[..n], Instant::now())
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            r = ctrl.recv_from(&mut cbuf) => match r {
                Ok((n, from)) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    conf.control(from, &cbuf[..n], Instant::now())
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some((_, f)) = outbox.recv() => {
                conf.from_bridge(&f, Instant::now());
                vec![]
            }
            Some(c) = cmd_rx.recv() => match c {
                ElCmd::Connect(target) => {
                    if let Err(e) = conf.connect(&target, Instant::now()) {
                        tracing::warn!(system = %name, link = %target, error = %e, "EchoLink link not made");
                    }
                    vec![]
                }
                ElCmd::Disconnect(callsign) => conf.disconnect(&callsign, Instant::now()),
                ElCmd::SetLinks(links) => {
                    tracing::info!(system = %name, links = ?links, "EchoLink kept links changed");
                    conf.set_links(links);
                    vec![]
                }
            },
            _ = ticker.tick() => {
                let out = conf.tick(Instant::now());
                let mut v = conf.status();
                let dir = dir_state.borrow().clone();
                v["login"] = serde_json::to_value(&dir).unwrap_or_default();
                v["control_listen"] = serde_json::Value::String(control_listen.clone());
                let state = state_line(&dir, v["stations"].as_array().map_or(0, Vec::len));
                if published.as_ref().is_none_or(|(s, p)| *s != state || *p != v) {
                    let (s2, v2) = (state.clone(), v.clone());
                    bump(&status, &name, |s| {
                        s.state = s2;
                        s.echolink = v2;
                    });
                    published = Some((state, v));
                }
                out
            }
            r = shutdown.changed() => {
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                end_over(&status, &name, &mut over);
                unregister_control(&name, &cmd_tx);
                unregister_dir(&name, &conf.dir());
                let h = crate::handover::of(&status);
                if h.keep(&name) {
                    tracing::info!(system = %name, "handed over to the restarted system");
                    h.put(&name, (voice, ctrl, conf));
                    return;
                }
                for o in conf.shutdown() {
                    if let ElOut::Send(port, to, b) = o {
                        send(&name, &voice, &ctrl, &status, port, to, &b).await;
                    }
                }
                tracing::info!(system = %name, "stopped");
                return;
            }
        };
        for o in out {
            match o {
                ElOut::Send(port, to, b) => send(&name, &voice, &ctrl, &status, port, to, &b).await,
                ElOut::ToBridge(f) => {
                    record_over(&status, &name, &mut over, &f);
                    if to_router.try_send(PassMsg { system: name.clone(), room: String::new(), frame: f }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                ElOut::Refresh => {
                    let _ = refresh.send(());
                }
                ElOut::Denied => bump(&status, &name, |s| s.dropped_denied += 1),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olu_echolink::directory::{Directory, Entry, List};
    use olu_echolink::packet::{self, Control};
    use std::net::Ipv4Addr;
    use std::sync::{Arc, RwLock};

    fn entry(call: &str, node: u32, ip: [u8; 4]) -> Entry {
        Entry { callsign: call.into(), status: "test".into(), node, ip: Ipv4Addr::from(ip) }
    }

    fn fake_dir() -> SharedDir {
        let mut d = Directory::new();
        d.apply(List::Full {
            snapshot: "1".into(),
            entries: vec![
                entry("KC0OLU-R", 999, [192, 0, 2, 1]),
                entry("N0CALL", 1001, [192, 0, 2, 10]),
                entry("N1CALL-L", 1002, [192, 0, 2, 11]),
                entry("N2CALL", 1003, [192, 0, 2, 12]),
                entry("N3CALL", 1004, [192, 0, 2, 12]),
            ],
        });
        Arc::new(RwLock::new(d))
    }

    fn setup() -> ElSetup {
        ElSetup {
            callsign: "KC0OLU-R".into(),
            sysop_name: "KC0OLU".into(),
            max_stations: 20,
            allow: vec![],
            deny: vec![],
            links: vec![],
            welcome: "Welcome to the test node".into(),
            rtcp_timeout: 10,
        }
    }

    fn conf(s: ElSetup) -> Conference {
        Conference::new(s, fake_dir(), Box::new(|_| None))
    }

    fn ctl(ip: [u8; 4]) -> SocketAddr {
        SocketAddr::from((ip, 5199))
    }

    fn vox(ip: [u8; 4]) -> SocketAddr {
        SocketAddr::from((ip, 5198))
    }

    fn hello(call: &str) -> Vec<u8> {
        packet::sdes(call, "Test Op", None)
    }

    fn stations(c: &Conference) -> Vec<String> {
        c.status()["stations"].as_array().unwrap().iter().map(|s| s["callsign"].as_str().unwrap().to_string()).collect()
    }

    fn is_bye(o: &ElOut, to: SocketAddr) -> bool {
        matches!(o, ElOut::Send(Port::Control, a, b) if *a == to && packet::parse_control(b) == Control::Bye)
    }

    fn is_sdes(o: &ElOut, to: SocketAddr) -> bool {
        matches!(o, ElOut::Send(Port::Control, a, b) if *a == to
            && matches!(packet::parse_control(b), Control::Sdes { ref callsign, .. } if callsign == "KC0OLU-R"))
    }

    fn info_to(out: &[ElOut], to: SocketAddr) -> Option<String> {
        out.iter().find_map(|o| match o {
            ElOut::Send(Port::Voice, a, b) if *a == to => match packet::parse_text(b) {
                Some(packet::Text::Info(t)) => Some(t),
                _ => None,
            },
            _ => None,
        })
    }

    fn voice_packets_to(out: &[ElOut], to: SocketAddr) -> usize {
        out.iter().filter(|o| matches!(o, ElOut::Send(Port::Voice, a, b) if *a == to && packet::parse_voice(b).is_some())).count()
    }

    #[test]
    fn listed_caller_is_accepted_and_told_who_is_here() {
        let mut c = conf(setup());
        let now = Instant::now();
        let out = c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now);
        assert!(out.iter().any(|o| is_sdes(o, ctl([192, 0, 2, 10]))), "{out:?}");
        let info = info_to(&out, vox([192, 0, 2, 10])).expect("info text");
        assert!(info.contains("N0CALL"), "{info}");
        assert!(info.contains("Welcome to the test node"), "{info}");
        assert_eq!(stations(&c), vec!["N0CALL"]);
        let st = &c.status()["stations"][0];
        assert_eq!(st["node"], 1001);
        assert_eq!(st["inbound"], true);
        assert_eq!(st["ip"], "192.0.2.10");
        assert_eq!(st["name"], "Test Op");
        assert_eq!(c.status()["node"], 999);

        // A second station: it is accepted, and the first is sent the new list.
        let out = c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), now);
        assert!(out.iter().any(|o| is_sdes(o, ctl([192, 0, 2, 11]))));
        let list = info_to(&out, vox([192, 0, 2, 10])).expect("list to the first station");
        assert!(list.contains("N0CALL") && list.contains("N1CALL-L"), "{list}");
        // A heartbeat from a known station changes nothing.
        assert!(c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now).is_empty());
    }

    fn refreshes(out: &[ElOut]) -> usize {
        out.iter().filter(|o| matches!(o, ElOut::Refresh)).count()
    }

    #[test]
    fn caller_not_listed_is_held_then_refused() {
        for (ip, call) in [([192, 0, 2, 10], "N9FAKE"), ([203, 0, 113, 5], "N0CALL")] {
            let mut c = conf(setup());
            let at = ctl(ip);
            let now = Instant::now();
            // Held: the directory is asked, and nothing is said to the caller yet.
            let out = c.control(at, &hello(call), now);
            assert_eq!(refreshes(&out), 1);
            assert!(!out.iter().any(|o| is_bye(o, at)), "{out:?}");
            let (mut asked, mut byes) = (0, vec![]);
            for s in 1..=40u64 {
                let t = now + Duration::from_secs(s);
                let mut out = c.tick(t);
                if s < 30 {
                    out.extend(c.control(at, &hello(call), t));
                }
                asked += refreshes(&out);
                byes.extend(out.iter().filter(|o| is_bye(o, at)).map(|_| s));
            }
            assert_eq!(byes, vec![30], "one refusal, after the wait");
            assert!((3..=6).contains(&asked), "asked again while waiting: {asked}");
            assert!(stations(&c).is_empty());
        }
    }

    #[test]
    fn caller_listed_while_held_is_admitted() {
        let mut c = conf(setup());
        let now = Instant::now();
        // Two callers behind one relay address; only one gets listed.
        let at = ctl([203, 0, 113, 5]);
        c.control(at, &hello("N9NEW"), now);
        c.control(at, &hello("N9FAKE"), now);
        c.dir().write().unwrap().apply(List::Diff { snapshot: "2".into(), entries: vec![entry("N9NEW", 2001, [203, 0, 113, 5])], removed: vec![] });
        let out = c.tick(now + Duration::from_secs(4));
        assert!(out.iter().any(|o| is_sdes(o, at)), "{out:?}");
        assert!(!out.iter().any(|o| is_bye(o, at)));
        assert_eq!(stations(&c), vec!["N9NEW"]);
        assert_eq!(c.status()["stations"][0]["inbound"], true);
        // The other one's wait ends without a BYE: the address now belongs to a station.
        for s in 5..=35u64 {
            let t = now + Duration::from_secs(s);
            let mut out = c.tick(t);
            out.extend(c.control(at, &hello("N9NEW"), t));
            assert!(!out.iter().any(|o| is_bye(o, at)), "{s}");
        }
        assert_eq!(stations(&c), vec!["N9NEW"]);
    }

    #[test]
    fn held_caller_listed_but_denied_is_refused() {
        let mut c = conf(ElSetup { deny: vec!["N9*".into()], ..setup() });
        let now = Instant::now();
        let at = ctl([203, 0, 113, 5]);
        c.control(at, &hello("N9NEW"), now);
        c.dir().write().unwrap().apply(List::Diff { snapshot: "2".into(), entries: vec![entry("N9NEW", 2001, [203, 0, 113, 5])], removed: vec![] });
        let out = c.tick(now + Duration::from_secs(4));
        assert!(out.iter().any(|o| is_bye(o, at)), "{out:?}");
        assert!(stations(&c).is_empty());
    }

    #[test]
    fn held_caller_that_hangs_up_is_forgotten() {
        let mut c = conf(setup());
        let now = Instant::now();
        let at = ctl([203, 0, 113, 5]);
        c.control(at, &hello("N9NEW"), now);
        c.control(at, &packet::bye("bye"), now + Duration::from_secs(1));
        c.dir().write().unwrap().apply(List::Diff { snapshot: "2".into(), entries: vec![entry("N9NEW", 2001, [203, 0, 113, 5])], removed: vec![] });
        for s in 2..=40u64 {
            let out = c.tick(now + Duration::from_secs(s));
            assert!(!out.iter().any(|o| is_bye(o, at) || is_sdes(o, at) || matches!(o, ElOut::Refresh)), "{out:?}");
        }
        assert!(stations(&c).is_empty());
    }

    #[test]
    fn a_flood_of_refused_callers_gets_one_reply_per_address() {
        let now = Instant::now();
        let mut c = conf(setup());
        let at = ctl([203, 0, 113, 5]);
        let mut byes = 0;
        let mut refreshes = 0;
        for i in 0..700u64 {
            let t = now + Duration::from_millis(50 * i);
            let mut out = c.control(at, &hello("N9FAKE"), t);
            out.extend(c.tick(t));
            byes += out.iter().filter(|o| is_bye(o, at)).count();
            refreshes += out.iter().filter(|o| matches!(o, ElOut::Refresh)).count();
        }
        assert_eq!((byes, refreshes), (1, 5));
        // A denied (listed) caller is answered once per address too.
        let mut c = conf(ElSetup { deny: vec!["N0CALL".into()], ..setup() });
        let at = ctl([192, 0, 2, 10]);
        let byes: usize = (0..100).map(|i| c.control(at, &hello("N0CALL"), now + Duration::from_millis(i)).iter().filter(|o| is_bye(o, at)).count()).sum();
        assert_eq!(byes, 1);
    }

    #[test]
    fn refused_addresses_kept_are_bounded() {
        let now = Instant::now();
        let mut c = conf(setup());
        let mut byes = 0;
        for i in 0..20_000u32 {
            let ip = Ipv4Addr::from(0x0A00_0000 + i);
            let out = c.control(SocketAddr::from((ip, 5199)), &hello("N9FAKE"), now);
            byes += out.iter().filter(|o| matches!(o, ElOut::Send(Port::Control, ..))).count();
        }
        assert!(c.held.len() <= MAX_REFUSED, "{}", c.held.len());
        let out = c.tick(now + HOLD);
        byes += out.iter().filter(|o| matches!(o, ElOut::Send(Port::Control, ..))).count();
        assert!(c.refused.len() <= MAX_REFUSED, "{}", c.refused.len());
        assert!(byes <= MAX_REFUSED, "{byes}");
        // Once they lapse there is room again.
        c.tick(now + HOLD + REFRESH_GAP);
        assert!(c.refused.is_empty() && c.held.is_empty());
        let out = c.control(ctl([203, 0, 113, 9]), &hello("N9FAKE"), now + HOLD + REFRESH_GAP);
        assert_eq!(refreshes(&out), 1);
    }

    #[test]
    fn network_text_is_cleaned_for_logs_and_the_station_list() {
        assert_eq!(clean("N0CALL\r\n\x1b[2Jevil", 40), "N0CALL[2Jevil");
        assert_eq!(clean(&"x".repeat(300), 40).chars().count(), 40);
        assert_eq!(clean("Op\u{7f}\u{9b}Name", 40), "OpName");
        let now = Instant::now();
        let mut c = conf(setup());
        let long = format!("Bad\r\nName{}", "y".repeat(200));
        c.control(ctl([192, 0, 2, 10]), &packet::sdes("N0CALL", &long, None), now);
        let name = c.status()["stations"][0]["name"].as_str().unwrap().to_string();
        assert!(!name.chars().any(char::is_control), "{name:?}");
        assert!(name.chars().count() <= 40 && name.starts_with("BadName"), "{name:?}");
        let out = c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), now);
        let list = info_to(&out, vox([192, 0, 2, 11])).unwrap();
        assert!(!list.contains("yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"), "{list}");
    }

    #[test]
    fn the_node_never_links_to_itself() {
        let now = Instant::now();
        let mut c = conf(setup());
        // By callsign (any case) or by our own node number.
        assert!(c.connect("KC0OLU-R", now).is_err());
        assert!(c.connect("kc0olu-r", now).is_err());
        assert!(c.connect("999", now).is_err());
        assert!(!c.tick(now).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 1]))));
        // Kept links naming this node are never dialled.
        let mut c = conf(ElSetup { links: vec!["999".into(), "KC0OLU-R".into()], ..setup() });
        assert!(!(0..100).any(|s| c.tick(now + Duration::from_secs(s)).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 1])))));
        // Our own callsign calling in is not admitted.
        let mut c = conf(setup());
        let out = c.control(ctl([192, 0, 2, 1]), &hello("KC0OLU-R"), now);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 1]))), "{out:?}");
        assert!(stations(&c).is_empty());
    }

    #[test]
    fn kept_links_to_personal_stations_are_not_dialled() {
        let now = Instant::now();
        // 1001 is N0CALL: a personal station, not a node.
        let mut c = conf(ElSetup { links: vec!["1001".into(), "N0CALL".into()], ..setup() });
        assert!(!(0..100).any(|s| c.tick(now + Duration::from_secs(s)).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 10])))));
        assert!(c.dials.is_empty());
    }

    #[test]
    fn play_out_waits_for_two_packets() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        let mut enc = Encoder::new();
        let pkt = |enc: &mut Encoder, p: usize| {
            let mut frames = [[0u8; 33]; 4];
            for (i, f) in frames.iter_mut().enumerate() {
                *f = enc.encode(&tone(p * 4 + i, 440));
            }
            packet::voice(&packet::Voice { seq: p as u16, ssrc: 1, frames })
        };
        c.voice(vox([192, 0, 2, 10]), &pkt(&mut enc, 0), t0);
        let out = c.tick(t0 + Duration::from_millis(20));
        assert!(!out.iter().any(|o| matches!(o, ElOut::ToBridge(_))), "one packet is not enough to start");
        c.voice(vox([192, 0, 2, 10]), &pkt(&mut enc, 1), t0 + Duration::from_millis(30));
        let out = c.tick(t0 + Duration::from_millis(40));
        assert!(out.iter().any(|o| matches!(o, ElOut::ToBridge(f) if !f.last)), "{out:?}");
    }

    #[test]
    fn denied_and_full_and_busy_are_refused() {
        let now = Instant::now();
        let mut c = conf(ElSetup { deny: vec!["*-L".into()], ..setup() });
        let out = c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), now);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 11]))), "{out:?}");
        assert!(stations(&c).is_empty());
        assert!(!c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now).iter().any(|o| is_bye(o, ctl([192, 0, 2, 10]))));
        assert_eq!(stations(&c), vec!["N0CALL"]);

        let mut c = conf(ElSetup { allow: vec!["N1*".into()], ..setup() });
        assert!(c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now).iter().any(|o| is_bye(o, ctl([192, 0, 2, 10]))));
        assert!(stations(&c).is_empty());

        let mut c = conf(ElSetup { max_stations: 1, ..setup() });
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now);
        let out = c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), now);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 11]))), "{out:?}");
        assert_eq!(stations(&c), vec!["N0CALL"]);

        let mut c = Conference::new(setup(), fake_dir(), Box::new(|n| (n == 1001).then(|| "HUB".to_string())));
        let out = c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 10]))), "{out:?}");
        assert!(stations(&c).is_empty());
        assert!(c.connect("1001", now).is_err());
    }

    #[test]
    fn two_callsigns_behind_one_address() {
        let now = Instant::now();
        let at = ctl([192, 0, 2, 12]);
        let quiet = |out: &[ElOut]| !out.iter().any(|o| matches!(o, ElOut::Send(Port::Control, a, b) if *a == at && packet::parse_control(b) == Control::Bye));
        // Both keep calling: the first keeps its place, and no BYE goes to the shared address.
        let mut c = conf(setup());
        c.control(at, &hello("N2CALL"), now);
        for i in 0..20u64 {
            let t = now + Duration::from_secs(5 * i);
            assert!(quiet(&c.control(at, &hello("N2CALL"), t)));
            assert!(quiet(&c.control(at, &hello("N3CALL"), t)));
            assert!(quiet(&c.tick(t)));
            assert_eq!(stations(&c), vec!["N2CALL"], "{i}");
        }
        // The waiting one hangs up: the first stays. Then the first does: it goes.
        let t = now + Duration::from_secs(96);
        c.control(at, &packet::bye("bye"), t);
        assert_eq!(stations(&c), vec!["N2CALL"]);
        c.control(at, &packet::bye("bye"), t);
        assert!(stations(&c).is_empty());

        // The first goes silent: the waiting one gets the place, with its own node number.
        let mut c = conf(setup());
        c.control(at, &hello("N2CALL"), now);
        let mut taken = None;
        for s in 1..=40u64 {
            let t = now + Duration::from_secs(s);
            c.control(at, &hello("N3CALL"), t);
            c.tick(t);
            if taken.is_none() && stations(&c) == vec!["N3CALL"] {
                taken = Some(s);
            }
        }
        assert_eq!(taken, Some(25));
        assert_eq!(c.status()["stations"][0]["node"], 1004);

        // One that stopped calling is forgotten: the next BYE is the station's own.
        let mut c = conf(setup());
        c.control(at, &hello("N2CALL"), now);
        c.control(at, &hello("N3CALL"), now);
        for s in 1..=30u64 {
            c.control(at, &hello("N2CALL"), now + Duration::from_secs(s));
            c.tick(now + Duration::from_secs(s));
        }
        c.control(at, &packet::bye("bye"), now + Duration::from_secs(31));
        assert!(stations(&c).is_empty());

        // Re-checked when the place is free: a denied callsign does not get it.
        let mut c = conf(ElSetup { deny: vec!["N3CALL".into()], ..setup() });
        c.control(at, &hello("N2CALL"), now);
        for s in 1..=40u64 {
            c.control(at, &hello("N3CALL"), now + Duration::from_secs(s));
            c.tick(now + Duration::from_secs(s));
            assert!(!stations(&c).contains(&"N3CALL".to_string()));
        }
    }

    #[test]
    fn bye_and_timeout_drop_stations() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), t0);
        let out = c.control(ctl([192, 0, 2, 11]), &packet::bye("bye"), t0);
        assert_eq!(stations(&c), vec!["N0CALL"]);
        let list = info_to(&out, vox([192, 0, 2, 10])).expect("list resent");
        assert!(!list.contains("N1CALL-L"), "{list}");

        c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), t0);
        // N0CALL keeps sending heartbeats; N1CALL-L goes quiet.
        let mut t = t0;
        let mut beats = 0;
        let mut dropped_at = None;
        while t < t0 + Duration::from_secs(102) {
            t += Duration::from_millis(500);
            if (t - t0).as_millis() % 10_000 == 0 {
                c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t);
            }
            let out = c.tick(t);
            beats += out.iter().filter(|o| is_sdes(o, ctl([192, 0, 2, 11]))).count();
            if dropped_at.is_none() && !stations(&c).contains(&"N1CALL-L".to_string()) {
                dropped_at = Some(t - t0);
                let list = info_to(&out, vox([192, 0, 2, 10])).expect("list resent on timeout");
                assert!(!list.contains("N1CALL-L"));
            }
        }
        let d = dropped_at.expect("dropped");
        assert!(d >= Duration::from_secs(100) && d <= Duration::from_secs(101), "{d:?}");
        assert!(beats >= 9, "heartbeats sent: {beats}");
        assert_eq!(stations(&c), vec!["N0CALL"]);
    }

    #[test]
    fn voice_from_a_stranger_is_denied() {
        let now = Instant::now();
        let mut c = conf(setup());
        let v = packet::voice(&packet::Voice { seq: 1, ssrc: 7, frames: [[0u8; 33]; 4] });
        let out = c.voice(SocketAddr::from(([203, 0, 113, 5], 5198)), &v, now);
        assert!(matches!(out.as_slice(), [ElOut::Denied]), "{out:?}");
        for i in 1..20 {
            let out = c.tick(now + Duration::from_millis(20 * i));
            assert!(!out.iter().any(|o| matches!(o, ElOut::ToBridge(_))));
        }
    }

    fn tone(n: usize, k: usize) -> Vec<i16> {
        (0..160).map(|i| ((((n * 160 + i) as f64) * 2.0 * std::f64::consts::PI * k as f64 / 8000.0).sin() * 8000.0) as i16).collect()
    }

    fn pcm_bytes(s: &[i16]) -> Vec<u8> {
        s.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn stations_hear_each_other_and_the_bridge_but_not_themselves() {
        let t0 = Instant::now();
        let a = [192, 0, 2, 10];
        let b = [192, 0, 2, 11];
        let mut c = conf(setup());
        c.control(ctl(a), &hello("N0CALL"), t0);
        c.control(ctl(b), &hello("N1CALL-L"), t0);
        let mut enc = Encoder::new();
        let mut out = Vec::new();
        let mut t = t0;
        for p in 0..10u16 {
            let mut frames = [[0u8; 33]; 4];
            for (i, f) in frames.iter_mut().enumerate() {
                *f = enc.encode(&tone(p as usize * 4 + i, 440));
            }
            out.extend(c.voice(SocketAddr::from((a, 5198)), &packet::voice(&packet::Voice { seq: p, ssrc: 1, frames }), t));
            for _ in 0..4 {
                t += Duration::from_millis(20);
                out.extend(c.tick(t));
            }
        }
        for _ in 0..30 {
            t += Duration::from_millis(20);
            out.extend(c.tick(t));
        }
        assert!(voice_packets_to(&out, vox(b)) >= 8, "B hears A");
        assert_eq!(voice_packets_to(&out, vox(a)), 0, "A never hears itself");
        let bridged: Vec<&PcmFrame> = out.iter().filter_map(|o| if let ElOut::ToBridge(f) = o { Some(f) } else { None }).collect();
        let audio: Vec<&&PcmFrame> = bridged.iter().filter(|f| !f.last).collect();
        assert!(audio.len() >= 36, "frames to the bridge: {}", audio.len());
        assert!(bridged.iter().all(|f| f.src == "N0CALL"));
        assert!(bridged.iter().all(|f| f.stream_id == bridged[0].stream_id), "one stream per over");
        assert!(bridged.last().unwrap().last, "the over is ended");
        let st = c.status();
        assert_eq!(st["last_talker"], "N0CALL");
        assert!(st["rx_voice"].as_u64().unwrap() == 10);
        assert!(st["tx_voice"].as_u64().unwrap() >= 8);

        // Bridge audio reaches both stations, and none of it goes back to the bridge.
        let mut out = Vec::new();
        for n in 0..40 {
            c.from_bridge(&PcmFrame { stream_id: 9, pcm: pcm_bytes(&tone(n, 600)), src: "1234".into(), ..Default::default() }, t);
            t += Duration::from_millis(20);
            out.extend(c.tick(t));
        }
        assert!(voice_packets_to(&out, vox(a)) >= 8);
        assert!(voice_packets_to(&out, vox(b)) >= 8);
        assert!(!out.iter().any(|o| matches!(o, ElOut::ToBridge(_))));
    }

    #[test]
    fn talker_is_held_until_quiet() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        let v = packet::voice(&packet::Voice { seq: 1, ssrc: 7, frames: [[0u8; 33]; 4] });
        c.voice(SocketAddr::from(([192, 0, 2, 10], 5198)), &v, t0);
        c.tick(t0 + Duration::from_millis(20));
        assert_eq!(c.status()["talker"], "N0CALL");
        assert_eq!(c.status()["stations"][0]["talking"], true);
        c.tick(t0 + Duration::from_millis(900));
        assert_eq!(c.status()["talker"], "N0CALL");
        c.tick(t0 + Duration::from_millis(1100));
        assert!(c.status()["talker"].is_null());
        assert_eq!(c.status()["last_talker"], "N0CALL");
    }

    #[test]
    fn bridge_audio_with_no_stations_sends_nothing() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        let mut t = t0;
        for n in 0..50 {
            c.from_bridge(&PcmFrame { stream_id: 9, pcm: pcm_bytes(&tone(n, 600)), ..Default::default() }, t);
            t += Duration::from_millis(20);
            let out = c.tick(t);
            assert!(!out.iter().any(|o| matches!(o, ElOut::Send(..) | ElOut::ToBridge(_))), "{out:?}");
        }
    }

    #[test]
    fn kept_link_is_dialled_and_redialled() {
        let t0 = Instant::now();
        let mut c = conf(ElSetup { links: vec!["1002".into()], ..setup() });
        let to = ctl([192, 0, 2, 11]);
        assert!(c.tick(t0).iter().any(|o| is_sdes(o, to)));
        assert!(!c.tick(t0 + Duration::from_secs(10)).iter().any(|o| is_sdes(o, to)));
        assert!(c.tick(t0 + Duration::from_secs(30)).iter().any(|o| is_sdes(o, to)));
        // It answers: now a station, outbound and pinned; no more dialling, only heartbeats.
        let out = c.control(to, &hello("N1CALL-L"), t0 + Duration::from_secs(31));
        assert!(info_to(&out, vox([192, 0, 2, 11])).is_some());
        let st = &c.status()["stations"][0];
        assert_eq!(st["callsign"], "N1CALL-L");
        assert_eq!(st["inbound"], false);
        assert_eq!(st["pinned"], true);
        let sent: usize = (32..=60).map(|s| c.tick(t0 + Duration::from_secs(s)).iter().filter(|o| is_sdes(o, to)).count()).sum();
        assert_eq!(sent, 3, "heartbeats only");
    }

    #[test]
    fn web_link_by_callsign_connects_and_disconnects() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        assert!(c.connect("N9NONE", t0).is_err());
        c.connect("n0call", t0).unwrap();
        assert!(c.tick(t0).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 10]))));
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        assert_eq!(stations(&c), vec!["N0CALL"]);
        assert_eq!(c.status()["stations"][0]["inbound"], false);
        assert_eq!(c.status()["stations"][0]["pinned"], false);
        let out = c.disconnect("N0CALL", t0);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 10]))));
        assert!(stations(&c).is_empty());
        // Not a kept link: never dialled again.
        assert!(!(1..40).any(|s| c.tick(t0 + Duration::from_secs(s)).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 10])))));
    }

    #[test]
    fn chat_is_not_forwarded() {
        let t0 = Instant::now();
        let mut c = conf(setup());
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), t0);
        assert!(c.voice(vox([192, 0, 2, 10]), b"oNDATAN0CALL>hello\r\n", t0).is_empty());
    }

    #[test]
    fn dial_answer_from_another_callsign_is_checked_as_a_caller() {
        let t0 = Instant::now();
        let at = ctl([192, 0, 2, 12]);
        let mut c = conf(ElSetup { deny: vec!["N3CALL".into()], ..setup() });
        c.connect("N2CALL", t0).unwrap();
        assert!(c.tick(t0).iter().any(|o| is_sdes(o, at)));
        let out = c.control(at, &hello("N3CALL"), t0 + Duration::from_secs(1));
        assert!(out.iter().any(|o| is_bye(o, at)), "{out:?}");
        assert!(stations(&c).is_empty());
        // The dial is still pending: the station dialled answers and is linked.
        c.control(at, &hello("N2CALL"), t0 + Duration::from_secs(2));
        assert_eq!(stations(&c), vec!["N2CALL"]);
        let st = &c.status()["stations"][0];
        assert_eq!(st["inbound"], false);
        assert_eq!(st["node"], 1003);
    }

    #[test]
    fn station_linked_elsewhere_later_is_dropped() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let t0 = Instant::now();
        let busy = Arc::new(AtomicBool::new(false));
        let flag = busy.clone();
        let mut c = Conference::new(
            ElSetup { links: vec!["1002".into()], ..setup() },
            fake_dir(),
            Box::new(move |n| (flag.load(Ordering::Relaxed) && n == 1002).then(|| "HUB".to_string())),
        );
        c.tick(t0);
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), t0);
        c.control(ctl([192, 0, 2, 11]), &hello("N1CALL-L"), t0);
        assert_eq!(stations(&c).len(), 2);
        busy.store(true, Ordering::Relaxed);
        let mut out = Vec::new();
        let mut t = t0;
        while t < t0 + Duration::from_millis(1100) && stations(&c).len() == 2 {
            t += Duration::from_millis(20);
            out.extend(c.tick(t));
        }
        assert_eq!(stations(&c), vec!["N0CALL"]);
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 11]))), "{out:?}");
        let list = info_to(&out, vox([192, 0, 2, 10])).expect("list resent");
        assert!(!list.contains("N1CALL-L"));
        // A kept link is not dialled again while it is linked elsewhere.
        assert!(!(2..100).any(|s| c.tick(t0 + Duration::from_secs(s)).iter().any(|o| is_sdes(o, ctl([192, 0, 2, 11])))));
    }

    #[test]
    fn pinnable_callsigns() {
        assert!(pinnable("N1CALL-L") && pinnable("n1call-r") && pinnable("*ECHOTEST*"));
        assert!(!pinnable("N0CALL") && !pinnable("*X") && !pinnable("*"));
    }

    #[test]
    fn link_list_entries_name_echolink_nodes_zero_padded() {
        assert!(names_node("T3001234", 1234) && names_node(" C3001234", 1234));
        assert!(!names_node("T31234", 1234) && !names_node("31234", 1234), "a five-digit node is not EchoLink node 1234");
        assert!(names_node("T3123456", 123456));
        assert!(!names_node("T1234", 1234) && !names_node("T3001235", 1234) && !names_node("T30001234", 1234));
        assert!(!names_node("T30", 0) && !names_node("T3000000", 0), "node 0 is unknown");
    }

    fn status_with(systems: &[(&str, &str, serde_json::Value, serde_json::Value)]) -> Shared {
        let mut st = crate::status::Status::default();
        for (name, mode, hub, el) in systems {
            st.systems.insert(name.to_string(), crate::status::SystemStatus { mode: mode.to_string(), hub: hub.clone(), echolink: el.clone(), ..Default::default() });
        }
        Arc::new(RwLock::new(st))
    }

    #[test]
    fn a_station_linked_through_a_hub_is_busy() {
        let hub = serde_json::json!({ "node": "41001", "nodes": [
            { "node": "4001", "links": "T2000,T3001001" },
            { "node": "4002", "links": null },
            { "node": "4003", "links": "T3001002" },
        ]});
        let st = status_with(&[("HUB", "iax2", hub.clone(), serde_json::Value::Null), ("USRP", "usrp", hub, serde_json::Value::Null)]);
        assert_eq!(linked_through_hub(&st, 1001).as_deref(), Some("HUB"));
        assert_eq!(linked_through_hub(&st, 1002).as_deref(), Some("HUB"));
        assert_eq!(linked_through_hub(&st, 1003), None);
        assert_eq!(linked_through_hub(&st, 0), None);
        // The conference asks the same question through its closure.
        let st2 = st.clone();
        let mut c = Conference::new(setup(), fake_dir(), Box::new(move |n| linked_through_hub(&st2, n)));
        let out = c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), Instant::now());
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 10]))), "{out:?}");
    }

    #[test]
    fn own_node_comes_from_the_echolink_login() {
        let el = serde_json::json!({ "login": { "logged_in": true, "own_node": 1234 } });
        assert_eq!(own_node(&status_with(&[("EL", "echolink", serde_json::Value::Null, el)])), Some(1234));
        let unknown = serde_json::json!({ "login": { "logged_in": false, "own_node": null } });
        assert_eq!(own_node(&status_with(&[("EL", "echolink", serde_json::Value::Null, unknown)])), None);
        assert_eq!(own_node(&status_with(&[])), None);
    }

    #[test]
    fn shutdown_says_goodbye_to_stations_and_dials() {
        let now = Instant::now();
        let mut c = conf(setup());
        c.control(ctl([192, 0, 2, 10]), &hello("N0CALL"), now);
        c.connect("1002", now).unwrap();
        let out = c.shutdown();
        assert!(is_bye(&out[0], ctl([192, 0, 2, 10])) || is_bye(&out[1], ctl([192, 0, 2, 10])), "{out:?}");
        assert!(out.iter().any(|o| is_bye(o, ctl([192, 0, 2, 11]))), "{out:?}");
        assert_eq!(out.len(), 2);
        assert!(stations(&c).is_empty());
    }

    #[test]
    fn state_line_reports_login_and_stations() {
        let ok = DirState { logged_in: true, since_unix_ms: 1, ..DirState::default() };
        assert_eq!(state_line(&ok, 2), "logged in, 2 station(s)");
        let bad = DirState { error: "refused".into(), since_unix_ms: 1, ..DirState::default() };
        assert_eq!(state_line(&bad, 0), "not logged in: refused");
        assert_eq!(state_line(&DirState::default(), 0), "starting");
    }

    #[test]
    fn control_registry() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        register_control("T-EL", tx);
        control("T-EL").unwrap().send(ElCmd::SetLinks(vec!["1002".into()])).unwrap();
        assert!(matches!(rx.try_recv(), Ok(ElCmd::SetLinks(l)) if l == ["1002"]));
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let old = control("T-EL").unwrap();
        register_control("T-EL", tx2.clone());
        unregister_control("T-EL", &old);
        assert!(control("T-EL").is_some_and(|c| c.same_channel(&tx2)));
        unregister_control("T-EL", &tx2);
        assert!(control("T-EL").is_none());
    }
}
