//! A sans-IO IAX2 endpoint: one UDP socket, any number of calls. It keeps configured outbound
//! calls up (redialling when they drop) and accepts inbound calls that match an accept rule.
//!
//! Audio leaves and arrives as 20 ms [`PcmFrame`]s. A received transmission starts with voice
//! and ends with a radio unkey, a call drop, or `rx_timeout` without voice. A sent transmission
//! is voice while the bridge stream lasts; how its start and end are signalled depends on the
//! profile:
//!
//! - [`Profile::Plain`]: voice only.
//! - [`Profile::Allstar`]: AllStarLink node linking. After answer each side sends the text
//!   `!NEWKEY1!`, which tells the other node that voice itself means "keyed". A peer that sends
//!   `!NEWKEY!` instead uses radio key/unkey control frames, and gets them.

use crate::frame::{cmd, control, format, ftype, ie, FullFrame, Frame, Ies, MiniFrame, AUTH_MD5};
use olu_codec::{g711, gsm};
use crate::jitter::{JitterBuffer, JitterStats};
use md5::{Digest, Md5};
use olu_core::{PcmFrame, PCM_FRAME_BYTES};
use sha1::Sha1;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const NEWKEY1: &str = "!NEWKEY1!";
const NEWKEY: &str = "!NEWKEY!";
const DISCONNECT: &str = "!!DISCONNECT!!";
const FAR_END_DISCONNECT: &str = "far end asked to disconnect";
/// After `!!DISCONNECT!!`, how long to let the far end hang up itself before we do. A node hangs
/// up as soon as it reads the text, but an IAX2 stack with a jitter buffer may pass text through
/// the buffer (holding it for about a second after voice) while acting on HANGUP at once: a
/// HANGUP sent straight after the text would end the call before the node read it.
const DISCONNECT_LEAD: Duration = Duration::from_secs(2);
/// Told `!!DISCONNECT!!`, how long to let the far end hang up first (nodes do so right after
/// sending the text) before we hang up ourselves.
const DISCONNECTED_LEAD: Duration = Duration::from_millis(500);
/// Formats we can carry, in default order of preference.
pub const SUPPORTED_FORMATS: [u64; 3] = [format::ULAW, format::ALAW, format::GSM];
const MAX_RETRIES: u32 = 4;
/// How far sent voice timestamps may fall behind the call clock before they catch up...
const MAX_TS_LAG: u32 = 40;
/// ...for this many frames in a row: one late frame (a scheduling hiccup, then a burst) is
/// jitter for the far end's buffer, not a slow source.
const LAG_FRAMES: u32 = 10;
const VNAK_HOLDOFF: Duration = Duration::from_millis(100);
const TOKEN_LIFETIME: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Plain,
    Allstar,
}

/// Where an outbound call goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Addr(SocketAddr),
    /// A peer that registers with us: called at the address it last registered from.
    Registered(String),
}

/// An outbound call to keep up.
#[derive(Debug, Clone)]
pub struct Dial {
    pub peer: Target,
    pub user: String,
    pub secret: Option<String>,
    /// Number to call: on AllStar, the remote node.
    pub exten: String,
    pub context: Option<String>,
    /// Our number on this call (on AllStar, which of our nodes links); None for
    /// `caller_number`.
    pub caller: Option<String>,
}

/// Which inbound calls to answer.
#[derive(Debug, Clone)]
pub struct Accept {
    pub user: String,
    /// If set, the caller must prove it with MD5 challenge/response.
    pub secret: Option<String>,
    /// Number the caller must dial: on AllStar, our node.
    pub exten: String,
    /// Caller numbers (AllStar nodes) allowed; "*" allows any. Empty allows any on the plain
    /// profile and none on the AllStar profile.
    pub from: Vec<String>,
}

/// A registration to keep with a server, so it can find us (RFC 5456 §6.3).
#[derive(Debug, Clone)]
pub struct Register {
    pub server: SocketAddr,
    pub user: String,
    pub secret: String,
    /// Seconds we ask for; the server's answer decides.
    pub refresh: u16,
}

/// A peer that may register with us. Registration always needs the peer's secret (MD5).
#[derive(Debug, Clone)]
pub struct Peer {
    pub user: String,
    pub secret: String,
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub profile: Profile,
    /// Caller ID number on outbound calls (on AllStar, our node number).
    pub caller_number: String,
    pub caller_name: String,
    pub dial: Vec<Dial>,
    pub accept: Vec<Accept>,
    pub register: Vec<Register>,
    pub peers: Vec<Peer>,
    /// Make inbound callers complete the call-token exchange (RFC 5456 §6.1).
    pub require_calltoken: bool,
    pub rx_timeout: Duration,
    /// Receive jitter buffer delay; zero passes frames on as they arrive.
    pub jitter: Duration,
    /// Formats offered and accepted, in order of preference (from `SUPPORTED_FORMATS`).
    pub formats: Vec<u64>,
    pub redial: Duration,
    pub ping_interval: Duration,
    /// Drop a call that sends nothing for this long.
    pub dead_after: Duration,
    /// AllStar profile: hold each answerable call until the caller's node is checked (see
    /// [`Output::Verify`]).
    pub verify_callers: bool,
}

impl EndpointConfig {
    pub fn new(profile: Profile, caller_number: &str) -> EndpointConfig {
        EndpointConfig {
            profile,
            caller_number: caller_number.to_string(),
            caller_name: caller_number.to_string(),
            dial: vec![],
            accept: vec![],
            register: vec![],
            peers: vec![],
            require_calltoken: true,
            rx_timeout: Duration::from_millis(250),
            jitter: Duration::from_millis(60),
            formats: SUPPORTED_FORMATS.to_vec(),
            redial: Duration::from_secs(10),
            ping_interval: Duration::from_secs(20),
            dead_after: Duration::from_secs(65),
            verify_callers: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    Received(PcmFrame),
    Event(Event),
    /// A caller claims to be AllStar node `node`: check it (the address it calls from against
    /// the network's lookup) and answer with [`Endpoint::verified`]. Only with
    /// `verify_callers`; the call is held meanwhile, and refused after `VERIFY_TIMEOUT`.
    Verify { from: SocketAddr, src_call: u16, node: String },
}

/// How long a call waits for [`Endpoint::verified`].
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    CallUp { call: u16, remote: String, peer: String, inbound: bool, format: String },
    CallDown { call: u16, remote: String, reason: String },
    Rejected { peer: String, reason: String },
    Text { remote: String, text: String },
    Dtmf { remote: String, digit: char },
    /// We registered with a server (or refreshed); `apparent` is our address as it sees it.
    Registered { server: String, user: String, refresh: u16, apparent: Option<String> },
    RegistrationFailed { server: String, user: String, reason: String },
    /// A peer registered with us, or refreshed.
    PeerRegistered { user: String, peer: String, refresh: u16 },
    /// A peer's registration ended: released, or expired.
    PeerUnregistered { user: String, reason: String },
}

/// A registration we keep with a server.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RegistrationInfo {
    pub server: String,
    pub user: String,
    pub registered: bool,
    pub refresh: u16,
}

/// A peer registered with us.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PeerInfo {
    pub user: String,
    pub peer: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    /// NEW sent, waiting for the far end.
    Dialing,
    /// Waiting for the caller's AUTHREP.
    Authenticating,
    /// ACCEPT received, waiting for answer.
    Accepted,
    Up,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CallInfo {
    pub call: u16,
    pub remote: String,
    pub peer: String,
    pub inbound: bool,
    pub state: CallState,
    pub format: String,
    pub receiving: bool,
    pub sending: bool,
    pub jitter: JitterStats,
    /// Our number on the call: on AllStar, our node it links.
    pub local_node: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keying {
    /// Voice means keyed (`!NEWKEY1!`), or the plain profile.
    Implicit,
    /// Radio key/unkey control frames (`!NEWKEY!`).
    Explicit,
}

/// How a full frame is delivered.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Send {
    /// Sent once (ACK, VNAK).
    Once,
    /// Retransmitted until acknowledged.
    Reliable,
    /// Reliable, and the call ends when it is acknowledged (HANGUP, REJECT).
    Final,
}

struct Pending {
    seq: u8,
    frame: FullFrame,
    /// When it was last put on the wire.
    sent: Instant,
    next: Instant,
    tries: u32,
    fin: bool,
}

struct Tx {
    base: u32,
    n: u32,
    last: Instant,
    /// Frames in a row sent more than MAX_TS_LAG behind the clock.
    behind: u32,
}

/// What a call number is used for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Call,
    /// Our registration (or release) with `cfg.register[n]`.
    Register(usize),
    /// A peer registering with us.
    Registrar,
}

struct Call {
    kind: Kind,
    local: u16,
    remote: u16,
    peer: SocketAddr,
    inbound: bool,
    state: CallState,
    dial: Option<usize>,
    /// The far end's number: the node we called, or the caller's number.
    number: String,
    /// Our number on this call (on AllStar, our node).
    local_node: String,
    start: Instant,
    oseq: u8,
    iseq: u8,
    pending: Vec<Pending>,
    format: u64,
    rx_format: u64,
    last_rx: Instant,
    last_ping: Instant,
    /// Timestamp of the last voice frame received, for mini frames' upper 16 bits.
    last_full_rx_ts: u32,
    /// None when the jitter buffer is off.
    jb: Option<JitterBuffer>,
    /// Codec state, for formats that have any.
    gsm_enc: Option<Box<gsm::Encoder>>,
    gsm_dec: Option<Box<gsm::Decoder>>,
    rx_buf: Vec<u8>,
    rx: Option<(u32, Instant)>,
    tx: Option<Tx>,
    last_voice_ts: Option<u32>,
    keying: Keying,
    newkey_repeat: Option<Instant>,
    quelched: bool,
    challenge: Option<String>,
    secret: Option<String>,
    /// HANGUP or REJECT sent; destroyed once acknowledged or retries run out.
    closing: bool,
    /// `!!DISCONNECT!!` sent: send HANGUP (with this cause) at this time.
    leave_at: Option<(Instant, String)>,
    /// The first frame we sent (NEW, REGREQ or REGREL), kept to resend with a call token.
    new_ies: Option<(u32, Ies)>,
    /// Registrar: the refresh asked for, and whether it is a release.
    reg_req: (u16, bool),
    /// A call placed on request ([`Endpoint::place_call`]): never redialled, and given up on
    /// ("no answer") if not answered by this time.
    ring_until: Option<Instant>,
}

fn format_name(f: u64) -> String {
    match f {
        format::ULAW => "ulaw".into(),
        format::ALAW => "alaw".into(),
        format::SLIN => "slin".into(),
        format::GSM => "gsm".into(),
        format::ADPCM => "adpcm".into(),
        x => format!("{x:#x}"),
    }
}

fn md5_hex(parts: &[&str]) -> String {
    let mut h = Md5::new();
    for p in parts {
        h.update(p.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// APPARENT_ADDR carries a raw socket address in the sender's byte order: the family is
/// little-endian on the hosts that run IAX2 today, the port and address big-endian.
fn encode_addr(a: SocketAddr) -> Vec<u8> {
    let mut v = vec![];
    match a {
        SocketAddr::V4(a) => {
            v.extend_from_slice(&2u16.to_le_bytes());
            v.extend_from_slice(&a.port().to_be_bytes());
            v.extend_from_slice(&a.ip().octets());
            v.extend_from_slice(&[0; 8]);
        }
        SocketAddr::V6(a) => {
            v.extend_from_slice(&10u16.to_le_bytes());
            v.extend_from_slice(&a.port().to_be_bytes());
            v.extend_from_slice(&a.flowinfo().to_be_bytes());
            v.extend_from_slice(&a.ip().octets());
            v.extend_from_slice(&a.scope_id().to_le_bytes());
        }
    }
    v
}

fn decode_addr(b: &[u8]) -> Option<SocketAddr> {
    let fam = u16::from_le_bytes([*b.first()?, *b.get(1)?]);
    let port = u16::from_be_bytes([*b.get(2)?, *b.get(3)?]);
    match (fam, b.len()) {
        (2, 8..) | (0x0200, 8..) => Some(SocketAddr::from((<[u8; 4]>::try_from(&b[4..8]).ok()?, port))),
        (10, 24..) | (0x0A00, 24..) => Some(SocketAddr::from((<[u8; 16]>::try_from(&b[8..24]).ok()?, port))),
        _ => None,
    }
}

/// The DATETIME IE: 2-second resolution, packed (year-2000)<<25 | month<<21 | day<<16 |
/// hour<<11 | minute<<5 | second/2, in UTC.
fn datetime(unix: u64) -> u32 {
    let days = (unix / 86400) as i64;
    let rem = unix % 86400;
    // Civil date from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as u32;
    let (h, m, sec) = ((rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32);
    (year.saturating_sub(2000) & 0x7F) << 25 | month << 21 | day << 16 | h << 11 | m << 5 | (sec / 2)
}

/// Refresh a registrar grants: what was asked, kept between 60 s and an hour.
fn grant(asked: u16) -> u16 {
    if asked == 0 {
        60
    } else {
        asked.clamp(60, 3600)
    }
}

/// An AllStar link DTMF text, `D <to node> <from node> <counter> <digit>`, if it is for `node`
/// (or for whichever node receives it, `0`).
fn link_dtmf(text: &str, node: &str) -> Option<char> {
    let mut w = text.split_whitespace();
    if w.next()? != "D" {
        return None;
    }
    let (to, _from, _n, d) = (w.next()?, w.next()?, w.next()?, w.next()?);
    let mut d = d.chars();
    let (Some(c), None) = (d.next(), d.next()) else { return None };
    ((to == "0" || to == node) && w.next().is_none()).then_some(c)
}

fn ies_refresh(payload: &[u8]) -> Option<u16> {
    Ies::parse(payload).and_then(|i| i.get_u16(ie::REFRESH)).filter(|r| *r > 0)
}

/// A format by its usual name.
pub fn format_by_name(name: &str) -> Option<u64> {
    SUPPORTED_FORMATS.iter().copied().find(|f| format_name(*f) == name)
}

fn offered(formats: &[u64]) -> u64 {
    formats.iter().fold(0, |a, f| a | f)
}

fn wide(f: u64) -> Vec<u8> {
    let mut v = vec![0];
    v.extend_from_slice(&f.to_be_bytes());
    v
}

impl Call {
    fn ms(&self, now: Instant) -> u32 {
        (now.duration_since(self.start).as_millis() as u32).max(1)
    }

    /// Build a full frame, advancing the outbound sequence unless it is an ACK-like frame, and
    /// queue it for retransmission when `reliable`.
    fn full(&mut self, ft: u8, sub: u64, payload: Vec<u8>, ts: u32, now: Instant, send: Send) -> Vec<u8> {
        let f = FullFrame {
            src_call: self.local,
            dst_call: self.remote,
            retransmit: false,
            ts,
            oseq: self.oseq,
            iseq: self.iseq,
            ftype: ft,
            subclass: sub,
            payload,
        };
        let b = f.encode();
        if !f.is_unsequenced() {
            if send != Send::Once {
                let fin = send == Send::Final;
                self.pending.push(Pending { seq: self.oseq, frame: f, sent: now, next: now + Duration::from_millis(500), tries: 0, fin });
            }
            self.oseq = self.oseq.wrapping_add(1);
        }
        b
    }

    fn iax(&mut self, c: u32, ies: Ies, now: Instant) -> Vec<u8> {
        let ts = self.ms(now);
        self.full(ftype::IAX, u64::from(c), ies.encode(), ts, now, Send::Reliable)
    }

    fn control(&mut self, c: u32, now: Instant) -> Vec<u8> {
        let ts = self.ms(now);
        self.full(ftype::CONTROL, u64::from(c), vec![], ts, now, Send::Reliable)
    }

    fn text(&mut self, s: &str, now: Instant) -> Vec<u8> {
        let ts = self.ms(now);
        let mut p = s.as_bytes().to_vec();
        p.push(0);
        self.full(ftype::TEXT, 0, p, ts, now, Send::Reliable)
    }

    fn ack(&mut self, ts: u32, now: Instant) -> Vec<u8> {
        self.full(ftype::IAX, u64::from(cmd::ACK), vec![], ts, now, Send::Once)
    }

    fn hangup(&mut self, cause: &str, now: Instant) -> Vec<u8> {
        let ts = self.ms(now);
        self.closing = true;
        self.tx = None;
        self.full(ftype::IAX, u64::from(cmd::HANGUP), Ies::default().str(ie::CAUSE, cause).encode(), ts, now, Send::Final)
    }

    fn info(&self) -> CallInfo {
        CallInfo {
            call: self.local,
            remote: self.number.clone(),
            peer: self.peer.to_string(),
            inbound: self.inbound,
            state: self.state,
            format: format_name(self.format),
            receiving: self.rx.is_some(),
            sending: self.tx.is_some(),
            jitter: self.jb.as_ref().map(|j| j.stats).unwrap_or_default(),
            local_node: self.local_node.clone(),
        }
    }

    fn decode(&mut self, payload: &[u8]) -> Vec<u8> {
        match self.rx_format {
            format::ULAW => g711::ulaw_to_pcm(payload),
            format::ALAW => g711::alaw_to_pcm(payload),
            format::SLIN => payload.to_vec(),
            format::GSM => {
                let dec = self.gsm_dec.get_or_insert_with(|| Box::new(gsm::Decoder::new()));
                let mut pcm = Vec::with_capacity(payload.len() / gsm::FRAME_BYTES * 320);
                for f in payload.chunks(gsm::FRAME_BYTES) {
                    if let Some(s) = dec.decode(f) {
                        pcm.extend(s.iter().flat_map(|v| v.to_le_bytes()));
                    }
                }
                pcm
            }
            _ => vec![],
        }
    }

    fn encode(&mut self, pcm: &[u8]) -> Vec<u8> {
        match self.format {
            format::ALAW => g711::pcm_to_alaw(pcm),
            format::GSM => {
                let enc = self.gsm_enc.get_or_insert_with(|| Box::new(gsm::Encoder::new()));
                let samples: Vec<i16> = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                samples.chunks(gsm::FRAME_SAMPLES).flat_map(|c| enc.encode(c)).collect()
            }
            _ => g711::pcm_to_ulaw(pcm),
        }
    }

    /// End the received transmission: play what the jitter buffer still holds, then the last
    /// frame.
    fn end_rx(&mut self, now: Instant, out: &mut Vec<Output>) {
        if let Some(jb) = self.jb.as_mut() {
            let rest = jb.pop_due(now + Duration::from_secs(3600));
            jb.reset();
            for pcm in rest {
                self.emit(pcm, now, out);
            }
        }
        // The last part-frame, padded with silence rather than dropped.
        if !self.rx_buf.is_empty() {
            let pad = PCM_FRAME_BYTES - self.rx_buf.len() % PCM_FRAME_BYTES;
            if pad < PCM_FRAME_BYTES {
                self.rx_buf.resize(self.rx_buf.len() + pad, 0);
            }
            let rest = std::mem::take(&mut self.rx_buf);
            self.emit(rest, now, out);
        }
        self.rx_buf.clear();
        if let Some((id, _)) = self.rx.take() {
            out.push(Output::Received(PcmFrame { stream_id: id, pcm: vec![], last: true, src: self.number.clone(), dst: self.local_node.clone(), dtmf: None }));
        }
    }

    /// The timestamp of a mini frame: the low 16 bits are in the frame, the rest follow the last
    /// voice timestamp, allowing for the low half wrapping.
    /// A DTMF digit from the far end: reported, and passed on inside the current transmission,
    /// or as a transmission of its own.
    fn dtmf_in(&mut self, d: char, out: &mut Vec<Output>) {
        if !olu_core::is_dtmf(d) {
            return;
        }
        out.push(Output::Event(Event::Dtmf { remote: self.number.clone(), digit: d }));
        let (id, own) = match self.rx {
            Some((id, _)) => (id, false),
            None => (olu_core::new_stream_id(), true),
        };
        let f = PcmFrame { stream_id: id, src: self.number.clone(), dst: self.local_node.clone(), dtmf: Some(d), ..Default::default() };
        out.push(Output::Received(f.clone()));
        if own {
            out.push(Output::Received(PcmFrame { last: true, dtmf: None, ..f }));
        }
    }

    fn mini_ts(&mut self, low: u16) -> u32 {
        let last = self.last_full_rx_ts;
        let mut ts = (last & 0xFFFF_0000) | u32::from(low);
        if ts < last && last - ts > 0x8000 {
            ts = ts.wrapping_add(0x1_0000);
        }
        if ts > last || last - ts > 0x8000 {
            self.last_full_rx_ts = ts;
        }
        ts
    }

    fn voice_in(&mut self, payload: &[u8], ts: u32, now: Instant, out: &mut Vec<Output>) {
        let pcm = self.decode(payload);
        if pcm.is_empty() {
            return;
        }
        // Arrival keeps the transmission alive, even while frames wait in the jitter buffer.
        if let Some((id, _)) = self.rx {
            self.rx = Some((id, now));
        }
        match self.jb.as_mut() {
            Some(jb) => {
                jb.push(ts, pcm, now);
                self.play(now, out);
            }
            None => self.emit(pcm, now, out),
        }
    }

    /// Pass on what the jitter buffer has due.
    fn play(&mut self, now: Instant, out: &mut Vec<Output>) {
        let due = match self.jb.as_mut() {
            Some(jb) => jb.pop_due(now),
            None => return,
        };
        for pcm in due {
            self.emit(pcm, now, out);
        }
    }

    fn emit(&mut self, pcm: Vec<u8>, now: Instant, out: &mut Vec<Output>) {
        self.rx_buf.extend_from_slice(&pcm);
        while self.rx_buf.len() >= PCM_FRAME_BYTES {
            let chunk: Vec<u8> = self.rx_buf.drain(..PCM_FRAME_BYTES).collect();
            let id = match self.rx {
                Some((id, _)) => id,
                None => olu_core::new_stream_id(),
            };
            self.rx = Some((id, now));
            out.push(Output::Received(PcmFrame { stream_id: id, pcm: chunk, last: false, src: self.number.clone(), dst: self.local_node.clone(), dtmf: None }));
        }
        if let Some((id, _)) = self.rx {
            self.rx = Some((id, now));
        }
    }
}

pub struct Endpoint {
    cfg: EndpointConfig,
    calls: HashMap<u16, Call>,
    next_local: u16,
    token_key: [u8; 16],
    epoch: Instant,
    /// Per configured dial: the live call, and when to try again.
    dials: Vec<(Option<u16>, Instant)>,
    /// Per configured dial: unlinked, so not dialled again (until linked again).
    dial_off: Vec<bool>,
    /// Calls held while the caller is checked: (address, its call number) → (its NEW, since).
    verifying: HashMap<(SocketAddr, u16), (FullFrame, Instant)>,
    /// Per configured registration.
    regs: Vec<RegState>,
    /// Peers registered with us: user → (address, expiry, refresh).
    registry: HashMap<String, (SocketAddr, Instant, u16)>,
    stopping: bool,
    /// Counter in sent AllStar `D` (DTMF) texts.
    dtmf_seq: u32,
    /// Failed authentications per address: (count, first, locked until).
    failures: HashMap<std::net::IpAddr, (u32, Instant, Option<Instant>)>,
}

/// Failed authentications from one address within `FAIL_WINDOW` before it is locked out.
pub const MAX_AUTH_FAILURES: u32 = 5;
const FAIL_WINDOW: Duration = Duration::from_secs(60);
/// How long an address that guessed too often is ignored.
pub const LOCKOUT: Duration = Duration::from_secs(300);
const MAX_FAIL_ENTRIES: usize = 4096;
/// Calls and registration transactions open at once, in all and from one address.
pub const MAX_CALLS: usize = 1024;
pub const MAX_CALLS_PER_ADDRESS: usize = 16;

struct RegState {
    /// The transaction in progress.
    txn: Option<u16>,
    /// When to register (again).
    next: Instant,
    /// The refresh the server granted, while registered.
    granted: Option<u16>,
}

impl Endpoint {
    pub fn new(cfg: EndpointConfig, now: Instant) -> Endpoint {
        let dials = cfg.dial.iter().map(|_| (None, now)).collect();
        let dial_off = vec![false; cfg.dial.len()];
        let regs = cfg.register.iter().map(|_| RegState { txn: None, next: now, granted: None }).collect();
        Endpoint {
            cfg,
            calls: HashMap::new(),
            next_local: rand::random::<u16>() % 0x7000 + 1,
            token_key: rand::random(),
            epoch: now,
            dials,
            dial_off,
            verifying: HashMap::new(),
            regs,
            registry: HashMap::new(),
            stopping: false,
            dtmf_seq: 0,
            failures: HashMap::new(),
        }
    }

    /// `number` already called us and is linked (a link kept from our side is then not dialled:
    /// a node behind NAT may only be reachable by its own calls).
    fn linked_in(&self, number: &str) -> bool {
        self.calls.values().any(|c| c.kind == Kind::Call && c.inbound && c.state == CallState::Up && !c.closing && c.leave_at.is_none() && c.number == number)
    }

    pub fn calls(&self) -> Vec<CallInfo> {
        let mut v: Vec<CallInfo> = self.calls.values().filter(|c| c.kind == Kind::Call && !c.closing && c.leave_at.is_none()).map(Call::info).collect();
        v.sort_by_key(|c| c.call);
        v
    }

    pub fn registrations(&self) -> Vec<RegistrationInfo> {
        self.cfg
            .register
            .iter()
            .zip(&self.regs)
            .map(|(r, st)| RegistrationInfo { server: r.server.to_string(), user: r.user.clone(), registered: st.granted.is_some(), refresh: st.granted.unwrap_or(0) })
            .collect()
    }

    pub fn registered_peers(&self, now: Instant) -> Vec<PeerInfo> {
        let mut v: Vec<PeerInfo> = self
            .registry
            .iter()
            .map(|(u, (a, exp, _))| PeerInfo { user: u.clone(), peer: a.to_string(), expires_in_secs: exp.saturating_duration_since(now).as_secs() })
            .collect();
        v.sort_by(|a, b| a.user.cmp(&b.user));
        v
    }

    fn alloc(&mut self) -> u16 {
        loop {
            self.next_local = if self.next_local >= 0x7FFF { 1 } else { self.next_local + 1 };
            if !self.calls.contains_key(&self.next_local) {
                return self.next_local;
            }
        }
    }

    fn new_call(&mut self, peer: SocketAddr, remote: u16, inbound: bool, now: Instant) -> Call {
        Call {
            kind: Kind::Call,
            local: self.alloc(),
            remote,
            peer,
            inbound,
            state: CallState::Dialing,
            dial: None,
            number: String::new(),
            local_node: self.cfg.caller_number.clone(),
            start: now,
            oseq: 0,
            iseq: 0,
            pending: vec![],
            format: format::ULAW,
            rx_format: format::ULAW,
            last_rx: now,
            last_ping: now,
            last_full_rx_ts: 0,
            jb: (!self.cfg.jitter.is_zero()).then(|| JitterBuffer::new(self.cfg.jitter)),
            gsm_enc: None,
            gsm_dec: None,
            rx_buf: vec![],
            rx: None,
            tx: None,
            last_voice_ts: None,
            keying: Keying::Implicit,
            newkey_repeat: None,
            quelched: false,
            challenge: None,
            secret: None,
            closing: false,
            leave_at: None,
            new_ies: None,
            reg_req: (0, false),
            ring_until: None,
        }
    }

    fn token(&self, peer: SocketAddr, secs: u64) -> String {
        let mut h = Sha1::new();
        h.update(self.token_key);
        h.update(peer.to_string().as_bytes());
        h.update(secs.to_be_bytes());
        let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        format!("{secs}?{hex}")
    }

    fn token_valid(&self, peer: SocketAddr, tok: &str, now: Instant) -> bool {
        let Some((t, _)) = tok.split_once('?') else { return false };
        let Ok(secs) = t.parse::<u64>() else { return false };
        let elapsed = now.duration_since(self.epoch).as_secs();
        secs <= elapsed && elapsed - secs < TOKEN_LIFETIME.as_secs() && self.token(peer, secs) == tok
    }

    /// A reply outside any call (RFC 5456 calls these for call tokens and rejections).
    fn apathetic(f: &FullFrame, c: u32, ies: Ies) -> Vec<u8> {
        FullFrame {
            src_call: 1,
            dst_call: f.src_call,
            retransmit: false,
            ts: f.ts,
            oseq: 0,
            iseq: f.oseq.wrapping_add(1),
            ftype: ftype::IAX,
            subclass: u64::from(c),
            payload: ies.encode(),
        }
        .encode()
    }

    fn dial(&mut self, idx: usize, now: Instant) -> Vec<Output> {
        let d = self.cfg.dial[idx].clone();
        let peer = match &d.peer {
            Target::Addr(a) => *a,
            Target::Registered(user) => match self.registry.get(user) {
                Some((a, _, _)) => *a,
                // Not registered (yet): look again shortly.
                None => {
                    self.dials[idx] = (None, now + Duration::from_secs(1));
                    return vec![];
                }
            },
        };
        let (local, out) = self.place(&d, peer, now);
        if let Some(c) = self.calls.get_mut(&local) {
            c.dial = Some(idx);
        }
        self.dials[idx] = (Some(local), now + self.cfg.redial);
        out
    }

    /// Place a call once, on request: it is never redialled, and is given up on ("no answer")
    /// if not answered within `ring`. Returns our call number; its end comes as
    /// [`Event::CallDown`]. A peer that has not registered is an error.
    pub fn place_call(&mut self, d: Dial, ring: Duration, now: Instant) -> Result<(u16, Vec<Output>), String> {
        let peer = match &d.peer {
            Target::Addr(a) => *a,
            Target::Registered(user) => self.registry.get(user).map(|(a, _, _)| *a).ok_or_else(|| format!("{user} is not registered"))?,
        };
        let (local, out) = self.place(&d, peer, now);
        if let Some(c) = self.calls.get_mut(&local) {
            c.ring_until = Some(now + ring);
        }
        Ok((local, out))
    }

    /// Hang up every call placed on request: after a restart nothing is left to play on them.
    pub fn hangup_placed(&mut self, cause: &str, now: Instant) -> Vec<Output> {
        let placed: Vec<u16> = self.calls.values().filter(|c| c.ring_until.is_some()).map(|c| c.local).collect();
        placed.into_iter().flat_map(|c| self.drop_call(c, cause, now)).collect()
    }

    /// Hang up a call we placed (or any call), with `cause`.
    pub fn hangup(&mut self, call: u16, cause: &str, now: Instant) -> Vec<Output> {
        self.drop_call(call, cause, now)
    }

    /// Send voice (or the end of it) on one answered call only; nothing if it is not up.
    pub fn send_frame_on(&mut self, call: u16, f: &PcmFrame, now: Instant) -> Vec<Output> {
        self.send_voice(&|c: &Call| c.local == call, f, now)
    }

    /// Send NEW for `d` to `peer`: the new call's number and what to send.
    fn place(&mut self, d: &Dial, peer: SocketAddr, now: Instant) -> (u16, Vec<Output>) {
        let mut call = self.new_call(peer, 0, false, now);
        call.number = d.exten.clone();
        call.local_node = d.caller.clone().unwrap_or_else(|| self.cfg.caller_number.clone());
        call.secret = d.secret.clone();
        let mut ies = Ies::default().u16(ie::VERSION, 2).str(ie::CALLED_NUMBER, &d.exten);
        if let Some(ctx) = &d.context {
            ies = ies.str(ie::CALLED_CONTEXT, ctx);
        }
        ies = ies.str(ie::CALLING_NUMBER, &call.local_node).str(ie::CALLING_NAME, &self.cfg.caller_name);
        if !d.user.is_empty() {
            ies = ies.str(ie::USERNAME, &d.user);
        }
        let (cap, pref) = (offered(&self.cfg.formats), self.cfg.formats[0]);
        ies = ies.u32(ie::CAPABILITY, cap as u32).u32(ie::FORMAT, pref as u32);
        ies.0.push((ie::CAPABILITY2, wide(cap)));
        ies.0.push((ie::FORMAT2, wide(pref)));
        call.new_ies = Some((cmd::NEW, ies.clone()));
        let b = call.iax(cmd::NEW, ies.empty(ie::CALLTOKEN), now);
        let out = vec![Output::Send(call.peer, b)];
        let local = call.local;
        self.calls.insert(local, call);
        (local, out)
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        match Frame::parse(data) {
            Some(Frame::Mini(m)) => self.mini(m, from, now),
            Some(Frame::Full(f)) => {
                if f.dst_call != 0 {
                    let mut out = match self.calls.get(&f.dst_call) {
                        Some(c) if c.peer == from => self.call_frame(f.dst_call, f, now),
                        _ => vec![],
                    };
                    if out.iter().any(|o| matches!(o, Output::Event(Event::Rejected { reason, .. }) if reason.ends_with("authentication failed"))) && self.failed(from.ip(), now) {
                        out.push(Output::Event(Event::Rejected { peer: from.to_string(), reason: format!("{} locked out for {} s after {MAX_AUTH_FAILURES} failed authentications", from.ip(), LOCKOUT.as_secs()) }));
                    }
                    out
                } else if f.is_iax(cmd::NEW) || f.is_iax(cmd::REGREQ) || f.is_iax(cmd::REGREL) {
                    // A retransmission for a call or registration we already took on.
                    let existing = self.calls.values().find(|c| c.inbound && c.peer == from && c.remote == f.src_call).map(|c| c.local);
                    match existing {
                        Some(local) => self.call_frame(local, f, now),
                        // Locked out, or holding too many transactions already: no answer.
                        None if self.locked(from.ip(), now) || !self.room_for(from.ip()) => vec![],
                        // Being checked already: the answer comes from `verified`.
                        None if f.is_iax(cmd::NEW) && self.verifying.contains_key(&(from, f.src_call)) => vec![],
                        None if f.is_iax(cmd::NEW) => self.inbound_new(f, from, false, now),
                        None => self.inbound_reg(f, from, now),
                    }
                } else if f.is_iax(cmd::POKE) {
                    vec![Output::Send(from, Self::apathetic(&f, cmd::PONG, Ies::default()))]
                } else {
                    vec![]
                }
            }
            None => vec![],
        }
    }

    fn locked(&self, ip: std::net::IpAddr, now: Instant) -> bool {
        self.failures.get(&ip).and_then(|f| f.2).is_some_and(|t| now < t)
    }

    /// Records a failed authentication; true if the address is now locked out.
    fn failed(&mut self, ip: std::net::IpAddr, now: Instant) -> bool {
        if !self.failures.contains_key(&ip) && self.failures.len() >= MAX_FAIL_ENTRIES {
            self.failures.retain(|_, f| f.2.is_some_and(|t| now < t));
            if self.failures.len() >= MAX_FAIL_ENTRIES {
                return false;
            }
        }
        let f = self.failures.entry(ip).or_insert((0, now, None));
        if now.duration_since(f.1) > FAIL_WINDOW {
            *f = (0, now, None);
        }
        f.0 += 1;
        if f.0 >= MAX_AUTH_FAILURES {
            *f = (0, now, Some(now + LOCKOUT));
            return true;
        }
        false
    }

    fn room_for(&self, ip: std::net::IpAddr) -> bool {
        self.calls.len() + self.verifying.len() < MAX_CALLS && self.calls.values().filter(|c| c.inbound && c.peer.ip() == ip).count() + self.verifying.keys().filter(|(a, _)| a.ip() == ip).count() < MAX_CALLS_PER_ADDRESS
    }

    fn mini(&mut self, m: MiniFrame, from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        let Some(call) = self.calls.values_mut().find(|c| c.peer == from && c.remote == m.src_call && c.state == CallState::Up) else {
            return out;
        };
        call.last_rx = now;
        let ts = call.mini_ts(m.ts);
        call.voice_in(&m.payload, ts, now, &mut out);
        out
    }

    fn reject(&self, f: &FullFrame, from: SocketAddr, why: &str) -> Vec<Output> {
        vec![
            Output::Send(from, Self::apathetic(f, cmd::REJECT, Ies::default().str(ie::CAUSE, why))),
            Output::Event(Event::Rejected { peer: from.to_string(), reason: why.to_string() }),
        ]
    }

    /// The call-token step for a first frame: Some(reply) to stop here, None to go on.
    fn check_token(&self, f: &FullFrame, ies: &Ies, from: SocketAddr, now: Instant) -> Option<Vec<Output>> {
        if !self.cfg.require_calltoken {
            return None;
        }
        // A rejected registration is answered with REGREJ, a call with REJECT.
        let refuse = |why: &str| {
            if f.is_iax(cmd::NEW) {
                self.reject(f, from, why)
            } else {
                vec![
                    Output::Send(from, Self::apathetic(f, cmd::REGREJ, Ies::default().str(ie::CAUSE, why))),
                    Output::Event(Event::Rejected { peer: from.to_string(), reason: why.to_string() }),
                ]
            }
        };
        match ies.get(ie::CALLTOKEN) {
            None => Some(refuse("call token required")),
            Some([]) => {
                let tok = self.token(from, now.duration_since(self.epoch).as_secs());
                Some(vec![Output::Send(from, Self::apathetic(f, cmd::CALLTOKEN, Ies::default().str(ie::CALLTOKEN, &tok)))])
            }
            Some(t) if !self.token_valid(from, &String::from_utf8_lossy(t), now) => Some(refuse("bad call token")),
            Some(_) => None,
        }
    }

    /// `verified`: the caller passed the check of [`Output::Verify`] (and its call token was
    /// checked before that).
    fn inbound_new(&mut self, f: FullFrame, from: SocketAddr, verified: bool, now: Instant) -> Vec<Output> {
        let Some(ies) = Ies::parse(&f.payload) else { return vec![] };
        if !verified {
            if let Some(out) = self.check_token(&f, &ies, from, now) {
                return out;
            }
        }
        let user = ies.get_str(ie::USERNAME).unwrap_or_default();
        let called = ies.get_str(ie::CALLED_NUMBER).unwrap_or_else(|| "s".into());
        let caller = ies.get_str(ie::CALLING_NUMBER).unwrap_or_default();
        let allstar = self.cfg.profile == Profile::Allstar;
        let rule = self.cfg.accept.iter().find(|r| r.user == user && r.exten == called).cloned();
        let Some(rule) = rule else {
            return self.reject(&f, from, "no such user or number");
        };
        let caller_ok = rule.from.iter().any(|n| n == "*" || *n == caller) || (rule.from.is_empty() && !allstar);
        if !caller_ok {
            return self.reject(&f, from, "caller not allowed");
        }
        if allstar && (caller.is_empty() || caller == rule.exten) {
            return self.reject(&f, from, "caller has no node number");
        }
        if allstar && self.cfg.verify_callers && !verified {
            if self.verifying.len() >= MAX_CALLS || self.verifying.keys().filter(|(a, _)| a.ip() == from.ip()).count() >= MAX_CALLS_PER_ADDRESS {
                return self.reject(&f, from, "too many calls being checked");
            }
            let src_call = f.src_call;
            self.verifying.insert((from, src_call), (f, now));
            return vec![Output::Verify { from, src_call, node: caller }];
        }
        let theirs = ies.get_format(ie::CAPABILITY2, ie::CAPABILITY).unwrap_or(0);
        let wanted = ies.get_format(ie::FORMAT2, ie::FORMAT).unwrap_or(0);
        let ours = &self.cfg.formats;
        let fmt = if ours.contains(&wanted) { Some(wanted) } else { ours.iter().copied().find(|f| theirs & f != 0) };
        let Some(fmt) = fmt else {
            return self.reject(&f, from, "no common codec");
        };
        // On AllStar, a node that links again replaces its old link.
        if allstar {
            let old: Vec<u16> = self.calls.values().filter(|c| c.kind == Kind::Call && c.number == caller && c.local_node == rule.exten && !c.closing).map(|c| c.local).collect();
            let mut out = vec![];
            for l in old {
                out.extend(self.drop_call(l, "replaced by a new link from the same node", now));
            }
            let mut rest = self.accept_new(f, from, rule, caller, fmt, now);
            out.append(&mut rest);
            return out;
        }
        self.accept_new(f, from, rule, caller, fmt, now)
    }

    /// A peer starts registering (or releasing): challenge it.
    fn inbound_reg(&mut self, f: FullFrame, from: SocketAddr, now: Instant) -> Vec<Output> {
        let Some(ies) = Ies::parse(&f.payload) else { return vec![] };
        if let Some(out) = self.check_token(&f, &ies, from, now) {
            return out;
        }
        let user = ies.get_str(ie::USERNAME).unwrap_or_default();
        let Some(peer) = self.cfg.peers.iter().find(|p| p.user == user).cloned() else {
            return vec![
                Output::Send(from, Self::apathetic(&f, cmd::REGREJ, Ies::default().str(ie::CAUSE, "no such peer"))),
                Output::Event(Event::Rejected { peer: from.to_string(), reason: format!("registration for unknown peer {user:?}") }),
            ];
        };
        let mut call = self.new_call(from, f.src_call, true, now);
        call.kind = Kind::Registrar;
        call.iseq = f.oseq.wrapping_add(1);
        call.number = user.clone();
        call.state = CallState::Authenticating;
        call.reg_req = (ies.get_u16(ie::REFRESH).unwrap_or(0), f.is_iax(cmd::REGREL));
        let challenge = format!("{:09}", rand::random::<u32>() % 1_000_000_000);
        let b = call.iax(cmd::REGAUTH, Ies::default().u16(ie::AUTHMETHODS, AUTH_MD5).str(ie::CHALLENGE, &challenge).str(ie::USERNAME, &user), now);
        call.challenge = Some(challenge);
        call.secret = Some(peer.secret);
        let out = vec![Output::Send(from, b)];
        self.calls.insert(call.local, call);
        out
    }

    /// Start registering with `cfg.register[idx]`, or releasing the registration.
    fn register(&mut self, idx: usize, release: bool, now: Instant) -> Vec<Output> {
        let r = self.cfg.register[idx].clone();
        let mut call = self.new_call(r.server, 0, false, now);
        call.kind = Kind::Register(idx);
        call.number = r.user.clone();
        let c = if release { cmd::REGREL } else { cmd::REGREQ };
        let mut ies = Ies::default().str(ie::USERNAME, &r.user);
        if !release {
            ies = ies.u16(ie::REFRESH, r.refresh);
        }
        call.new_ies = Some((c, ies.clone()));
        let b = call.iax(c, ies.empty(ie::CALLTOKEN), now);
        self.regs[idx].txn = Some(call.local);
        let out = vec![Output::Send(r.server, b)];
        self.calls.insert(call.local, call);
        out
    }

    /// End a registration transaction; `failure` says why it did not finish.
    fn end_txn(&mut self, local: u16, failure: Option<&str>, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        let Some(call) = self.calls.remove(&local) else { return out };
        if let Kind::Register(i) = call.kind {
            self.regs[i].txn = None;
            if let Some(why) = failure {
                self.regs[i].granted = None;
                self.regs[i].next = now + self.cfg.redial;
                if !self.stopping {
                    let r = &self.cfg.register[i];
                    out.push(Output::Event(Event::RegistrationFailed { server: r.server.to_string(), user: r.user.clone(), reason: why.to_string() }));
                }
            }
        }
        out
    }

    fn accept_new(&mut self, f: FullFrame, from: SocketAddr, rule: Accept, caller: String, fmt: u64, now: Instant) -> Vec<Output> {
        let mut call = self.new_call(from, f.src_call, true, now);
        call.iseq = f.oseq.wrapping_add(1);
        call.number = caller;
        call.local_node = rule.exten.clone();
        call.format = fmt;
        call.rx_format = fmt;
        call.last_full_rx_ts = f.ts;
        let mut out = vec![];
        if let Some(secret) = rule.secret {
            let challenge = format!("{:09}", rand::random::<u32>() % 1_000_000_000);
            let b = call.iax(
                cmd::AUTHREQ,
                Ies::default().u16(ie::AUTHMETHODS, AUTH_MD5).str(ie::CHALLENGE, &challenge).str(ie::USERNAME, &rule.user),
                now,
            );
            call.challenge = Some(challenge);
            call.secret = Some(secret);
            call.state = CallState::Authenticating;
            out.push(Output::Send(from, b));
        } else {
            self.answer(&mut call, now, &mut out);
        }
        self.calls.insert(call.local, call);
        out
    }

    fn answer(&self, call: &mut Call, now: Instant, out: &mut Vec<Output>) {
        let mut ies = Ies::default().u32(ie::FORMAT, call.format as u32);
        ies.0.push((ie::FORMAT2, wide(call.format)));
        let b = call.iax(cmd::ACCEPT, ies, now);
        out.push(Output::Send(call.peer, b));
        let b = call.control(control::ANSWER, now);
        out.push(Output::Send(call.peer, b));
        self.up(call, now, out);
    }

    fn up(&self, call: &mut Call, now: Instant, out: &mut Vec<Output>) {
        call.state = CallState::Up;
        out.push(Output::Event(Event::CallUp {
            call: call.local,
            remote: call.number.clone(),
            peer: call.peer.to_string(),
            inbound: call.inbound,
            format: format_name(call.format),
        }));
        if self.cfg.profile == Profile::Allstar {
            let b = call.text(NEWKEY1, now);
            out.push(Output::Send(call.peer, b));
            call.newkey_repeat = Some(now + Duration::from_millis(500));
        }
    }

    fn drop_call(&mut self, local: u16, reason: &str, now: Instant) -> Vec<Output> {
        if self.calls.get(&local).is_some_and(|c| c.kind != Kind::Call) {
            return self.end_txn(local, Some(reason), now);
        }
        let mut out = vec![];
        if let Some(call) = self.calls.get_mut(&local) {
            if call.closing || call.leave_at.is_some() {
                return out;
            }
            call.end_rx(now, &mut out);
            call.tx = None;
            // An AllStar node that drops a link on purpose says so first; otherwise the other node
            // treats the hangup as a lost link and keeps it listed for its reconnect grace. The
            // node told hangs up itself, so either way we wait for its HANGUP before sending ours.
            if self.cfg.profile == Profile::Allstar && call.state == CallState::Up {
                let lead = if reason == FAR_END_DISCONNECT {
                    DISCONNECTED_LEAD
                } else {
                    let b = call.text(DISCONNECT, now);
                    out.push(Output::Send(call.peer, b));
                    DISCONNECT_LEAD
                };
                call.leave_at = Some((now + lead, reason.to_string()));
            } else {
                let b = call.hangup(reason, now);
                out.push(Output::Send(call.peer, b));
            }
            out.push(Output::Event(Event::CallDown { call: local, remote: call.number.clone(), reason: reason.to_string() }));
            self.note_dial_down(local, now);
        }
        out
    }

    /// The far end ended the call, or it failed: forget it now.
    fn remove_call(&mut self, local: u16, reason: &str, now: Instant) -> Vec<Output> {
        if self.calls.get(&local).is_some_and(|c| c.kind != Kind::Call) {
            return self.end_txn(local, Some(reason), now);
        }
        let mut out = vec![];
        if let Some(mut call) = self.calls.remove(&local) {
            call.end_rx(now, &mut out);
            // A call we were already hanging up was reported down then.
            if !call.closing && call.leave_at.is_none() {
                out.push(Output::Event(Event::CallDown { call: local, remote: call.number.clone(), reason: reason.to_string() }));
            }
            self.note_dial_down(local, now);
        }
        out
    }

    fn note_dial_down(&mut self, local: u16, now: Instant) {
        for d in &mut self.dials {
            if d.0 == Some(local) {
                *d = (None, now + self.cfg.redial);
            }
        }
    }

    fn call_frame(&mut self, local: u16, f: FullFrame, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        let profile = self.cfg.profile;
        let Some(call) = self.calls.get_mut(&local) else { return out };
        let peer = call.peer;

        // Call token: resend the NEW with the token, sequence numbers restarted.
        if f.is_iax(cmd::CALLTOKEN) {
            if call.state == CallState::Dialing && !call.inbound && call.remote == 0 {
                let tok = Ies::parse(&f.payload).and_then(|i| i.get_str(ie::CALLTOKEN)).unwrap_or_default();
                if let Some((c, ies)) = call.new_ies.clone() {
                    call.oseq = 0;
                    call.iseq = 0;
                    call.pending.clear();
                    let b = call.iax(c, ies.str(ie::CALLTOKEN, &tok), now);
                    out.push(Output::Send(peer, b));
                }
            }
            return out;
        }
        if call.remote == 0 {
            call.remote = f.src_call;
        }
        if f.src_call != call.remote {
            return out;
        }
        call.last_rx = now;

        // Sequencing (RFC 5456 §7): in order, a duplicate to re-acknowledge, or a gap.
        if f.oseq != call.iseq && !f.is_unsequenced() {
            if call.iseq.wrapping_sub(f.oseq) < 128 {
                let b = call.ack(f.ts, now);
                out.push(Output::Send(peer, b));
            } else {
                let ts = call.ms(now);
                let b = call.full(ftype::IAX, u64::from(cmd::VNAK), vec![], ts, now, Send::Once);
                out.push(Output::Send(peer, b));
            }
            return out;
        }
        if !f.is_unsequenced() {
            call.iseq = call.iseq.wrapping_add(1);
        }
        // Implicit acknowledgement of everything we sent before f.iseq.
        let mut acked_final = false;
        call.pending.retain(|p| {
            let before = (p.seq.wrapping_sub(f.iseq) as i8) < 0;
            if before && p.fin {
                acked_final = true;
            }
            !before
        });
        if acked_final || (call.closing && call.pending.is_empty()) {
            self.calls.remove(&local);
            return out;
        }
        if !f.is_unsequenced() {
            let b = call.ack(f.ts, now);
            out.push(Output::Send(peer, b));
        }

        match f.ftype {
            ftype::IAX => match f.subclass as u32 {
                cmd::PING => {
                    let b = call.full(ftype::IAX, u64::from(cmd::PONG), vec![], f.ts, now, Send::Reliable);
                    out.push(Output::Send(peer, b));
                }
                cmd::LAGRQ => {
                    let b = call.full(ftype::IAX, u64::from(cmd::LAGRP), vec![], f.ts, now, Send::Reliable);
                    out.push(Output::Send(peer, b));
                }
                cmd::VNAK => {
                    // Resend what the far end is missing, but not a frame we put on the wire in
                    // the last VNAK_HOLDOFF: a frame that keeps getting lost must not turn each
                    // VNAK into another burst.
                    for p in call.pending.iter_mut().filter(|p| (p.seq.wrapping_sub(f.iseq) as i8) >= 0) {
                        if now.duration_since(p.sent) < VNAK_HOLDOFF {
                            continue;
                        }
                        p.frame.iseq = call.iseq;
                        p.frame.retransmit = true;
                        p.sent = now;
                        out.push(Output::Send(peer, p.frame.encode()));
                    }
                }
                cmd::HANGUP | cmd::REJECT | cmd::INVAL => {
                    let why = Ies::parse(&f.payload).and_then(|i| i.get_str(ie::CAUSE)).unwrap_or_else(|| "hung up".into());
                    let reason = if f.is_iax(cmd::REJECT) { format!("rejected: {why}") } else { why };
                    out.extend(self.remove_call(local, &reason, now));
                }
                cmd::REGAUTH if matches!(call.kind, Kind::Register(_)) && call.state == CallState::Dialing => {
                    let Kind::Register(i) = call.kind else { unreachable!() };
                    let ies = Ies::parse(&f.payload).unwrap_or_default();
                    let methods = ies.get_u16(ie::AUTHMETHODS).unwrap_or(0);
                    let challenge = ies.get_str(ie::CHALLENGE).unwrap_or_default();
                    let r = self.cfg.register[i].clone();
                    if methods & AUTH_MD5 == 0 {
                        out.extend(self.end_txn(local, Some("server wants authentication other than MD5"), now));
                        return out;
                    }
                    let (c, _) = call.new_ies.clone().unwrap_or((cmd::REGREQ, Ies::default()));
                    let mut ies = Ies::default().str(ie::USERNAME, &r.user);
                    if c == cmd::REGREQ {
                        ies = ies.u16(ie::REFRESH, r.refresh);
                    }
                    let b = call.iax(c, ies.str(ie::MD5_RESULT, &md5_hex(&[&challenge, &r.secret])), now);
                    out.push(Output::Send(peer, b));
                }
                cmd::REGACK if matches!(call.kind, Kind::Register(_)) => {
                    let Kind::Register(i) = call.kind else { unreachable!() };
                    let release = call.new_ies.as_ref().is_some_and(|(c, _)| *c == cmd::REGREL);
                    let ies = Ies::parse(&f.payload).unwrap_or_default();
                    let refresh = ies.get_u16(ie::REFRESH).unwrap_or(60).max(1);
                    let apparent = ies.get(ie::APPARENT_ADDR).and_then(decode_addr).map(|a| a.to_string());
                    out.extend(self.end_txn(local, None, now));
                    let r = &self.cfg.register[i];
                    let st = &mut self.regs[i];
                    if release {
                        st.granted = None;
                    } else {
                        st.granted = Some(refresh);
                        // Refresh at 5/6 of the period, as common servers expect.
                        st.next = now + Duration::from_millis(u64::from(refresh) * 1000 * 5 / 6);
                        out.push(Output::Event(Event::Registered { server: r.server.to_string(), user: r.user.clone(), refresh, apparent }));
                    }
                }
                cmd::REGREJ if matches!(call.kind, Kind::Register(_)) => {
                    let why = Ies::parse(&f.payload).and_then(|i| i.get_str(ie::CAUSE)).unwrap_or_else(|| "rejected".into());
                    out.extend(self.end_txn(local, Some(&format!("rejected: {why}")), now));
                }
                cmd::REGREQ | cmd::REGREL if call.kind == Kind::Registrar && call.state == CallState::Authenticating => {
                    let got = Ies::parse(&f.payload).and_then(|i| i.get_str(ie::MD5_RESULT)).unwrap_or_default();
                    let want = md5_hex(&[call.challenge.as_deref().unwrap_or(""), call.secret.as_deref().unwrap_or("")]);
                    let user = call.number.clone();
                    call.state = CallState::Accepted;
                    call.closing = true;
                    if !got.eq_ignore_ascii_case(&want) {
                        let b = call.full(ftype::IAX, u64::from(cmd::REGREJ), Ies::default().str(ie::CAUSE, "authentication failed").encode(), f.ts, now, Send::Final);
                        out.push(Output::Send(peer, b));
                        out.push(Output::Event(Event::Rejected { peer: peer.to_string(), reason: format!("registration for {user:?}: authentication failed") }));
                        return out;
                    }
                    let (asked, release) = call.reg_req;
                    let release = release || f.is_iax(cmd::REGREL);
                    let refresh = if release { 0 } else { grant(ies_refresh(&f.payload).unwrap_or(asked)) };
                    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let mut ies = Ies::default().str(ie::USERNAME, &user).u32(ie::DATETIME, datetime(unix));
                    if !release {
                        ies = ies.u16(ie::REFRESH, refresh);
                        ies.0.push((ie::APPARENT_ADDR, encode_addr(peer)));
                    }
                    let b = call.full(ftype::IAX, u64::from(cmd::REGACK), ies.encode(), f.ts, now, Send::Final);
                    out.push(Output::Send(peer, b));
                    if release {
                        if self.registry.remove(&user).is_some() {
                            out.push(Output::Event(Event::PeerUnregistered { user, reason: "released".into() }));
                        }
                    } else {
                        // Kept 10 s past the refresh, for a late re-registration.
                        self.registry.insert(user.clone(), (peer, now + Duration::from_secs(u64::from(refresh) + 10), refresh));
                        out.push(Output::Event(Event::PeerRegistered { user, peer: peer.to_string(), refresh }));
                    }
                }
                cmd::AUTHREQ if !call.inbound && call.state == CallState::Dialing => {
                    let ies = Ies::parse(&f.payload).unwrap_or_default();
                    let methods = ies.get_u16(ie::AUTHMETHODS).unwrap_or(0);
                    let challenge = ies.get_str(ie::CHALLENGE).unwrap_or_default();
                    match (&call.secret, methods & AUTH_MD5 != 0) {
                        (Some(s), true) => {
                            let r = md5_hex(&[&challenge, s]);
                            let b = call.iax(cmd::AUTHREP, Ies::default().str(ie::MD5_RESULT, &r), now);
                            out.push(Output::Send(peer, b));
                        }
                        _ => out.extend(self.drop_call(local, "authentication needed that we cannot give (MD5 secret only)", now)),
                    }
                }
                cmd::AUTHREP if call.inbound && call.state == CallState::Authenticating => {
                    let got = Ies::parse(&f.payload).and_then(|i| i.get_str(ie::MD5_RESULT)).unwrap_or_default();
                    let want = md5_hex(&[call.challenge.as_deref().unwrap_or(""), call.secret.as_deref().unwrap_or("")]);
                    if got.eq_ignore_ascii_case(&want) {
                        let mut c = self.calls.remove(&local).expect("present");
                        self.answer(&mut c, now, &mut out);
                        self.calls.insert(local, c);
                    } else {
                        let b = call.full(ftype::IAX, u64::from(cmd::REJECT), Ies::default().str(ie::CAUSE, "authentication failed").encode(), f.ts, now, Send::Final);
                        call.closing = true;
                        out.push(Output::Send(peer, b));
                        out.push(Output::Event(Event::Rejected { peer: peer.to_string(), reason: "authentication failed".into() }));
                    }
                }
                cmd::ACCEPT if !call.inbound => {
                    let ies = Ies::parse(&f.payload).unwrap_or_default();
                    let fmt = ies.get_format(ie::FORMAT2, ie::FORMAT).unwrap_or(format::ULAW);
                    if self.cfg.formats.contains(&fmt) {
                        call.format = fmt;
                        call.rx_format = fmt;
                        if call.state == CallState::Dialing {
                            call.state = CallState::Accepted;
                        }
                    } else {
                        out.extend(self.drop_call(local, &format!("far end chose {}, which we do not offer", format_name(fmt)), now));
                    }
                }
                cmd::QUELCH => call.quelched = true,
                cmd::UNQUELCH => call.quelched = false,
                _ => {}
            },
            ftype::CONTROL => match f.subclass as u32 {
                control::ANSWER if !call.inbound && call.state != CallState::Up => {
                    let mut c = self.calls.remove(&local).expect("present");
                    self.up(&mut c, now, &mut out);
                    self.calls.insert(local, c);
                }
                control::HANGUP | control::BUSY | control::CONGESTION => {
                    let why = match f.subclass as u32 {
                        control::BUSY => "busy",
                        control::CONGESTION => "congestion",
                        _ => "hung up",
                    };
                    out.extend(self.drop_call(local, why, now));
                }
                control::KEY => call.keying = Keying::Explicit,
                control::UNKEY => {
                    call.end_rx(now, &mut out);
                }
                _ => {}
            },
            ftype::VOICE => {
                call.rx_format = f.subclass;
                call.last_full_rx_ts = f.ts;
                if call.state == CallState::Up {
                    call.voice_in(&f.payload, f.ts, now, &mut out);
                }
            }
            ftype::TEXT => {
                let end = f.payload.iter().position(|&c| c == 0).unwrap_or(f.payload.len());
                let text = String::from_utf8_lossy(&f.payload[..end]).to_string();
                let remote = call.number.clone();
                if profile == Profile::Allstar && text == NEWKEY1 {
                    call.keying = Keying::Implicit;
                } else if profile == Profile::Allstar && text == NEWKEY {
                    if call.keying != Keying::Explicit {
                        call.keying = Keying::Explicit;
                        let b = call.text(NEWKEY, now);
                        out.push(Output::Send(peer, b));
                    }
                } else if profile == Profile::Allstar && text == DISCONNECT {
                    out.extend(self.drop_call(local, FAR_END_DISCONNECT, now));
                } else if let Some(d) = (profile == Profile::Allstar).then(|| link_dtmf(&text, &call.local_node)).flatten() {
                    call.dtmf_in(d, &mut out);
                } else {
                    out.push(Output::Event(Event::Text { remote, text }));
                }
            }
            // DTMF end (a begin frame, type 12, is not needed).
            ftype::DTMF => {
                if let Ok(d) = u8::try_from(f.subclass) {
                    call.dtmf_in(d as char, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    /// Send a routed frame to every answered call.
    pub fn send_frame(&mut self, f: &PcmFrame, now: Instant) -> Vec<Output> {
        self.send_frame_to(None, f, now)
    }

    /// Send a routed frame to the answered calls of one of our numbers (on AllStar, one of our
    /// nodes), or to every answered call.
    pub fn send_frame_to(&mut self, node: Option<&str>, f: &PcmFrame, now: Instant) -> Vec<Output> {
        if let Some(d) = f.dtmf {
            return self.send_dtmf(node, d, now);
        }
        self.send_voice(&|c: &Call| node.is_none_or(|n| c.local_node == n), f, now)
    }

    /// Send voice (or the end of it) on the answered calls `mine` picks.
    fn send_voice(&mut self, mine: &dyn Fn(&Call) -> bool, f: &PcmFrame, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        for call in self.calls.values_mut().filter(|c| c.kind == Kind::Call && c.state == CallState::Up && !c.closing && c.leave_at.is_none() && mine(c)) {
            if f.last {
                if call.tx.take().is_some() && call.keying == Keying::Explicit {
                    let b = call.control(control::UNKEY, now);
                    out.push(Output::Send(call.peer, b));
                }
                continue;
            }
            if f.pcm.len() != PCM_FRAME_BYTES || call.quelched {
                continue;
            }
            if call.tx.is_none() {
                let floor = call.last_voice_ts.map_or(0, |t| t + 20);
                call.tx = Some(Tx { base: call.ms(now).max(floor), n: 0, last: now, behind: 0 });
                if call.keying == Keying::Explicit {
                    let b = call.control(control::KEY, now);
                    out.push(Output::Send(call.peer, b));
                }
            }
            let real = call.ms(now);
            let tx = call.tx.as_mut().expect("set above");
            let mut ts = tx.base + 20 * tx.n;
            // A source slower than real time would let the timestamps fall behind the clock,
            // and the far end's jitter buffer grow to match: catch up once 40 ms behind for
            // LAG_FRAMES frames. A single late frame does not count: jumping ahead for it leaves
            // a gap the far end fills with a made-up frame, and the audio after it plays late.
            if real > ts + MAX_TS_LAG {
                tx.behind += 1;
            } else {
                tx.behind = 0;
            }
            if tx.behind >= LAG_FRAMES {
                tx.base = real - 20 * tx.n;
                ts = real;
                tx.behind = 0;
            }
            tx.n += 1;
            tx.last = now;
            let payload = call.encode(&f.pcm);
            let full = call.last_voice_ts.is_none_or(|t| (t >> 16) != (ts >> 16));
            call.last_voice_ts = Some(ts);
            let b = if full {
                call.full(ftype::VOICE, call.format, payload, ts, now, Send::Reliable)
            } else {
                MiniFrame { src_call: call.local, ts: ts as u16, payload }.encode()
            };
            out.push(Output::Send(call.peer, b));
        }
        out
    }

    /// Send a DTMF digit on every answered call: an AllStar link carries it as a `D` text
    /// addressed to the far node, a plain call as a DTMF frame.
    fn send_dtmf(&mut self, node: Option<&str>, d: char, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        if !olu_core::is_dtmf(d) {
            return out;
        }
        let allstar = self.cfg.profile == Profile::Allstar;
        let mine = |c: &Call| node.is_none_or(|n| c.local_node == n);
        for call in self.calls.values_mut().filter(|c| c.kind == Kind::Call && c.state == CallState::Up && !c.closing && c.leave_at.is_none() && mine(c)) {
            let b = if allstar {
                self.dtmf_seq = self.dtmf_seq.wrapping_add(1);
                let t = format!("D {} {} {} {d}", call.number, call.local_node, self.dtmf_seq);
                call.text(&t, now)
            } else {
                let ts = call.ms(now);
                call.full(ftype::DTMF, d as u64, vec![], ts, now, Send::Reliable)
            };
            out.push(Output::Send(call.peer, b));
        }
        out
    }

    /// The answer to [`Output::Verify`]: Ok answers the held call, Err refuses it with the reason.
    /// Nothing happens if the call is no longer held (it timed out).
    pub fn verified(&mut self, from: SocketAddr, src_call: u16, result: Result<(), String>, now: Instant) -> Vec<Output> {
        let Some((f, _)) = self.verifying.remove(&(from, src_call)) else { return vec![] };
        match result {
            Ok(()) => self.inbound_new(f, from, true, now),
            Err(why) => self.reject(&f, from, &why),
        }
    }

    /// Calls held for [`Output::Verify`] and not yet answered: (address, call number, node). A
    /// new owner of this endpoint (after a restart) checks them again.
    pub fn pending_verifications(&self) -> Vec<(SocketAddr, u16, String)> {
        self.verifying
            .iter()
            .map(|((from, src), (f, _))| (*from, *src, Ies::parse(&f.payload).and_then(|i| i.get_str(ie::CALLING_NUMBER)).unwrap_or_default()))
            .collect()
    }

    /// Send a routed frame only to the answered calls with node (or number) `remote`.
    pub fn send_frame_to_remote(&mut self, remote: &str, f: &PcmFrame, now: Instant) -> Vec<Output> {
        if f.dtmf.is_some() {
            return vec![];
        }
        self.send_voice(&|c: &Call| c.number == remote, f, now)
    }

    /// Send a text on one answered call (`remote`: its node or number), or on every one.
    pub fn send_text(&mut self, remote: Option<&str>, text: &str, now: Instant) -> Vec<Output> {
        let mut out = vec![];
        for call in self.calls.values_mut().filter(|c| c.kind == Kind::Call && c.state == CallState::Up && !c.closing && c.leave_at.is_none() && remote.is_none_or(|r| c.number == r)) {
            let b = call.text(text, now);
            out.push(Output::Send(call.peer, b));
        }
        out
    }

    /// Add an outbound call to keep up, from now on. The same number (from the same local
    /// number) is not added twice; one that was unlinked is dialled again.
    pub fn link(&mut self, d: Dial, now: Instant) {
        if let Some(i) = self.cfg.dial.iter().position(|x| x.exten == d.exten && x.caller == d.caller) {
            // Its address may have changed: the next attempt goes to the new one (a call that
            // is up stays where it is).
            self.cfg.dial[i] = d;
            if self.dial_off[i] {
                self.dial_off[i] = false;
                self.dials[i].1 = now;
            }
            return;
        }
        self.cfg.dial.push(d);
        self.dials.push((None, now));
        self.dial_off.push(false);
    }

    /// Stop keeping up calls to `remote`, and end every call with it, whichever side placed it.
    pub fn unlink(&mut self, remote: &str, now: Instant) -> Vec<Output> {
        for (i, d) in self.cfg.dial.iter().enumerate() {
            if d.exten == remote {
                self.dial_off[i] = true;
            }
        }
        let locals: Vec<u16> = self.calls.values().filter(|c| c.kind == Kind::Call && c.number == remote && !c.closing && c.leave_at.is_none()).map(|c| c.local).collect();
        let mut out = vec![];
        for l in locals {
            out.extend(self.drop_call(l, "unlinked", now));
        }
        out
    }

    /// Call every 20–100 ms: dialling, retransmission, keepalives, and receive/transmit timeouts.
    /// Change the address of outbound call `idx` (its hostname resolved differently). A call that
    /// is up stays where it is; the next attempt uses the new address.
    pub fn set_dial_addr(&mut self, idx: usize, addr: SocketAddr) {
        if let Some(Dial { peer: Target::Addr(a), .. }) = self.cfg.dial.get_mut(idx) {
            *a = addr;
        }
    }

    /// Change the server of registration `idx` (its hostname resolved differently); the next
    /// registration goes there.
    pub fn set_register_server(&mut self, idx: usize, addr: SocketAddr) {
        if let Some(r) = self.cfg.register.get_mut(idx) {
            r.server = addr;
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        self.failures.retain(|_, f| f.2.is_some_and(|t| now < t) || now.duration_since(f.1) <= FAIL_WINDOW);
        let mut out = vec![];
        if !self.stopping {
            for i in 0..self.regs.len() {
                if self.regs[i].txn.is_none() && now >= self.regs[i].next {
                    out.extend(self.register(i, false, now));
                }
            }
        }
        let expired: Vec<String> = self.registry.iter().filter(|(_, (_, exp, _))| now >= *exp).map(|(u, _)| u.clone()).collect();
        for user in expired {
            self.registry.remove(&user);
            out.push(Output::Event(Event::PeerUnregistered { user, reason: "expired".into() }));
        }
        let late: Vec<(SocketAddr, u16)> = self.verifying.iter().filter(|(_, (_, t))| now.duration_since(*t) >= VERIFY_TIMEOUT).map(|(k, _)| *k).collect();
        for k in late {
            let (f, _) = self.verifying.remove(&k).expect("listed");
            out.extend(self.reject(&f, k.0, "node lookup timed out"));
        }
        for i in 0..self.dials.len() {
            if self.dials[i].0.is_none() && !self.dial_off[i] && now >= self.dials[i].1 && !self.linked_in(&self.cfg.dial[i].exten) {
                out.extend(self.dial(i, now));
            }
        }
        let locals: Vec<u16> = self.calls.keys().copied().collect();
        for local in locals {
            let mut failed: Option<String> = None;
            let rx_timeout = self.cfg.rx_timeout;
            let (ping_interval, dead_after) = (self.cfg.ping_interval, self.cfg.dead_after);
            let Some(call) = self.calls.get_mut(&local) else { continue };
            let peer = call.peer;
            let iseq = call.iseq;
            for p in call.pending.iter_mut().filter(|p| now >= p.next) {
                if p.tries >= MAX_RETRIES {
                    failed = Some(if p.fin { String::new() } else { "no acknowledgement from the far end".into() });
                    break;
                }
                p.tries += 1;
                p.next = now + Duration::from_millis(500 << p.tries.min(3));
                p.frame.iseq = iseq;
                p.frame.retransmit = true;
                p.sent = now;
                out.push(Output::Send(peer, p.frame.encode()));
            }
            if let Some(why) = failed {
                if call.closing || why.is_empty() {
                    self.calls.remove(&local);
                } else {
                    out.extend(self.drop_call(local, &why, now));
                }
                continue;
            }
            if call.closing {
                if call.pending.is_empty() {
                    self.calls.remove(&local);
                }
                continue;
            }
            if call.ring_until.is_some_and(|t| now >= t) && call.state != CallState::Up {
                call.ring_until = None;
                out.extend(self.drop_call(local, "no answer", now));
                continue;
            }
            if let Some((at, why)) = call.leave_at.clone() {
                if now >= at {
                    call.leave_at = None;
                    let b = call.hangup(&why, now);
                    out.push(Output::Send(peer, b));
                }
                continue;
            }
            call.play(now, &mut out);
            if call.rx.is_some_and(|(_, t)| now.duration_since(t) > rx_timeout) {
                call.end_rx(now, &mut out);
            }
            if call.tx.as_ref().is_some_and(|t| now.duration_since(t.last) > Duration::from_millis(500)) {
                call.tx = None;
                if call.keying == Keying::Explicit {
                    let b = call.control(control::UNKEY, now);
                    out.push(Output::Send(peer, b));
                }
            }
            if call.newkey_repeat.is_some_and(|t| now >= t) {
                call.newkey_repeat = None;
                let b = call.text(NEWKEY1, now);
                out.push(Output::Send(peer, b));
            }
            if call.state == CallState::Up && now.duration_since(call.last_ping) >= ping_interval {
                call.last_ping = now;
                let b = call.iax(cmd::PING, Ies::default(), now);
                out.push(Output::Send(peer, b));
            }
            if now.duration_since(call.last_rx) > dead_after {
                out.extend(self.drop_call(local, "nothing heard from the far end", now));
            }
        }
        out
    }

    /// True once every call has been hung up and its HANGUP acknowledged (or given up on). Keep
    /// calling `tick` after `shutdown` until this holds, for at most a couple of seconds.
    pub fn is_idle(&self) -> bool {
        self.calls.is_empty()
    }

    /// Start hanging up every call; finish with `tick` until `is_idle`.
    pub fn shutdown(&mut self, now: Instant) -> Vec<Output> {
        self.stopping = true;
        let locals: Vec<u16> = self.calls.keys().copied().collect();
        let mut out = vec![];
        for l in locals {
            out.extend(self.drop_call(l, "shutting down", now));
        }
        // Tell servers we are gone, rather than leave them calling a dead address until expiry.
        for i in 0..self.regs.len() {
            if self.regs[i].granted.is_some() {
                out.extend(self.register(i, true, now));
            }
        }
        for d in &mut self.dials {
            d.0 = None;
            d.1 = now + Duration::from_secs(3600);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apparent_addr_round_trips() {
        for a in ["127.0.0.1:4569", "[2001:db8::7]:4570"] {
            let a: SocketAddr = a.parse().unwrap();
            assert_eq!(decode_addr(&encode_addr(a)), Some(a));
        }
        let v4 = encode_addr("10.1.2.3:4569".parse().unwrap());
        assert_eq!(v4, [2, 0, 0x11, 0xd9, 10, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(decode_addr(&[1, 2]), None);
    }

    #[test]
    fn datetime_packing() {
        // 2024-02-29 13:45:58 UTC.
        assert_eq!(datetime(1_709_214_358), 24 << 25 | 2 << 21 | 29 << 16 | 13 << 11 | 45 << 5 | 29);
        assert_eq!(datetime(946_684_800), 1 << 21 | 1 << 16);
    }
}

