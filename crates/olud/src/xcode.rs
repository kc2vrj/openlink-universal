//! Cross-mode bridges: each stream is decoded once to PCM and encoded once for every other mode
//! on the bridge. Between DMR, NXDN and YSF, which all carry AMBE+2 half-rate, the vocoder's
//! parameter bits are passed on instead (only the framing and FEC change), so no second
//! vocoder pass degrades the speech. The transcoder joins each mode's router as one more member,
//! so members of the same mode still hear each other directly.

use crate::pass::PassMsg;
use crate::status::{Shared, SystemStatus};
use olu_codec::ambe2::{dmr_to_params, params_to_dmr};
use olu_codec::{Decoder, Encoder, Profile, Registry};
use olu_core::{BridgeFrame, PcmFrame};
use olu_m17::frame::{DataType, FN_LAST};
use olu_m17::{Address, Lsf, StreamFrame, TypeField};
use olu_p25::frame::{record_len, ALGID_CLEAR, END, REC_ALGID, REC_DST, REC_SRC};
use olu_dmr::burst::{classify, Burst, CallBuilder, AMBE_BYTES};
use olu_dmr::lc::{Lc, LC_OPT_GROUP};
use olu_dmr::Dmrd;
use olu_dstar::{Call, DvFrame, Header};
use olu_p25::DataFrame;
use olu_ysf::voice::{content as ysf_content, CallBuilder as YsfCall, Content as YsfContent};
use olu_nxdn::voice::{content as nxdn_content, CallBuilder as NxdnCall, Content as NxdnContent};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// A stream with no frames for this long has ended.
const STREAM_TIMEOUT: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Family {
    M17,
    Analog,
    P25,
    Dstar,
    Dmr,
    Nxdn,
    Ysf,
}

impl Family {
    pub(crate) fn from_name(n: &str) -> Option<Family> {
        match n {
            "m17" => Some(Family::M17),
            "analog" => Some(Family::Analog),
            "p25" => Some(Family::P25),
            "dstar" => Some(Family::Dstar),
            "dmr" => Some(Family::Dmr),
            "nxdn" => Some(Family::Nxdn),
            "ysf" => Some(Family::Ysf),
            _ => None,
        }
    }

    /// The profile this family's audio is sent in; None for PCM. YSF sends V/D mode 2 (AMBE+2)
    /// or, with `ysf_full_rate`, Voice FR (IMBE).
    fn send_profile(self, ysf_full_rate: bool) -> Option<Profile> {
        match self {
            Family::Ysf if ysf_full_rate => Some(Profile::Imbe),
            Family::M17 => Some(Profile::Codec2_3200),
            Family::Analog => None,
            Family::P25 => Some(Profile::Imbe),
            Family::Dstar => Some(Profile::AmbeDstar),
            Family::Dmr => Some(Profile::Ambe2Dmr),
            Family::Nxdn | Family::Ysf => Some(Profile::Ambe2),
        }
    }

    /// PCM samples per sent frame.
    fn frame_samples(self) -> usize {
        match self {
            Family::M17 => 320,
            Family::Analog | Family::P25 | Family::Dstar => 160,
            // A DMR voice burst carries three 20 ms frames.
            Family::Dmr => 480,
            // An NXDN frame carries four (80 ms).
            Family::Nxdn => 640,
            // A YSF V/D mode 2 or Voice FR frame carries five (100 ms).
            Family::Ysf => 800,
        }
    }
}

/// The vocoder parameters a profile carries, and their size: streams pass between profiles of the
/// same vocoder without decoding (DMR, NXDN and YSF DN share AMBE+2; P25 and YSF VW share IMBE).
fn params_size(p: Profile) -> Option<usize> {
    match p {
        Profile::Ambe2 | Profile::Ambe2Dmr => Some(7),
        Profile::Imbe => Some(11),
        _ => None,
    }
}

/// A received coded frame as vocoder parameters.
fn to_params(p: Profile, f: &[u8]) -> Option<Vec<u8>> {
    match (p, f.len()) {
        (Profile::Ambe2Dmr, 9) => Some(dmr_to_params(f.try_into().expect("9 bytes")).0.to_vec()),
        (Profile::Ambe2, 7) => {
            let mut v = f.to_vec();
            v[6] &= 0x80;
            Some(v)
        }
        (Profile::Imbe, 11) => Some(f.to_vec()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Emit {
    M17(StreamFrame),
    Analog(PcmFrame),
    P25(DataFrame),
    Dstar(DvFrame),
    Dmr(Dmrd),
    Nxdn(olu_nxdn::DataFrame),
    Ysf(olu_ysf::DataFrame),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Stats {
    pub streams: u64,
    pub frames_in: u64,
    pub frames_out: u64,
    /// Streams not transcoded: encrypted, data only, or a profile no provider decodes.
    pub refused: u64,
    pub codec_errors: u64,
    /// AMBE+2 frames passed between DMR, NXDN and YSF without decoding.
    pub passed: u64,
    /// Time spent handling input (decoding, mixing, encoding), in microseconds: in all, and the
    /// longest single input. With 20 ms of audio per voice frame, busy_us over frames_in says how
    /// much of real time one stream costs.
    pub busy_us: u64,
    pub max_us: u64,
    /// Streams refused because the bridge was transcoding max_streams already.
    pub over_capacity: u64,
}

/// Who transcoded audio is from, where its source does not say in the destination's terms.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ident {
    /// M17 source address.
    pub callsign: Address,
    /// P25 and DMR (and later NXDN) source ID.
    pub radio_id: u32,
    /// D-STAR MY callsign.
    pub dstar: Call,
    /// DMR talkgroup the transcoder's calls go to (the router maps it to each member's).
    pub dmr_tg: u32,
    /// NXDN source ID (16 bits).
    pub nxdn_id: u16,
    /// NXDN talkgroup of the transcoder's calls (each NXDN system re-addresses the header and
    /// trailer to its own; the SACCH of voice frames keeps this one).
    pub nxdn_tg: u16,
    /// YSF: the gateway callsign of the transcoder's calls, and their source when the speaker
    /// has no callsign.
    pub ysf: olu_ysf::Callsign,
    /// YSF: send Voice FR ("VW", IMBE) instead of V/D mode 2.
    pub ysf_full_rate: bool,
    /// Level control's target speech level, dBFS; None for none.
    pub level_dbfs: Option<f64>,
    /// The stream comes from an analog mode, whose numeric sources are mostly AllStar node
    /// numbers: only a 7-digit one (a DMR ID, as DVSwitch sends) is kept as a DMR or P25 source,
    /// and none as an NXDN one. Set per stream.
    pub analog_src: bool,
    /// High-pass filter corner for analog input, Hz; None for none.
    pub highpass_hz: Option<f64>,
    /// Analog input: the noise expander (level::Expander).
    pub expander: bool,
}

/// An encoder shared by a stream's outputs that send the same vocoder (DMR, NXDN and YSF DN all
/// send AMBE+2; P25 and YSF VW, IMBE): each frame of audio is encoded once, and every output
/// reads it by its frame index. All outputs are fed the same audio in the same order.
pub(crate) struct SharedEnc {
    enc: Box<dyn Encoder>,
    /// Frame index of `frames[0]`.
    first: u64,
    frames: std::collections::VecDeque<Option<Vec<u8>>>,
}

/// Frames kept for the outputs that are behind (they differ by a few frames: 3 for DMR, 4 for
/// NXDN, 5 for YSF).
const SHARED_KEEP: usize = 64;

impl SharedEnc {
    fn new(enc: Box<dyn Encoder>) -> SharedEnc {
        SharedEnc { enc, first: 0, frames: Default::default() }
    }

    fn profile(&self) -> Profile {
        self.enc.profile()
    }

    /// Frame `idx` of the stream, whose audio is `pcm`: encoded now if it is the next one, from
    /// the cache if another output got it first. `None` if encoding failed.
    fn frame(&mut self, idx: u64, pcm: &[i16], stats: &mut Stats) -> Option<Vec<u8>> {
        let next = self.first + self.frames.len() as u64;
        if idx < self.first || idx > next {
            // Not expected: outputs read in order and stay within SHARED_KEEP of each other.
            tracing::debug!(idx, first = self.first, next, "shared encoder read out of order");
            self.first = idx;
            self.frames.clear();
        }
        if idx >= self.first + self.frames.len() as u64 {
            let r = match self.enc.encode(pcm) {
                Ok(b) => Some(b),
                Err(e) => {
                    stats.codec_errors += 1;
                    tracing::warn!(error = %e, "encode failed");
                    None
                }
            };
            self.frames.push_back(r);
            while self.frames.len() > SHARED_KEEP {
                self.frames.pop_front();
                self.first += 1;
            }
        }
        self.frames[(idx - self.first) as usize].clone()
    }

    /// A silence frame, outside the shared sequence (to end a stream passed without decoding).
    fn silence(&mut self) -> Option<Vec<u8>> {
        self.enc.encode(&vec![0; self.enc.profile().samples()]).ok()
    }
}

type SharedRef = std::sync::Arc<std::sync::Mutex<SharedEnc>>;

/// The profile whose encoder makes `p`: the DMR 72-bit frame is the 49 AMBE+2 bits with FEC.
fn enc_base(p: Profile) -> Profile {
    if p == Profile::Ambe2Dmr {
        Profile::Ambe2
    } else {
        p
    }
}

/// One destination of a stream.
struct Out {
    family: Family,
    enc: Option<SharedRef>,
    /// Index of the next frame read from `enc`.
    idx: u64,
    buf: Vec<i16>,
    /// The profile sent.
    profile: Option<Profile>,
    /// Fed with the stream's vocoder parameters instead of PCM.
    pass: bool,
    params: Vec<Vec<u8>>,
    stream: u32,
    /// Frames sent so far.
    n: u32,
    /// DMR: the call being built.
    dmr: Option<CallBuilder>,
    /// NXDN: the call being built.
    nxdn: Option<NxdnCall>,
    /// YSF: the call being built.
    ysf: Option<YsfCall>,
}

struct Stream {
    /// Who is really speaking, for last heard, when the outputs carry the bridge's identity
    /// (an AllStar node, an ID or callsign not in the lists).
    label: Option<String>,
    dec: Option<Box<dyn Decoder>>,
    /// The profile received.
    profile: Option<Profile>,
    /// Some output takes PCM: the stream is decoded.
    decode: bool,
    src: String,
    from: Family,
    /// The speaker's own radio ID, found from their callsign: sent as the DMR and P25 source
    /// in place of the bridge's.
    radio_id: Option<u32>,
    /// The speaker's callsign, found from their DMR or P25 radio ID: sent as the source in the
    /// callsign modes (D-STAR, YSF, M17) in place of the bridge's.
    callsign: Option<String>,
    outs: Vec<Out>,
    last_seen: Instant,
    /// Level control between the decoder and the other modes' encoders.
    level: Option<crate::level::Leveler>,
    /// Analog input: removes CTCSS and hum before level control and the encoders.
    highpass: Option<crate::level::HighPass>,
    /// Analog input: turns receiver hiss down between words.
    expander: Option<crate::level::Expander>,
}

impl Stream {
    /// The bridge's identity, with the speaker's radio ID if they have one.
    fn ident(&self, bridge: Ident) -> Ident {
        Ident { radio_id: self.radio_id.unwrap_or(bridge.radio_id), analog_src: self.from == Family::Analog, ..bridge }
    }

}

/// What one received frame carries.
enum Payload<'a> {
    /// Coded frames of the stream's profile, in order.
    Coded(Vec<&'a [u8]>),
    /// 16-bit little-endian PCM.
    Pcm(&'a [u8]),
}

/// The transcoder of one cross bridge, without I/O.
pub(crate) struct Transcoder {
    families: Vec<Family>,
    registry: Registry,
    ident: Ident,
    /// By source family and stream; None for a stream being ignored.
    streams: HashMap<(Family, u32), Option<Stream>>,
    /// Streams transcoded at once; 0 for no limit.
    pub max_streams: usize,
    /// Callsign -> radio ID, for the source of calls from callsign modes into DMR and P25.
    pub callsigns: Option<std::sync::Arc<crate::callsigns::Directory>>,
    /// NXDN IDs (their own numbering) -> callsigns, so an NXDN speaker is named in other modes.
    pub nxdn_callsigns: Option<std::sync::Arc<crate::callsigns::Directory>>,
    pub stats: Stats,
    /// Vocoders made ahead, while no stream runs: starting one takes several milliseconds
    /// (about 6 for an AMBE+2 encoder), which at the start of a call would delay its first frame.
    spare_enc: HashMap<Profile, Box<dyn Encoder>>,
    spare_dec: HashMap<Profile, Box<dyn Decoder>>,
}

impl Transcoder {
    /// Fails if a provider is missing for a profile the bridge needs.
    pub(crate) fn new(families: Vec<Family>, registry: Registry, ident: Ident) -> Result<Transcoder, String> {
        for f in &families {
            if let Some(p) = f.send_profile(ident.ysf_full_rate) {
                if !registry.can_encode(p) || !registry.can_decode(p) {
                    return Err(format!("no codec provider for {} (encode and decode)", p.name()));
                }
            }
        }
        Ok(Transcoder { families, registry, ident, streams: HashMap::new(), max_streams: 0, callsigns: None, nxdn_callsigns: None, stats: Stats::default(), spare_enc: HashMap::new(), spare_dec: HashMap::new() })
    }

    /// Makes one encoder and one decoder for each mode of the bridge, for the next stream. Run
    /// only while no stream is being transcoded, so no audio waits for it.
    pub(crate) fn prepare(&mut self) {
        for f in self.families.clone() {
            let Some(p) = f.send_profile(self.ident.ysf_full_rate) else { continue };
            let b = enc_base(p);
            if !self.spare_enc.contains_key(&b) {
                if let Ok((e, _)) = self.registry.encoder(b) {
                    self.spare_enc.insert(b, e);
                }
            }
            if !self.spare_dec.contains_key(&p) {
                if let Ok((d, _)) = self.registry.decoder(p) {
                    self.spare_dec.insert(p, d);
                }
            }
        }
    }

    /// (output stream ID, real speaker) for the calls going out under the bridge's identity.
    pub(crate) fn speaker_labels(&self) -> Vec<(u32, String)> {
        let mut v: Vec<(u32, String)> = self.streams.values().flatten().filter_map(|s| s.label.as_ref().map(|l| (s, l))).flat_map(|(s, l)| s.outs.iter().map(move |o| (o.stream, l.clone()))).collect();
        v.sort();
        v
    }

    fn encoder(&mut self, p: Profile) -> Result<Box<dyn Encoder>, String> {
        match self.spare_enc.remove(&p) {
            Some(e) => Ok(e),
            None => self.registry.encoder(p).map(|e| e.0).map_err(|e| e.to_string()),
        }
    }

    fn decoder(&mut self, p: Profile) -> Result<Box<dyn Decoder>, String> {
        match self.spare_dec.remove(&p) {
            Some(d) => Ok(d),
            None => self.registry.decoder(p).map(|d| d.0).map_err(|e| e.to_string()),
        }
    }

    fn open(&mut self, from: Family, profile: Option<Profile>, src: String, now: Instant) -> Result<Stream, String> {
        let dec = match profile {
            Some(p) => Some(self.decoder(p)?),
            None => None,
        };
        let mut outs = vec![];
        let mut shared: Vec<SharedRef> = vec![];
        for family in self.families.clone().into_iter().filter(|&f| f != from) {
            let out = family.send_profile(self.ident.ysf_full_rate);
            let enc = match out.map(enc_base) {
                Some(b) => match shared.iter().find(|e| e.lock().expect("encoder lock").profile() == b) {
                    Some(e) => Some(e.clone()),
                    None => {
                        let e: SharedRef = std::sync::Arc::new(std::sync::Mutex::new(SharedEnc::new(self.encoder(b)?)));
                        shared.push(e.clone());
                        Some(e)
                    }
                },
                None => None,
            };
            let stream = loop {
                let id = olu_core::new_stream_id();
                // M17 and D-STAR stream IDs are 16 bits and never 0.
                if !matches!(family, Family::M17 | Family::Dstar) || id as u16 != 0 {
                    break id;
                }
            };
            let pass = profile.and_then(params_size).is_some() && profile.and_then(params_size) == out.and_then(params_size);
            outs.push(Out { family, enc, idx: 0, profile: out, buf: vec![], pass, params: vec![], stream, n: 0, dmr: None, nxdn: None, ysf: None });
        }
        self.stats.streams += 1;
        let decode = outs.iter().any(|o| !o.pass);
        let s = src.trim();
        // DMR and P25 IDs share the RadioID numbering; NXDN has its own list; AllStar node
        // numbers have none.
        let ids = match from {
            Family::Dmr | Family::P25 => self.callsigns.as_ref(),
            Family::Nxdn => self.nxdn_callsigns.as_ref(),
            _ => None,
        };
        let callsign = ids.and_then(|d| d.lookup(s.parse().ok()?)).map(|(c, _)| c);
        if let Some(c) = &callsign {
            tracing::debug!(?from, src = s, callsign = %c, "speaker's callsign found from the radio ID");
        }
        // A speaker heard by callsign (or an NXDN speaker, whose ID means nothing in DMR or
        // P25) goes into DMR and P25 under their own radio ID.
        let by_call = if from == Family::Nxdn { callsign.as_deref() } else { Some(s).filter(|s| s.parse::<u32>().is_err() && s.bytes().any(|b| b.is_ascii_alphabetic())) };
        let radio_id = self.callsigns.as_ref().zip(by_call).and_then(|(d, c)| d.id_of(c));
        if let Some(id) = radio_id {
            tracing::debug!(?from, src = s, radio_id = id, "speaker's radio ID found from the callsign");
        }
        let label = (callsign.is_none() && radio_id.is_none()).then(|| speaker_label(from, &src)).flatten();
        Ok(Stream { label, dec, profile, decode, src, from, radio_id, callsign, outs, last_seen: now, level: self.ident.level_dbfs.map(crate::level::Leveler::new), highpass: self.ident.highpass_hz.filter(|_| from == Family::Analog).map(crate::level::HighPass::new), expander: (from == Family::Analog && self.ident.expander).then(crate::level::Expander::new) })
    }

    /// One received frame. `refuse` says why the stream must not be transcoded (from this frame
    /// on: a stream already running is ended).
    #[allow(clippy::too_many_arguments)] // the parts of a frame every mode reduces to
    fn input(&mut self, from: Family, id: u32, src: String, profile: Option<Profile>, refuse: Option<&str>, payload: Payload, last: bool, now: Instant) -> Vec<Emit> {
        let key = (from, id);
        let mut out = vec![];
        if let Some(why) = refuse {
            // Each refused stream is counted once.
            match self.streams.insert(key, None) {
                Some(Some(s)) => {
                    tracing::info!(?from, stream = id, why, "stream no longer transcoded");
                    Self::finish(s, self.ident, &mut self.stats, &mut out);
                    self.stats.refused += 1;
                }
                None => {
                    tracing::info!(?from, stream = id, why, "stream not transcoded");
                    self.stats.refused += 1;
                }
                Some(None) => {}
            }
            if last {
                self.streams.remove(&key);
            }
            return out;
        }
        if !self.streams.contains_key(&key) {
            if last {
                return out;
            }
            if self.max_streams > 0 && self.active() >= self.max_streams {
                tracing::warn!(?from, stream = id, max = self.max_streams, "stream not transcoded: bridge at capacity");
                self.stats.over_capacity += 1;
                self.streams.insert(key, None);
                return out;
            }
            let s = self.open(from, profile, src, now).map_err(|e| tracing::warn!(?from, stream = id, error = %e, "stream not transcoded")).ok();
            if s.is_none() {
                self.stats.refused += 1;
            }
            self.streams.insert(key, s);
        }
        let Some(Some(s)) = self.streams.get_mut(&key) else {
            if last {
                self.streams.remove(&key);
            }
            return out;
        };
        s.last_seen = now;
        if let Payload::Coded(frames) = &payload {
            if profile != s.profile && !frames.is_empty() {
                // A stream that changes vocoder (a YSF call switching between DN and VW).
                self.stats.codec_errors += frames.len() as u64;
                tracing::warn!(?from, stream = id, "frames of another vocoder than the stream's dropped");
                return out;
            }
        }
        let mut params = vec![];
        if let (Some(p), Payload::Coded(frames)) = (s.profile, &payload) {
            if s.outs.iter().any(|o| o.pass) {
                for f in frames {
                    match to_params(p, f) {
                        Some(v) => params.push(v),
                        None => self.stats.codec_errors += 1,
                    }
                }
            }
        }
        let pcm: Vec<i16> = match payload {
            Payload::Pcm(b) => b.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect(),
            Payload::Coded(_) if !s.decode => vec![],
            Payload::Coded(frames) => {
                let dec = s.dec.as_mut().expect("coded streams decode");
                let mut pcm = vec![];
                for f in frames {
                    match dec.decode(f) {
                        Ok(p) => pcm.extend(p),
                        Err(e) => {
                            // Not passed on as audio: counted and logged.
                            self.stats.codec_errors += 1;
                            tracing::warn!(?from, stream = id, error = %e, "frame not decoded");
                        }
                    }
                }
                pcm
            }
        };
        let mut pcm = pcm;
        if let Some(h) = s.highpass.as_mut() {
            h.process(&mut pcm);
        }
        if let Some(e) = s.expander.as_mut() {
            e.process(&mut pcm);
        }
        if let Some(l) = s.level.as_mut() {
            l.process(&mut pcm);
        }
        if !pcm.is_empty() || !params.is_empty() {
            self.stats.frames_in += 1;
            let ident = s.ident(self.ident);
            for o in &mut s.outs {
                if o.pass {
                    o.params.extend_from_slice(&params);
                } else {
                    o.buf.extend_from_slice(&pcm);
                }
                Self::drain(o, &s.src, id_src(s.from, s.callsign.as_deref(), &s.src), s.callsign.as_deref().unwrap_or(&s.src), ident, false, &mut self.stats, &mut out);
            }
        }
        if last {
            let s = self.streams.remove(&key).flatten().expect("present");
            Self::finish(s, self.ident, &mut self.stats, &mut out);
        }
        out
    }

    pub(crate) fn m17_in(&mut self, f: &StreamFrame, now: Instant) -> Vec<Emit> {
        let t = f.lsf.type_field;
        let (profile, halves) = match t.data_type() {
            DataType::Voice3200 => (Some(Profile::Codec2_3200), 2),
            // 1600: one 8-byte Codec2 frame, then 8 bytes of data.
            DataType::VoiceData1600 => (Some(Profile::Codec2_1600), 1),
            _ => (None, 0),
        };
        let refuse = if t.encryption() != 0 {
            Some("encrypted")
        } else if profile.is_none() || !t.is_stream() {
            Some("not voice")
        } else {
            None
        };
        let frames = f.payload.chunks_exact(8).take(halves).collect();
        self.input(Family::M17, f.stream_id(), f.src(), profile, refuse, Payload::Coded(frames), f.is_last(), now)
    }

    pub(crate) fn analog_in(&mut self, f: &PcmFrame, now: Instant) -> Vec<Emit> {
        if f.dtmf.is_some() {
            // No other mode on a cross bridge carries DTMF yet.
            return vec![];
        }
        self.input(Family::Analog, f.stream_id, f.src.clone(), None, None, Payload::Pcm(&f.pcm), f.last, now)
    }

    pub(crate) fn p25_in(&mut self, f: &DataFrame, now: Instant) -> Vec<Emit> {
        let refuse = f.shows_encryption().then_some("encrypted");
        let frames = f.imbe().into_iter().collect();
        self.input(Family::P25, f.stream_id, f.src.to_string(), Some(Profile::Imbe), refuse, Payload::Coded(frames), f.is_end(), now)
    }

    pub(crate) fn dstar_in(&mut self, f: &DvFrame, now: Instant) -> Vec<Emit> {
        let id = u32::from(f.stream_id());
        match f {
            // The header names the speaker; audio starts with the voice frames.
            DvFrame::Header { header, .. } => self.input(Family::Dstar, id, header.my.text(), Some(Profile::AmbeDstar), None, Payload::Coded(vec![]), false, now),
            DvFrame::Voice { ambe, .. } => self.input(Family::Dstar, id, String::new(), Some(Profile::AmbeDstar), None, Payload::Coded(vec![&ambe[..]]), f.is_last(), now),
        }
    }

    pub(crate) fn dmr_in(&mut self, d: &Dmrd, now: Instant) -> Vec<Emit> {
        let p = Some(Profile::Ambe2Dmr);
        match classify(d) {
            // Service option bit 0x40 of the LC: privacy (encrypted voice).
            Burst::Header(lc) => {
                let src = lc.map_or(d.src, |l| l.src());
                let refuse = lc.is_some_and(|l| l.opts()[2] & 0x40 != 0).then_some("encrypted");
                self.input(Family::Dmr, d.stream_id, src.to_string(), p, refuse, Payload::Coded(vec![]), false, now)
            }
            Burst::Voice { frames, encrypted } => {
                let refuse = encrypted.then_some("encrypted");
                self.input(Family::Dmr, d.stream_id, d.src.to_string(), p, refuse, Payload::Coded(frames.iter().map(|f| &f[..]).collect()), false, now)
            }
            Burst::Terminator => self.input(Family::Dmr, d.stream_id, d.src.to_string(), p, None, Payload::Coded(vec![]), true, now),
            // Data and control bursts carry no audio.
            Burst::Other => vec![],
        }
    }

    pub(crate) fn nxdn_in(&mut self, f: &olu_nxdn::DataFrame, now: Instant) -> Vec<Emit> {
        let p = Some(Profile::Ambe2);
        let (id, src) = (f.stream_id, f.src.to_string());
        match nxdn_content(f) {
            NxdnContent::Call { msg, src, encrypted, .. } => {
                let last = msg == olu_nxdn::frame::MSG_TX_REL || f.is_end();
                self.input(Family::Nxdn, id, src.to_string(), p, encrypted.then_some("encrypted"), Payload::Coded(vec![]), last, now)
            }
            NxdnContent::Voice(frames) => self.input(Family::Nxdn, id, src, p, None, Payload::Coded(frames.iter().map(|a| &a[..]).collect()), f.is_end(), now),
            // Data and control frames carry no audio; a data call is not transcoded.
            NxdnContent::Other if f.flags & olu_nxdn::frame::FLAG_DATA != 0 => self.input(Family::Nxdn, id, src, p, Some("not voice"), Payload::Coded(vec![]), f.is_end(), now),
            NxdnContent::Other => vec![],
        }
    }

    pub(crate) fn ysf_in(&mut self, f: &olu_ysf::DataFrame, now: Instant) -> Vec<Emit> {
        let id = f.stream_id;
        let net_src = f.src.text();
        let end = f.is_end();
        // The header and terminator say the call's voice mode too.
        let mode = |f: &olu_ysf::DataFrame| {
            Some(match f.fich().map(|x| x.dt) {
                Some(olu_ysf::fich::DT_VOICE_FR) => Profile::Imbe,
                Some(olu_ysf::fich::DT_VD_MODE1) => Profile::Ambe2Dmr,
                _ => Profile::Ambe2,
            })
        };
        match ysf_content(f) {
            YsfContent::Header { src } => self.input(Family::Ysf, id, src.filter(|s| !s.is_empty()).unwrap_or(net_src), mode(f), None, Payload::Coded(vec![]), end, now),
            YsfContent::Voice { frames, .. } => self.input(Family::Ysf, id, net_src, Some(Profile::Ambe2), None, Payload::Coded(frames.iter().map(|a| &a[..]).collect()), end, now),
            YsfContent::VoiceDmr { frames } => self.input(Family::Ysf, id, net_src, Some(Profile::Ambe2Dmr), None, Payload::Coded(frames.iter().map(|a| &a[..]).collect()), end, now),
            YsfContent::VoiceFr { frames, .. } => self.input(Family::Ysf, id, net_src, Some(Profile::Imbe), None, Payload::Coded(frames.iter().map(|a| &a[..]).collect()), end, now),
            YsfContent::Terminator => self.input(Family::Ysf, id, net_src, mode(f), None, Payload::Coded(vec![]), true, now),
            YsfContent::Unsupported { .. } => self.input(Family::Ysf, id, net_src, None, Some("not voice"), Payload::Coded(vec![]), end, now),
            YsfContent::Other => vec![],
        }
    }

    /// End streams that went quiet without a last frame.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Emit> {
        let stale: Vec<(Family, u32)> = self.streams.iter().filter(|(_, s)| quiet(s, now)).map(|(k, _)| *k).collect();
        let mut out = vec![];
        for k in stale {
            if let Some(Some(s)) = self.streams.remove(&k) {
                Self::finish(s, self.ident, &mut self.stats, &mut out);
            }
        }
        if self.active() == 0 {
            self.prepare();
        }
        out
    }

    pub(crate) fn active(&self) -> usize {
        self.streams.values().filter(|s| s.is_some()).count()
    }

    fn finish(mut s: Stream, ident: Ident, stats: &mut Stats, out: &mut Vec<Emit>) {
        let ident = s.ident(ident);
        for o in &mut s.outs {
            Self::drain(o, &s.src, id_src(s.from, s.callsign.as_deref(), &s.src), s.callsign.as_deref().unwrap_or(&s.src), ident, true, stats, out);
        }
    }

    /// Fills the last frame of a passed stream with silence from the output's own encoder; if
    /// that fails, the part frame is dropped.
    /// 20 ms frames still to add so a call ends on a whole sent frame: P25 repeaters transmit
    /// only whole LDUs (9 frames), so a P25 call is completed to one.
    fn short_by(o: &Out, queued: usize) -> usize {
        let (per, done) = match o.family {
            Family::P25 => (9, o.n as usize),
            f => (f.frame_samples() / 160, 0),
        };
        let have = done + queued;
        if have == 0 {
            0
        } else {
            (per - have % per) % per
        }
    }

    fn pad_params(o: &mut Out, stats: &mut Stats) {
        let per = o.family.frame_samples() / 160;
        while Self::short_by(o, o.params.len()) > 0 {
            let Some(enc) = o.enc.as_ref() else { return };
            let mut enc = enc.lock().expect("encoder lock");
            match enc.silence().and_then(|c| to_params(enc.profile(), &c)) {
                Some(p) => o.params.push(p),
                None => {
                    stats.codec_errors += 1;
                    tracing::warn!("no silence frame to end a passed stream");
                    let keep = o.params.len() / per * per;
                    o.params.truncate(keep);
                    return;
                }
            }
        }
    }

    /// Send whole frames from `o.buf`; at the end, the rest padded with silence, and the end
    /// of the stream.
    /// `call` names the speaker in the callsign modes: their callsign if known, else `src`.
    #[allow(clippy::too_many_arguments)]
    fn drain(o: &mut Out, src: &str, id_src: &str, call: &str, ident: Ident, end: bool, stats: &mut Stats, out: &mut Vec<Emit>) {
        let n = o.family.frame_samples();
        if end {
            // M17 and D-STAR mark their last voice frame, so they need one (D-STAR only once
            // its header went out: a stream that never had audio is not started at all).
            let min = match o.family {
                Family::M17 => n,
                Family::Dstar if o.n > 0 => n,
                _ => 0,
            };
            o.buf.resize(o.buf.len().next_multiple_of(n).max(min), 0);
            if !o.pass {
                let extra = Self::short_by(o, o.buf.len() / 160);
                o.buf.resize(o.buf.len() + extra * 160, 0);
            }
            if o.pass {
                Self::pad_params(o, stats);
            }
        }
        let per = n / 160;
        while if o.pass { o.params.len() >= per } else { o.buf.len() >= n } {
            let pcm: Vec<i16> = if o.pass { vec![] } else { o.buf.drain(..n).collect() };
            let last = end && o.buf.is_empty() && o.params.is_empty();
            let coded = match &mut o.enc {
                _ if o.pass => {
                    stats.passed += per as u64;
                    let frames = o.params.drain(..per);
                    Some(if o.profile == Some(Profile::Ambe2Dmr) { frames.flat_map(|p| params_to_dmr(&p[..].try_into().expect("7 bytes"))).collect() } else { frames.flatten().collect() })
                }
                None => None,
                Some(enc) => {
                    let mut enc = enc.lock().expect("encoder lock");
                    let sent = o.profile.expect("an encoder means a profile");
                    let mut c = vec![];
                    let mut failed = false;
                    for part in pcm.chunks_exact(enc.profile().samples()) {
                        let f = enc.frame(o.idx, part, stats);
                        o.idx += 1;
                        match f {
                            Some(b) if sent == Profile::Ambe2Dmr && b.len() == 7 => c.extend(params_to_dmr(&b[..].try_into().expect("7 bytes"))),
                            Some(b) => c.extend(b),
                            None => failed = true,
                        }
                    }
                    let want = n / sent.samples() * sent.frame_bytes();
                    if failed || c.len() != want {
                        // A part failed: no frame made up of silence in its place.
                        if !last {
                            continue;
                        }
                        c.resize(want, 0);
                    }
                    Some(c)
                }
            };
            stats.frames_out += 1;
            if o.family == Family::Dmr && o.n == 0 {
                let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, ident.dmr_tg, src_id(id_src, ident)), 1, false, o.stream);
                out.push(Emit::Dmr(b.header()));
                o.dmr = Some(b);
            }
            if o.family == Family::Nxdn && o.n == 0 {
                let b = NxdnCall::new(nxdn_id(src, ident), ident.nxdn_tg);
                out.push(Emit::Nxdn(with_stream(b.header(), o.stream)));
                o.nxdn = Some(b);
            }
            if o.family == Family::Ysf && o.n == 0 {
                let mut b = YsfCall::new(ident.ysf, ysf_call(call, ident));
                if o.profile == Some(Profile::Imbe) {
                    b = b.full_rate();
                }
                out.push(Emit::Ysf(with_ysf_stream(b.header(), o.stream)));
                o.ysf = Some(b);
            }
            if o.family == Family::Dstar && o.n == 0 {
                out.push(Emit::Dstar(dstar_header(o.stream as u16, dstar_call(call, ident))));
            }
            out.push(match o.family {
                Family::Analog => Emit::Analog(PcmFrame { stream_id: o.stream, pcm: pcm.iter().flat_map(|v| v.to_le_bytes()).collect(), src: src.to_string(), ..Default::default() }),
                Family::M17 => {
                    // A radio ID or node number is a valid M17 address, but reflectors take only
                    // callsigns (urfd drops a stream whose source starts with three digits).
                    let src = Some(call.trim()).filter(|s| callsign_like(s, 9)).and_then(|s| Address::parse(s).ok()).filter(|a| a.is_valid_source()).unwrap_or(ident.callsign);
                    let fn_ = (o.n as u16 & !FN_LAST) | if last { FN_LAST } else { 0 };
                    Emit::M17(StreamFrame {
                        stream_id: o.stream as u16,
                        lsf: Lsf { dst: Address::Broadcast, src, type_field: TypeField::VOICE_3200, meta: [0; 14] },
                        fn_,
                        payload: coded.expect("M17 encodes").try_into().expect("16 bytes"),
                    })
                }
                Family::P25 => Emit::P25(p25_record(o.n, &coded.expect("P25 encodes"), src_id(id_src, ident), o.stream)),
                Family::Dmr => {
                    let c = coded.expect("DMR encodes");
                    let mut frames = [[0u8; AMBE_BYTES]; 3];
                    for (f, part) in frames.iter_mut().zip(c.chunks_exact(AMBE_BYTES)) {
                        f.copy_from_slice(part);
                    }
                    Emit::Dmr(o.dmr.as_mut().expect("header sent").voice(&frames))
                }
                Family::Nxdn => {
                    let c = coded.expect("NXDN encodes");
                    let frames: [[u8; olu_nxdn::voice::AMBE_BYTES]; 4] = core::array::from_fn(|i| c[i * 7..][..7].try_into().expect("7 bytes"));
                    Emit::Nxdn(with_stream(o.nxdn.as_mut().expect("header sent").voice(&frames), o.stream))
                }
                Family::Ysf => {
                    let c = coded.expect("YSF encodes");
                    let b = o.ysf.as_mut().expect("header sent");
                    let f = if o.profile == Some(Profile::Imbe) {
                        let frames: [[u8; olu_ysf::voice::IMBE_BYTES]; 5] = core::array::from_fn(|i| c[i * 11..][..11].try_into().expect("11 bytes"));
                        b.voice_fr(&frames)
                    } else {
                        let frames: [[u8; olu_ysf::voice::AMBE_BYTES]; 5] = core::array::from_fn(|i| c[i * 7..][..7].try_into().expect("7 bytes"));
                        b.voice(&frames)
                    };
                    Emit::Ysf(with_ysf_stream(f, o.stream))
                }
                Family::Dstar => {
                    let seq = (o.n % 21) as u8 | if last { olu_dstar::dsvt::SEQ_LAST } else { 0 };
                    // Slow data: the sync pattern every 21 frames, "no data" in between.
                    let data = if matches!(o.n % 21, 0) { [0x55, 0x2D, 0x16] } else { [0x16, 0x29, 0xF5] };
                    let ambe: [u8; 9] = coded.expect("D-STAR encodes").try_into().expect("9 bytes");
                    Emit::Dstar(DvFrame::Voice { stream_id: o.stream as u16, seq, ambe, data })
                }
            });
            o.n += 1;
        }
        if end {
            match o.family {
                Family::Analog => out.push(Emit::Analog(PcmFrame { stream_id: o.stream, last: true, src: src.to_string(), ..Default::default() })),
                Family::P25 => {
                    let mut rec = vec![0u8; record_len(END).expect("end record")];
                    rec[0] = END;
                    let mut f = DataFrame::new(rec).expect("valid");
                    (f.stream_id, f.src) = (o.stream, src_id(id_src, ident));
                    out.push(Emit::P25(f));
                }
                Family::Dmr => {
                    // A DMR call that never had audio was never started.
                    if let Some(b) = o.dmr.as_mut() {
                        out.push(Emit::Dmr(b.terminator()));
                    }
                }
                Family::Nxdn => {
                    if let Some(b) = o.nxdn.as_ref() {
                        out.push(Emit::Nxdn(with_stream(b.trailer(), o.stream)));
                    }
                }
                Family::Ysf => {
                    if let Some(b) = o.ysf.as_ref() {
                        out.push(Emit::Ysf(with_ysf_stream(b.terminator(), o.stream)));
                    }
                }
                // A D-STAR stream that never had audio has nothing to end.
                Family::M17 | Family::Dstar => {}
            }
        }
    }
}

/// A D-STAR callsign: the source if it looks like one (3-8 letters and digits, with both), else
/// the bridge's.
/// Letters and digits, both, 3 to `max` characters: a callsign rather than a radio ID or node
/// number.
fn callsign_like(s: &str, max: usize) -> bool {
    (3..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()) && s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic())
}

fn dstar_call(src: &str, ident: Ident) -> Call {
    let s = src.trim();
    if callsign_like(s, 8) {
        Call::new(&s.to_ascii_uppercase())
    } else {
        ident.dstar
    }
}

fn dstar_header(stream_id: u16, my: Call) -> DvFrame {
    // RPT1 and RPT2 are filled in by the D-STAR system that sends the stream.
    let mut header = Header { flags: [0; 3], rpt2: Call::new("DIRECT"), rpt1: Call::new("DIRECT"), ur: Call::new("CQCQCQ"), my, suffix: *b"OLU ", crc: [0; 2] };
    header.fix_crc();
    DvFrame::Header { stream_id, header: Box::new(header) }
}

fn with_stream(mut f: olu_nxdn::DataFrame, stream: u32) -> olu_nxdn::DataFrame {
    f.stream_id = stream;
    f
}

fn with_ysf_stream(mut f: olu_ysf::DataFrame, stream: u32) -> olu_ysf::DataFrame {
    f.stream_id = stream;
    f
}

/// A YSF source callsign: the source if it looks like a callsign (as for D-STAR, up to 10
/// characters), else the bridge's.
fn ysf_call(src: &str, ident: Ident) -> olu_ysf::Callsign {
    let s = src.trim();
    let ok = (3..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/') && s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic());
    if ok {
        olu_ysf::Callsign::new(&s.to_ascii_uppercase())
    } else {
        ident.ysf
    }
}

/// How last heard names a speaker the outputs cannot carry: an AllStar node by its number, an
/// ID by its mode, a callsign as it is.
fn speaker_label(from: Family, src: &str) -> Option<String> {
    let s = src.trim();
    if s.is_empty() {
        return None;
    }
    Some(match (from, s.parse::<u64>()) {
        (Family::Analog, Ok(n)) if n < 1_000_000 => format!("AllStar {n}"),
        (Family::Nxdn, Ok(_)) => format!("NXDN {s}"),
        (Family::Dmr, Ok(_)) => format!("DMR {s}"),
        (Family::P25, Ok(_)) => format!("P25 {s}"),
        _ => s.to_string(),
    })
}

/// The source to take DMR and P25 IDs from: an NXDN ID is not one, so an NXDN speaker goes by
/// their callsign (then their own radio ID, or the bridge's).
fn id_src<'a>(from: Family, callsign: Option<&'a str>, src: &'a str) -> &'a str {
    match (from, callsign) {
        (Family::Nxdn, Some(c)) => c,
        (Family::Nxdn, None) => "",
        _ => src,
    }
}

/// A numeric source that fits NXDN's 16 bits (not from analog), else the bridge's NXDN ID.
fn nxdn_id(src: &str, ident: Ident) -> u16 {
    src.trim().parse::<u16>().ok().filter(|&v| v > 0 && !ident.analog_src).unwrap_or(ident.nxdn_id)
}

/// A numeric source that fits 24 bits (a P25 or DMR ID; from analog, only a 7-digit DMR ID, not
/// a node number), else the bridge's ID.
fn src_id(src: &str, ident: Ident) -> u32 {
    let ok = |v: u32| v > 0 && v <= 0xFF_FFFF && (!ident.analog_src || v >= 1_000_000);
    src.trim().parse::<u32>().ok().filter(|&v| ok(v)).unwrap_or(ident.radio_id)
}

/// The `n`th voice record of a call: LDU1 (0x62-0x6A) then LDU2 (0x6B-0x73), repeating. The
/// fixed bytes are the record header and status values P25 network peers send; link-control
/// and encryption-sync parity is left zero (receivers take the fields, not the parity).
fn p25_record(n: u32, imbe: &[u8], src: u32, stream: u32) -> DataFrame {
    let i = (n % 18) as u8;
    let kind = if i < 9 { 0x62 + i } else { 0x6B + (i - 9) };
    let len = record_len(kind).expect("voice record");
    let mut r = vec![0u8; len];
    r[0] = kind;
    match kind {
        0x62 | 0x6B => r[1..10].copy_from_slice(&[0x02, 0x02, 0x0C, 0x0B, 0x12, 0x64, 0x00, 0x00, 0x80]),
        0x6A | 0x73 => r[3] = 0x02,
        _ => r[len - 1] = 0x02,
    }
    match kind {
        // 0x64: LCF 0x00 (group voice), MFID 0, service options 0. 0x65: the destination is set
        // by the P25 system that sends the call.
        REC_SRC => r[1..4].copy_from_slice(&src.to_be_bytes()[1..]),
        REC_ALGID => r[1] = ALGID_CLEAR,
        REC_DST => {}
        _ => {}
    }
    r[olu_p25::frame::imbe_offset(kind).expect("voice record")..][..imbe.len()].copy_from_slice(imbe);
    let mut f = DataFrame::new(r).expect("valid record");
    (f.stream_id, f.src) = (stream, src);
    f
}

/// Ended by silence; ignored streams are forgotten after the same quiet time. (An ignored
/// stream keeps no clock, so it is dropped at the next tick and refused again if it continues.)
fn quiet(s: &Option<Stream>, now: Instant) -> bool {
    !matches!(s, Some(s) if now.duration_since(s.last_seen) <= STREAM_TIMEOUT)
}

async fn recv<F>(rx: &mut Option<mpsc::Receiver<F>>) -> Option<F> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

/// From a router (its outbox for the transcoder), and to it.
pub(crate) type Leg<F> = (mpsc::Receiver<(String, F)>, mpsc::Sender<PassMsg<F>>);

/// The routers a transcoder is joined to.
#[derive(Default)]
pub(crate) struct Legs {
    pub m17: Option<Leg<StreamFrame>>,
    pub analog: Option<Leg<PcmFrame>>,
    pub p25: Option<Leg<DataFrame>>,
    pub dstar: Option<Leg<DvFrame>>,
    pub dmr: Option<DmrLeg>,
    pub nxdn: Option<Leg<olu_nxdn::DataFrame>>,
    pub ysf: Option<Leg<olu_ysf::DataFrame>>,
}

/// The DMR router delivers to the transcoder's outbox, and takes frames like any system's.
pub(crate) type DmrLeg = (mpsc::Receiver<Dmrd>, mpsc::Sender<crate::RouterMsg>);

/// A leg's input, each frame stamped with when it was queued, and its output.
type Ends<F> = (Option<mpsc::Receiver<((String, F), Instant)>>, Option<mpsc::Sender<PassMsg<F>>>);

/// Stamp a leg's input; call on the daemon's runtime (see [`crate::overload::stamped`]).
fn split<F: Send + 'static>(l: Option<Leg<F>>) -> Ends<F> {
    l.map_or((None, None), |(r, t)| (Some(crate::overload::stamped(r, crate::QUEUE)), Some(t)))
}

/// The DMR leg's input (stamped) and output.
type DmrEnds = (Option<mpsc::Receiver<(Dmrd, Instant)>>, Option<mpsc::Sender<crate::RouterMsg>>);

/// The legs as the transcoder's loop uses them.
pub(crate) struct Wired {
    m17: Ends<StreamFrame>,
    analog: Ends<PcmFrame>,
    p25: Ends<DataFrame>,
    dstar: Ends<DvFrame>,
    nxdn: Ends<olu_nxdn::DataFrame>,
    ysf: Ends<olu_ysf::DataFrame>,
    dmr: DmrEnds,
}

impl Wired {
    fn of(l: Legs) -> Wired {
        Wired {
            m17: split(l.m17),
            analog: split(l.analog),
            p25: split(l.p25),
            dstar: split(l.dstar),
            nxdn: split(l.nxdn),
            ysf: split(l.ysf),
            dmr: l.dmr.map_or((None, None), |(r, t)| (Some(crate::overload::stamped(r, crate::QUEUE)), Some(t))),
        }
    }
}

fn send<F: olu_core::BridgeFrame>(gate: &mut crate::overload::StreamGate, tx: &Option<mpsc::Sender<PassMsg<F>>>, leg: &str, system: &str, frame: F, now: Instant) -> crate::overload::Sent {
    match tx {
        Some(t) => {
            let (stream, last) = (frame.stream_id(), frame.is_last());
            gate.send(t, leg, stream, last, PassMsg { system: system.to_string(), room: String::new(), frame }, now)
        }
        None => crate::overload::Sent::Closed,
    }
}

/// Runs a cross bridge on a thread of its own, at a lower CPU priority than the rest of olud:
/// decoding and encoding take milliseconds per frame, and on a busy host they must not delay
/// the routing of passthrough traffic, which has no slack. Completes when the bridge stops.
pub(crate) fn spawn_thread(name: String, xc: Transcoder, legs: Legs, status: Shared, shutdown: watch::Receiver<bool>) -> impl std::future::Future<Output = ()> {
    let (done, finished) = tokio::sync::oneshot::channel::<()>();
    let bridge = name.clone();
    // Stamped here, on the daemon's runtime, so the stamps are true while this thread is busy.
    let wired = Wired::of(legs);
    let started = std::thread::Builder::new().name(format!("xc {name}")).spawn(move || {
        lower_priority(&name);
        match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(rt) => rt.block_on(task(name, xc, wired, status, shutdown)),
            Err(e) => tracing::error!(bridge = %name, error = %e, "cross bridge could not start"),
        }
        let _ = done.send(());
    });
    if let Err(e) = &started {
        tracing::error!(bridge = %bridge, error = %e, "cross bridge could not start a thread");
    }
    async move {
        let _ = finished.await;
    }
}

/// Nice 5 above the process, for this thread only.
fn lower_priority(name: &str) {
    #[cfg(target_os = "linux")]
    // SAFETY: plain system calls on the calling thread's own ID.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let now = libc::getpriority(libc::PRIO_PROCESS, tid);
        if libc::setpriority(libc::PRIO_PROCESS, tid, (now + 5).min(19)) != 0 {
            tracing::debug!(bridge = %name, "could not lower the transcoder's priority");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = name;
}

pub(crate) async fn task(name: String, mut xc: Transcoder, legs: Wired, status: Shared, mut shutdown: watch::Receiver<bool>) {
    use crate::overload::{Sent, MAX_AGE};
    use olu_core::BridgeFrame;
    let system = olu_config::cross_system(&name);
    let (mut m17_rx, m17_tx) = legs.m17;
    let (mut an_rx, an_tx) = legs.analog;
    let (mut p25_rx, p25_tx) = legs.p25;
    let (mut ds_rx, ds_tx) = legs.dstar;
    let (mut nx_rx, nx_tx) = legs.nxdn;
    let (mut ysf_rx, ysf_tx) = legs.ysf;
    let (mut dmr_rx, dmr_tx) = legs.dmr;
    let mut gate = crate::overload::StreamGate::default();
    let mut labels: Vec<(u32, String)> = vec![];
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    // Codec providers block (software vocoders take up to a few ms a frame, hardware longer): on a
    // multi-threaded runtime the worker hands its other tasks on while this one runs a codec, so
    // routing elsewhere is not held up behind it.
    let multi = tokio::runtime::Handle::current().runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread;
    loop {
        enum In {
            M17(StreamFrame),
            Analog(PcmFrame),
            P25(DataFrame),
            Dstar(DvFrame),
            Dmr(Dmrd),
            Nxdn(olu_nxdn::DataFrame),
            Ysf(olu_ysf::DataFrame),
            Tick,
        }
        // Each input with when it was queued and whether it ends its stream.
        let (input, queued, last) = tokio::select! {
            Some(((_, f), at)) = recv(&mut m17_rx) => { let l = f.is_last(); (In::M17(f), Some(at), l) }
            Some(((_, f), at)) = recv(&mut an_rx) => { let l = f.is_last(); (In::Analog(f), Some(at), l) }
            Some(((_, f), at)) = recv(&mut p25_rx) => { let l = f.is_last(); (In::P25(f), Some(at), l) }
            Some(((_, f), at)) = recv(&mut ds_rx) => { let l = f.is_last(); (In::Dstar(f), Some(at), l) }
            Some((f, at)) = recv(&mut dmr_rx) => { let l = f.is_terminator(); (In::Dmr(f), Some(at), l) }
            Some(((_, f), at)) = recv(&mut nx_rx) => { let l = f.is_last(); (In::Nxdn(f), Some(at), l) }
            Some(((_, f), at)) = recv(&mut ysf_rx) => { let l = f.is_last(); (In::Ysf(f), Some(at), l) }
            _ = ticker.tick() => { gate.tick(Instant::now()); (In::Tick, None, false) }
            r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { return } else { continue },
        };
        // Audio that waited too long is skipped (catching up beats playing it late); a stream's
        // last frame still goes in, so the call ends cleanly.
        if queued.is_some_and(|at| at.elapsed() > MAX_AGE) && !last {
            status.write().expect("status lock").systems.entry(system.clone()).or_insert_with(|| SystemStatus { mode: "transcoder".into(), ..Default::default() }).dropped_late += 1;
            continue;
        }
        let run = || {
            let now = Instant::now();
            let out = match input {
                In::M17(f) => xc.m17_in(&f, now),
                In::Analog(f) => xc.analog_in(&f, now),
                In::P25(f) => xc.p25_in(&f, now),
                In::Dstar(f) => xc.dstar_in(&f, now),
                In::Dmr(f) => xc.dmr_in(&f, now),
                In::Nxdn(f) => xc.nxdn_in(&f, now),
                In::Ysf(f) => xc.ysf_in(&f, now),
                In::Tick => xc.tick(now),
            };
            let us = now.elapsed().as_micros() as u64;
            xc.stats.busy_us += us;
            xc.stats.max_us = xc.stats.max_us.max(us);
            out
        };
        let out = if multi { tokio::task::block_in_place(run) } else { run() };
        // Before the frames go out, so last heard finds the speaker when the call starts.
        let now_labels = xc.speaker_labels();
        if now_labels != labels {
            status.write().expect("status lock").xc_labels.insert(system.clone(), now_labels.clone());
            labels = now_labels;
        }
        let now = Instant::now();
        let sent: Vec<Sent> = out
            .into_iter()
            .map(|e| match e {
                Emit::M17(f) => send(&mut gate, &m17_tx, "m17", &system, f, now),
                Emit::Analog(f) => send(&mut gate, &an_tx, "analog", &system, f, now),
                Emit::P25(f) => send(&mut gate, &p25_tx, "p25", &system, f, now),
                Emit::Dstar(f) => send(&mut gate, &ds_tx, "dstar", &system, f, now),
                Emit::Nxdn(f) => send(&mut gate, &nx_tx, "nxdn", &system, f, now),
                Emit::Ysf(f) => send(&mut gate, &ysf_tx, "ysf", &system, f, now),
                Emit::Dmr(frame) => match &dmr_tx {
                    Some(t) => {
                        let (stream, last) = (frame.stream_id, frame.is_terminator());
                        gate.send(t, "dmr", stream, last, crate::RouterMsg { system: system.clone(), frame, bridge: None, rssi_dbm: None }, now)
                    }
                    None => Sent::Closed,
                },
            })
            .collect();
        let (stats, active) = (xc.stats, xc.active());
        let mut st = status.write().expect("status lock");
        let s = st.systems.entry(system.clone()).or_insert_with(|| SystemStatus { mode: "transcoder".into(), ..Default::default() });
        for r in sent {
            r.count(s);
        }
        s.state = if active > 0 { "transcoding".into() } else { "idle".into() };
        s.clients = serde_json::to_value(stats).unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olu_codec::codec2::Codec2;
    use olu_codec::tcd::Tcd;
    use olu_codec::Builtin;
    use std::sync::Arc;

    fn ident() -> Ident {
        Ident { callsign: Address::parse("OLU").unwrap(), radio_id: 3_100_001, dstar: Call::new("N0OLU"), dmr_tg: 9, nxdn_id: 4321, nxdn_tg: 10200, ysf: olu_ysf::Callsign::new("N0OLU"), ysf_full_rate: false, level_dbfs: Some(crate::level::TARGET_DBFS), analog_src: false, highpass_hz: Some(crate::level::HIGHPASS_HZ), expander: true }
    }

    fn ident_vw() -> Ident {
        Ident { ysf_full_rate: true, ..ident() }
    }

    fn registry() -> Option<Registry> {
        let mut r = Registry::new();
        r.add(Arc::new(Builtin));
        r.add(Arc::new(Codec2::load(None).ok()?));
        if let Ok(p) = std::env::var("OLU_TCD_LIB") {
            r.add(Arc::new(Tcd::load(&p).unwrap()));
        }
        Some(r)
    }

    fn tone(n: usize, from: usize) -> Vec<i16> {
        (0..n).map(|i| ((2.0 * std::f64::consts::PI * 1000.0 * (from + i) as f64 / 8000.0).sin() * 8000.0) as i16).collect()
    }

    fn pcm_frame(id: u32, i: usize) -> PcmFrame {
        PcmFrame { stream_id: id, pcm: tone(160, i * 160).iter().flat_map(|v| v.to_le_bytes()).collect(), src: "1999".into(), ..Default::default() }
    }

    /// Counts the AMBE+2 encoders made and the frames they encode; a frame is the first 7 bytes
    /// of its audio, so outputs fed the same audio carry the same frames.
    #[derive(Default)]
    struct Counting {
        made: std::sync::atomic::AtomicUsize,
        frames: Arc<std::sync::atomic::AtomicUsize>,
    }
    struct CountingEnc(Arc<std::sync::atomic::AtomicUsize>);
    impl Encoder for CountingEnc {
        fn profile(&self) -> Profile {
            Profile::Ambe2
        }
        fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, olu_codec::CodecError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut b: Vec<u8> = pcm[..4].iter().flat_map(|v| v.to_be_bytes()).take(7).collect();
            b[6] &= 0x80;
            Ok(b)
        }
    }
    impl olu_codec::Provider for Counting {
        fn name(&self) -> &str {
            "counting"
        }
        fn capabilities(&self) -> Vec<olu_codec::Capability> {
            // The bridge needs both ways for each mode it joins; only encoding is used here.
            [Profile::Ambe2, Profile::Ambe2Dmr].into_iter().map(|profile| olu_codec::Capability { profile, encode: true, decode: true }).collect()
        }
        fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, olu_codec::CodecError> {
            assert_eq!(p, Profile::Ambe2, "DMR's frames are made from the 49 bits");
            self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(CountingEnc(self.frames.clone())))
        }
        fn decoder(&self, p: Profile) -> Result<Box<dyn Decoder>, olu_codec::CodecError> {
            Err(olu_codec::CodecError::Unavailable("decode", p.name()))
        }
    }

    /// Vocoders are made while the bridge is idle; a call then starts with them and makes none,
    /// and the next idle tick makes fresh ones for the call after.
    #[test]
    fn vocoders_made_ahead_of_the_call() {
        let mut reg = Registry::new();
        reg.add(Arc::new(Builtin));
        let c = Arc::new(Counting::default());
        reg.add(c.clone());
        let made = || c.made.load(std::sync::atomic::Ordering::SeqCst);
        let mut x = Transcoder::new(vec![Family::Dmr, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        assert!(x.tick(t).is_empty());
        assert_eq!(made(), 1);
        let mut out = vec![];
        for i in 0..6 {
            out.extend(x.analog_in(&pcm_frame(5, i), t));
            // Not while a stream runs: that would hold up its audio.
            x.tick(t);
        }
        assert_eq!(made(), 1, "the call used the encoder made ahead");
        out.extend(x.analog_in(&PcmFrame { stream_id: 5, last: true, ..Default::default() }, t));
        assert!(out.iter().any(|e| matches!(e, Emit::Dmr(_))));
        x.tick(t);
        assert_eq!(made(), 2, "a fresh one for the next call");
        x.tick(t);
        assert_eq!(made(), 2);
    }

    /// With OLU_TCD_LIB set to a built libolu_tcd.so: calls from start to end, as a running bridge
    /// takes them, do not add up in memory.
    #[cfg(target_os = "linux")]
    #[test]
    fn calls_give_their_memory_back_if_tcd_is_built() {
        let Ok(path) = std::env::var("OLU_TCD_LIB") else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        // Memory is counted for the whole process: run in one of its own, away from other tests.
        if std::env::var_os("OLU_TEST_ALONE").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "xcode::tests::calls_give_their_memory_back_if_tcd_is_built", "--nocapture"])
                .env("OLU_TEST_ALONE", "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let used_mb = || {
            let h = crate::host::Sampler::default().sample(0);
            (h.rss_bytes.unwrap() + h.swap_bytes.unwrap()) >> 20
        };
        let mut reg = Registry::new();
        reg.add(Arc::new(Builtin));
        reg.add(Arc::new(Tcd::load(&path).unwrap()));
        let mut x = Transcoder::new(vec![Family::Dmr, Family::Ysf, Family::Nxdn, Family::P25, Family::Dstar, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut calls = |from: u32, to: u32| {
            for id in from..to {
                x.tick(t);
                for i in 0..10 {
                    x.analog_in(&pcm_frame(id, i), t);
                }
                x.analog_in(&PcmFrame { stream_id: id, last: true, ..Default::default() }, t);
                assert_eq!(x.active(), 0);
            }
            assert_eq!(x.stats.codec_errors, 0);
        };
        calls(1, 20);
        let before = used_mb();
        calls(20, 220);
        let grown = used_mb().saturating_sub(before);
        assert!(grown < 20, "200 calls left {grown} MB behind");
    }

    /// DMR, NXDN and YSF all send AMBE+2: one encoder serves them, each frame encoded once, and
    /// DMR's 72-bit frames carry the same 49 bits.
    #[test]
    fn one_encoder_per_vocoder() {
        let mut reg = Registry::new();
        reg.add(Arc::new(Builtin));
        let c = Arc::new(Counting::default());
        reg.add(c.clone());
        let mut x = Transcoder::new(vec![Family::Dmr, Family::Nxdn, Family::Ysf, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut out = vec![];
        for i in 0..60 {
            out.extend(x.analog_in(&pcm_frame(5, i), t));
        }
        out.extend(x.analog_in(&PcmFrame { stream_id: 5, last: true, ..Default::default() }, t));
        assert_eq!(c.made.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 60 frames of audio (no padding needed: 60 is a multiple of 3, 4 and 5).
        assert_eq!(c.frames.load(std::sync::atomic::Ordering::SeqCst), 60);
        assert_eq!(x.stats.codec_errors, 0);
        // The NXDN and DMR outputs carry the same parameters, frame for frame.
        let nxdn: Vec<Vec<u8>> = out.iter().filter_map(|e| if let Emit::Nxdn(f) = e { Some(f) } else { None }).flat_map(|f| match olu_nxdn::voice::content(f) {
                olu_nxdn::voice::Content::Voice(frames) => frames,
                _ => vec![],
            })
            .map(|f| f.to_vec())
            .collect();
        let dmr: Vec<Vec<u8>> = out.iter().filter_map(|e| if let Emit::Dmr(d) = e { Some(d) } else { None })
            .filter(|d| d.frame_type() < 2)
            .flat_map(|d| olu_dmr::burst::ambe(&d.payload))
            .map(|f| dmr_to_params(&f).0.to_vec())
            .collect();
        assert_eq!(nxdn.len(), 60);
        assert_eq!(dmr, nxdn);
    }

    /// Analog audio that waited past the limit in the queue is skipped; fresh audio and the
    /// stream's last frame still go through, so the call is made and ended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_audio_is_skipped_and_the_call_still_ends() {
        let Some(reg) = registry() else {
            eprintln!("codec2 library not installed: skipped");
            return;
        };
        let x = Transcoder::new(vec![Family::M17, Family::Analog], reg, ident()).unwrap();
        let (an_in, an_rx) = mpsc::channel(64);
        let (m17_tx, mut m17_out) = mpsc::channel(64);
        let (_m17_in, m17_rx) = mpsc::channel::<((String, StreamFrame), Instant)>(1);
        let (an_tx, _an_out) = mpsc::channel(64);
        let legs = Wired { m17: (Some(m17_rx), Some(m17_tx)), analog: (Some(an_rx), Some(an_tx)), p25: (None, None), dstar: (None, None), nxdn: (None, None), ysf: (None, None), dmr: (None, None) };
        let status: Shared = Default::default();
        let (stop, stop_rx) = watch::channel(false);
        let t = tokio::spawn(task("LATE".into(), x, legs, status.clone(), stop_rx));
        let old = Instant::now() - Duration::from_secs(2);
        for i in 0..10 {
            an_in.send(((String::new(), pcm_frame(7, i)), old)).await.unwrap();
        }
        for i in 10..20 {
            an_in.send(((String::new(), pcm_frame(7, i)), Instant::now())).await.unwrap();
        }
        an_in.send(((String::new(), PcmFrame { stream_id: 7, last: true, ..Default::default() }), old)).await.unwrap();
        let mut frames = vec![];
        while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(2), m17_out.recv()).await {
            let end = m.frame.is_last();
            frames.push(m.frame);
            if end {
                break;
            }
        }
        // 10 fresh 20 ms frames make 5 M17 frames, then the end.
        assert_eq!(frames.len(), 6, "{} M17 frames", frames.len());
        assert!(frames.last().unwrap().is_last());
        let st = status.read().unwrap().systems[&olu_config::cross_system("LATE")].clone();
        assert_eq!(st.dropped_late, 10);
        let _ = stop.send(true);
        t.await.unwrap();
    }

    #[test]
    fn missing_provider_makes_the_bridge_unavailable() {
        let mut r = Registry::new();
        r.add(Arc::new(Builtin));
        let e = Transcoder::new(vec![Family::M17, Family::Analog], r.clone(), ident()).err().unwrap();
        assert!(e.contains("codec2-3200"), "{e}");
        let e = Transcoder::new(vec![Family::P25, Family::Analog], r, ident()).err().unwrap();
        assert!(e.contains("imbe"), "{e}");
    }

    /// With max_streams, a stream beyond the limit is refused, counted once, and ignored to its
    /// end; once a stream ends a new one is taken.
    #[test]
    fn capacity_admission() {
        let Some(reg) = registry() else {
            eprintln!("codec2 library not installed: skipped");
            return;
        };
        let mut x = Transcoder::new(vec![Family::M17, Family::Analog], reg, ident()).unwrap();
        x.max_streams = 1;
        let t = Instant::now();
        x.analog_in(&pcm_frame(1, 0), t);
        for i in 0..4 {
            assert!(x.analog_in(&pcm_frame(2, i), t).is_empty(), "second stream refused");
        }
        assert_eq!((x.active(), x.stats.over_capacity, x.stats.streams), (1, 1, 1));
        x.analog_in(&PcmFrame { stream_id: 2, last: true, ..Default::default() }, t);
        x.analog_in(&PcmFrame { stream_id: 1, last: true, ..Default::default() }, t);
        assert_eq!(x.active(), 0);
        x.analog_in(&pcm_frame(3, 0), t);
        assert_eq!((x.active(), x.stats.over_capacity, x.stats.streams), (1, 1, 2));
    }

    #[test]
    fn analog_to_m17_and_back() {
        let Some(reg) = registry() else {
            eprintln!("codec2 library not installed: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::M17, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::M17, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        // 25 analog frames (500 ms) from AllStar node 1999, then the end.
        let mut m17 = vec![];
        for i in 0..25 {
            m17.extend(a.analog_in(&pcm_frame(7, i), t));
        }
        m17.extend(a.analog_in(&PcmFrame { stream_id: 7, last: true, ..Default::default() }, t));
        let frames: Vec<StreamFrame> = m17.into_iter().map(|e| if let Emit::M17(f) = e { f } else { panic!("{e:?}") }).collect();
        // 12 whole 40 ms frames, then the last 20 ms padded, marked last.
        assert_eq!(frames.len(), 13);
        assert!(frames[12].is_last() && frames[..12].iter().all(|f| !f.is_last()));
        assert_eq!(frames.iter().map(|f| f.frame_number()).collect::<Vec<_>>(), (0..13).collect::<Vec<_>>());
        assert_eq!(frames[0].lsf.src.to_string().trim(), "OLU", "a node number is not sent as an M17 source: reflectors refuse it");
        assert_eq!(frames[0].lsf.type_field, TypeField::VOICE_3200);
        // Back to analog: 2 PCM frames per M17 frame, a 1 kHz tone, then the end.
        let mut pcm = vec![];
        for f in &frames {
            pcm.extend(b.m17_in(f, t));
        }
        let pf: Vec<PcmFrame> = pcm.into_iter().map(|e| if let Emit::Analog(f) = e { f } else { panic!() }).collect();
        assert_eq!(pf.len(), 27);
        assert!(pf[26].last && pf[26].pcm.is_empty());
        assert_eq!(pf[0].src.trim(), "OLU");
        let s: Vec<i16> = pf[6..20].iter().flat_map(|f| f.pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))).collect();
        let k = 2.0 * (2.0 * std::f64::consts::PI * 1000.0 / 8000.0).cos();
        let ratio: f64 = s
            .chunks(160)
            .map(|x| {
                let (mut s1, mut s2) = (0.0, 0.0);
                for &v in x {
                    let y = f64::from(v) + k * s1 - s2;
                    s2 = s1;
                    s1 = y;
                }
                let e: f64 = x.iter().map(|&v| f64::from(v).powi(2)).sum();
                (s1 * s1 + s2 * s2 - k * s1 * s2) / (e * 80.0)
            })
            .sum::<f64>()
            / 14.0;
        assert!(ratio > 0.9, "1 kHz kept: {ratio}");
        assert_eq!((b.stats.frames_in, b.stats.frames_out, b.active()), (13, 26, 0));
    }

    #[test]
    fn refused_and_timed_out_streams() {
        let Some(reg) = registry() else { return };
        let mut x = Transcoder::new(vec![Family::M17, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let enc = StreamFrame {
            stream_id: 5,
            lsf: Lsf { dst: Address::Broadcast, src: Address::parse("N0CALL").unwrap(), type_field: TypeField(0x0005 | 2 << 3), meta: [0; 14] },
            fn_: 0,
            payload: [0; 16],
        };
        assert!(x.m17_in(&enc, t).is_empty(), "encrypted: not transcoded");
        assert!(x.m17_in(&StreamFrame { fn_: 1, ..enc.clone() }, t).is_empty());
        assert_eq!(x.stats.refused, 1, "counted once");
        // An analog stream that stops without a last frame is ended after the timeout.
        let pcm = vec![0u8; 320];
        assert!(x.analog_in(&PcmFrame { stream_id: 9, pcm: pcm.clone(), ..Default::default() }, t).is_empty(), "half an M17 frame");
        assert!(x.tick(t + Duration::from_millis(300)).is_empty());
        let end = x.tick(t + Duration::from_millis(700));
        assert!(matches!(&end[..], [Emit::M17(f)] if f.is_last()));
        assert_eq!(x.active(), 0);
        // DTMF is not carried.
        assert!(x.analog_in(&PcmFrame { stream_id: 10, dtmf: Some('1'), ..Default::default() }, t).is_empty());
    }

    /// With OLU_TCD_LIB: analog -> D-STAR (header, voice, last) -> analog.
    #[test]
    fn analog_to_dstar_and_back() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::AmbeDstar)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::Dstar, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::Dstar, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut fs = vec![];
        for i in 0..25 {
            fs.extend(a.analog_in(&pcm_frame(3, i), t));
        }
        fs.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let fs: Vec<DvFrame> = fs.into_iter().map(|e| if let Emit::Dstar(f) = e { f } else { panic!() }).collect();
        // A header, then 25 voice frames with sequence 0..20 wrapping, and a silent one that
        // carries the last flag (the end came after a whole frame).
        assert_eq!(fs.len(), 27);
        let DvFrame::Header { header, stream_id } = &fs[0] else { panic!("header first") };
        assert!(header.crc_ok());
        // The source (node 1999) is no callsign: the bridge's is used.
        assert_eq!(header.my.text().trim(), "N0OLU");
        assert!(fs.iter().all(|f| f.stream_id() == *stream_id && *stream_id != 0));
        let seqs: Vec<u8> = fs[1..].iter().map(|f| if let DvFrame::Voice { seq, .. } = f { *seq } else { panic!() }).collect();
        assert_eq!(seqs[0], 0);
        assert_eq!(seqs[20], 20);
        assert_eq!(seqs[21], 0);
        assert_eq!(seqs[25], 4 | olu_dstar::dsvt::SEQ_LAST);
        assert!(fs[26].is_last() && !fs[25].is_last());
        // Back: the header starts the stream; 26 PCM frames, then the end.
        let mut pcm = vec![];
        for f in &fs {
            pcm.extend(b.dstar_in(f, t));
        }
        assert_eq!(pcm.len(), 27);
        assert!(matches!(&pcm[26], Emit::Analog(f) if f.last));
        assert!(matches!(&pcm[0], Emit::Analog(f) if f.src.trim() == "N0OLU"));
        // A callsign source is kept.
        let mut c = Transcoder::new(vec![Family::Dstar, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut f = pcm_frame(9, 0);
        f.src = "w1aw".into();
        let out = c.analog_in(&f, t);
        assert!(matches!(&out[0], Emit::Dstar(DvFrame::Header { header, .. }) if header.my.text().trim() == "W1AW"));
    }

    /// With OLU_TCD_LIB: analog -> DMR (header, voice A-F, terminator) -> analog; a call with
    /// the privacy bit is refused.
    #[test]
    fn analog_to_dmr_and_back() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2Dmr)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::Dmr, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::Dmr, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut fs = vec![];
        for i in 0..30 {
            fs.extend(a.analog_in(&pcm_frame(3, i), t));
        }
        fs.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let fs: Vec<Dmrd> = fs.into_iter().map(|e| if let Emit::Dmr(f) = e { f } else { panic!() }).collect();
        // 600 ms: a header, 10 voice bursts, a terminator, to TG 9. The source is node 1999, an
        // AllStar node number and no DMR ID: the bridge's ID is sent.
        assert_eq!(fs.len(), 12);
        assert!(fs[0].is_voice_header() && fs[11].is_terminator());
        assert_eq!(classify(&fs[0]), Burst::Header(Some(Lc::new(LC_OPT_GROUP, 9, 3_100_001))));
        assert_eq!((fs[1].frame_type(), fs[2].dtype_vseq(), fs[7].frame_type()), (1, 1, 1));
        assert!(fs.iter().all(|f| f.stream_id == fs[0].stream_id && f.dst == 9 && f.src == 3_100_001));
        let mut pcm = vec![];
        for f in &fs {
            pcm.extend(b.dmr_in(f, t));
        }
        // Back: 30 PCM frames (three per burst) and the end.
        assert_eq!(pcm.len(), 31);
        assert!(matches!(&pcm[0], Emit::Analog(f) if f.src == "3100001"));
        assert!(matches!(&pcm[30], Emit::Analog(f) if f.last));
        // A 7-digit source from analog is a DMR ID (as DVSwitch sends): kept.
        let mut kept = vec![];
        for i in 0..3 {
            kept.extend(a.analog_in(&PcmFrame { src: "3105555".into(), ..pcm_frame(4, i) }, t));
        }
        assert!(matches!(&kept[0], Emit::Dmr(f) if f.src == 3_105_555));
        // Privacy indicator in the EMB: refused, counted once.
        let mut c = Transcoder::new(vec![Family::Dmr, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut enc = fs.clone();
        for f in enc.iter_mut().filter(|f| f.frame_type() == 0) {
            let e = olu_dmr::burst::emb(&f.payload).unwrap();
            olu_dmr::burst::set_emb(&mut f.payload, olu_dmr::burst::Emb { pi: true, ..e });
        }
        let out: Vec<Emit> = enc.iter().flat_map(|f| c.dmr_in(f, t)).collect();
        // The header and burst A were heard before the first EMB showed privacy: ended there.
        assert!(matches!(out.last(), Some(Emit::Analog(f)) if f.last));
        assert_eq!((c.stats.refused, c.active()), (1, 0));
    }

    /// With OLU_TCD_LIB: a speaker named by callsign goes into DMR under their own radio ID;
    /// one not in the list, under the bridge's.
    /// A call sent under the bridge's identity carries its real speaker (for last heard) while
    /// it lasts: an AllStar node by number; a speaker the lists know does not need one.
    #[test]
    fn unidentified_speakers_are_labelled() {
        let Some(reg) = registry() else {
            eprintln!("Codec 2 not installed: skipped");
            return;
        };
        let mut x = Transcoder::new(vec![Family::Analog, Family::M17], reg, ident()).unwrap();
        let t = Instant::now();
        let out: Vec<Emit> = (0..3).flat_map(|i| x.analog_in(&PcmFrame { src: "42235".into(), ..pcm_frame(21, i) }, t)).collect();
        let stream = out.iter().find_map(|e| if let Emit::M17(f) = e { Some(u32::from(f.stream_id)) } else { None }).expect("M17 frames");
        assert_eq!(x.speaker_labels(), [(stream, "AllStar 42235".to_string())]);
        x.analog_in(&PcmFrame { stream_id: 21, last: true, ..Default::default() }, t);
        assert!(x.speaker_labels().is_empty());
        assert_eq!(speaker_label(Family::Nxdn, "34087").as_deref(), Some("NXDN 34087"));
        assert_eq!(speaker_label(Family::Analog, "3134086").as_deref(), Some("3134086"));
        assert_eq!(speaker_label(Family::Ysf, " W1AW ").as_deref(), Some("W1AW"));
        assert_eq!(speaker_label(Family::Analog, " "), None);
    }

    /// With OLU_TCD_LIB: an NXDN speaker goes into DMR under their own DMR ID, found from their
    /// NXDN ID's callsign (an NXDN ID is not a DMR ID); one not in the lists, under the bridge's.
    #[test]
    fn nxdn_speakers_get_their_dmr_id() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2) && r.can_encode(Profile::Ambe2Dmr)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let dmr = Arc::new(crate::callsigns::Directory::default());
        dmr.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n3134086,KC2VRJ,Paul\n"));
        let nxdn = Arc::new(crate::callsigns::Directory::default());
        nxdn.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n34086,KC2VRJ,Paul\n"));
        let t = Instant::now();
        for (stream, nxdn_id, want) in [(11u32, 34086u16, 3_134_086u32), (12, 34087, 3_100_001)] {
            // An NXDN call from `nxdn_id` (the analog side sends under the bridge's NXDN ID).
            let mut a = Transcoder::new(vec![Family::Analog, Family::Nxdn], reg.clone(), Ident { nxdn_id, ..ident() }).unwrap();
            let mut fs = vec![];
            for i in 0..20 {
                fs.extend(a.analog_in(&pcm_frame(stream, i), t));
            }
            fs.extend(a.analog_in(&PcmFrame { stream_id: stream, last: true, ..Default::default() }, t));
            let mut x = Transcoder::new(vec![Family::Nxdn, Family::Dmr], reg.clone(), ident()).unwrap();
            x.callsigns = Some(dmr.clone());
            x.nxdn_callsigns = Some(nxdn.clone());
            let out: Vec<Dmrd> = fs.iter().flat_map(|e| if let Emit::Nxdn(f) = e { x.nxdn_in(f, t) } else { panic!() }).map(|e| if let Emit::Dmr(f) = e { f } else { panic!() }).collect();
            assert!(!out.is_empty(), "{nxdn_id}");
            assert_eq!(classify(&out[0]), Burst::Header(Some(Lc::new(LC_OPT_GROUP, 9, want))), "{nxdn_id}");
            assert!(out.iter().all(|f| f.src == want), "{nxdn_id}");
        }
    }

    #[test]
    fn callsign_speakers_get_their_radio_id() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2Dmr)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let d = Arc::new(crate::callsigns::Directory::default());
        d.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n3112345,N0ABC,Al\n"));
        let mut x = Transcoder::new(vec![Family::Dmr, Family::Analog], reg, ident()).unwrap();
        x.callsigns = Some(d);
        let t = Instant::now();
        for (stream, src, want) in [(5, "n0abc", 3_112_345), (6, "W9NOPE", 3_100_001)] {
            let mut fs = vec![];
            for i in 0..6 {
                fs.extend(x.analog_in(&PcmFrame { src: src.into(), ..pcm_frame(stream, i) }, t));
            }
            fs.extend(x.analog_in(&PcmFrame { stream_id: stream, last: true, ..Default::default() }, t));
            let fs: Vec<Dmrd> = fs.into_iter().map(|e| if let Emit::Dmr(f) = e { f } else { panic!() }).collect();
            assert_eq!(classify(&fs[0]), Burst::Header(Some(Lc::new(LC_OPT_GROUP, 9, want))), "{src}");
            assert!(fs.iter().all(|f| f.src == want), "{src}");
        }
        // And back: a DMR speaker goes into D-STAR under their callsign; one not in the list,
        // under the bridge's.
        let mut a = Transcoder::new(vec![Family::Analog, Family::Dmr], registry().unwrap(), ident()).unwrap();
        let mut y = Transcoder::new(vec![Family::Dmr, Family::Dstar], registry().unwrap(), ident()).unwrap();
        y.callsigns = x.callsigns.clone();
        for (stream, id, want) in [(7, "3112345", "N0ABC"), (8, "3199999", "N0OLU")] {
            let mut dmr = vec![];
            for i in 0..6 {
                dmr.extend(a.analog_in(&PcmFrame { src: id.into(), ..pcm_frame(stream, i) }, t));
            }
            dmr.extend(a.analog_in(&PcmFrame { stream_id: stream, last: true, ..Default::default() }, t));
            let ds: Vec<Emit> = dmr.iter().flat_map(|e| if let Emit::Dmr(f) = e { y.dmr_in(f, t) } else { panic!() }).collect();
            let my = ds.iter().find_map(|e| if let Emit::Dstar(DvFrame::Header { header, .. }) = e { Some(header.my.text()) } else { None }).expect("a D-STAR header");
            assert_eq!(my.trim(), want, "{id}");
        }
    }

    /// With OLU_TCD_LIB: analog -> P25 records -> analog.
    #[test]
    fn analog_to_p25_and_back() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Imbe)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::P25, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::P25, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut recs = vec![];
        for i in 0..20 {
            recs.extend(a.analog_in(&pcm_frame(3, i), t));
        }
        recs.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let recs: Vec<DataFrame> = recs.into_iter().map(|e| if let Emit::P25(f) = e { f } else { panic!() }).collect();
        // One record per 20 ms, LDU1 then LDU2 kinds, the bridge's source ID (node 1999 is no
        // radio ID); the
        // call completed with silence to whole LDUs (27 frames), then the end record.
        assert_eq!(recs.len(), 28);
        let kinds: Vec<u8> = recs.iter().map(|r| r.kind()).collect();
        assert_eq!(&kinds[..20], &[0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x6F, 0x70, 0x71, 0x72, 0x73, 0x62, 0x63]);
        assert_eq!(kinds[26], 0x6A);
        assert!(recs[27].is_end());
        assert_eq!(recs[4].record_src(), Some(3_100_001));
        assert!(recs.iter().all(|r| !r.shows_encryption()));
        // Back: 27 PCM frames, then the end.
        let mut pcm = vec![];
        for r in &recs {
            pcm.extend(b.p25_in(r, t));
        }
        assert_eq!(pcm.len(), 28);
        assert!(matches!(&pcm[27], Emit::Analog(f) if f.last));
        // An encrypted call (algorithm ID record) is ended where it shows.
        let mut c = Transcoder::new(vec![Family::P25, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut out = vec![];
        for r in &recs[..14] {
            out.extend(c.p25_in(r, t));
        }
        let mut alg = recs[14].clone();
        alg.rec[1] = 0x84;
        out.extend(c.p25_in(&alg, t));
        assert!(matches!(out.last(), Some(Emit::Analog(f)) if f.last));
        assert_eq!((c.stats.refused, c.active()), (1, 0));
        assert!(c.p25_in(&recs[15], t).is_empty(), "the rest of the call stays refused");
    }

    /// With OLU_TCD_LIB: analog -> NXDN (header, voice, trailer) -> analog; encrypted refused.
    #[test]
    fn analog_to_nxdn_and_back() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::Nxdn, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::Nxdn, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut fs = vec![];
        for i in 0..40 {
            fs.extend(a.analog_in(&pcm_frame(3, i), t));
        }
        fs.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let fs: Vec<olu_nxdn::DataFrame> = fs.into_iter().map(|e| if let Emit::Nxdn(f) = e { f } else { panic!() }).collect();
        // 800 ms: a header, 10 voice frames of four, a trailer; source = the node number.
        assert_eq!(fs.len(), 12);
        assert!(fs[0].is_start() && fs[11].is_end());
        assert_eq!(nxdn_content(&fs[0]), NxdnContent::Call { msg: olu_nxdn::frame::MSG_VCALL, src: 4321, dst: 10200, encrypted: false });
        // Node numbers from analog are not NXDN IDs: the bridge's.
        assert!(fs.iter().all(|f| f.stream_id == fs[0].stream_id && f.src == 4321));
        let mut pcm = vec![];
        for f in &fs {
            pcm.extend(b.nxdn_in(f, t));
        }
        assert_eq!(pcm.len(), 41);
        assert!(matches!(&pcm[0], Emit::Analog(f) if f.src == "4321"));
        assert!(matches!(&pcm[40], Emit::Analog(f) if f.last));
        // A cipher type in the header: refused, counted once.
        let mut c = Transcoder::new(vec![Family::Nxdn, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut h = fs[0].clone();
        h.frame[12] |= 0x40;
        assert!(c.nxdn_in(&h, t).is_empty());
        assert!(fs[1..].iter().all(|f| c.nxdn_in(f, t).is_empty()));
        assert_eq!((c.stats.refused, c.active()), (1, 0));
        // A source that does not fit 16 bits: the bridge's NXDN ID.
        let mut d = Transcoder::new(vec![Family::Nxdn, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut f = pcm_frame(8, 0);
        f.src = "3120999".into();
        assert!(matches!(&d.analog_in(&f, t)[..], [] ));
        let out: Vec<Emit> = (1..4).flat_map(|i| d.analog_in(&pcm_frame(8, i), t)).collect();
        assert!(matches!(&out[0], Emit::Nxdn(h) if h.src == 4321));
    }

    /// With OLU_TCD_LIB: analog -> YSF DN (header, voice, terminator) -> analog; VW refused.
    /// DMR -> NXDN and YSF, and YSF -> DMR, on one bridge with no analog member: the 49
    /// AMBE+2 bits arrive unchanged, re-blocked, and nothing is decoded or encoded except the
    /// silence that completes a last frame.
    #[test]
    fn ambe2_passes_between_dmr_nxdn_and_ysf() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2Dmr) && r.can_encode(Profile::Ambe2)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let t = Instant::now();
        let dmr_params = |fs: &[Emit]| -> Vec<[u8; 7]> {
            fs.iter()
                .filter_map(|e| if let Emit::Dmr(d) = e { Some(d) } else { None })
                .flat_map(|d| if let Burst::Voice { frames, .. } = classify(d) { frames.iter().map(|f| dmr_to_params(f).0).collect() } else { vec![] })
                .collect()
        };
        let mut a = Transcoder::new(vec![Family::Analog, Family::Dmr], reg.clone(), ident()).unwrap();
        let mut dmr: Vec<Emit> = (0..30).flat_map(|i| a.analog_in(&pcm_frame(3, i), t)).collect();
        dmr.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let sent = dmr_params(&dmr);
        assert_eq!(sent.len(), 30);

        let mut b = Transcoder::new(vec![Family::Dmr, Family::Nxdn, Family::Ysf], reg.clone(), ident()).unwrap();
        let out: Vec<Emit> = dmr.iter().flat_map(|e| if let Emit::Dmr(d) = e { b.dmr_in(d, t) } else { vec![] }).collect();
        let nxdn: Vec<[u8; 7]> = out.iter().filter_map(|e| if let Emit::Nxdn(f) = e { Some(f) } else { None }).flat_map(|f| if let NxdnContent::Voice(v) = nxdn_content(f) { v } else { vec![] }).collect();
        let ysf_frames: Vec<olu_ysf::DataFrame> = out.iter().filter_map(|e| if let Emit::Ysf(f) = e { Some(f.clone()) } else { None }).collect();
        let ysf: Vec<[u8; 7]> = ysf_frames.iter().flat_map(|f| if let YsfContent::Voice { frames, .. } = ysf_content(f) { frames } else { vec![] }).collect();
        // NXDN: 7 frames of four, the last completed with two of silence; YSF: 6 frames of five.
        assert_eq!((nxdn.len(), ysf.len()), (32, 30));
        assert_eq!(&nxdn[..30], &sent[..]);
        assert_eq!(ysf, sent);
        assert_eq!((b.stats.passed, b.stats.codec_errors, b.active()), (62, 0, 0));
        assert!(ysf_frames.last().unwrap().is_end());

        let mut c = Transcoder::new(vec![Family::Ysf, Family::Dmr], reg, ident()).unwrap();
        let back: Vec<Emit> = ysf_frames.iter().flat_map(|f| c.ysf_in(f, t)).collect();
        assert_eq!(dmr_params(&back), sent);
        assert!(matches!(back.last(), Some(Emit::Dmr(d)) if d.is_terminator()));
        assert_eq!(c.stats.passed, 30);
    }

    /// YSF Voice FR: analog -> VW (IMBE) and back; P25 -> YSF VW passes the IMBE bits
    /// unchanged, and so does YSF VW -> P25.
    #[test]
    fn ysf_voice_fr() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Imbe) && r.can_encode(Profile::Ambe2)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let t = Instant::now();
        let ysf = |e: Vec<Emit>| -> Vec<olu_ysf::DataFrame> { e.into_iter().filter_map(|e| if let Emit::Ysf(f) = e { Some(f) } else { None }).collect() };
        let imbe_of = |fs: &[olu_ysf::DataFrame]| -> Vec<Vec<u8>> { fs.iter().flat_map(|f| if let YsfContent::VoiceFr { frames, fec_errors: 0 } = ysf_content(f) { frames.iter().map(|u| u.to_vec()).collect() } else { vec![] }).collect() };
        let mut a = Transcoder::new(vec![Family::Ysf, Family::Analog], reg.clone(), ident_vw()).unwrap();
        let mut e: Vec<Emit> = (0..50).flat_map(|i| a.analog_in(&pcm_frame(3, i), t)).collect();
        e.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let fs = ysf(e);
        assert_eq!(fs.len(), 12);
        assert_eq!(fs[0].fich().unwrap().dt, olu_ysf::fich::DT_VOICE_FR);
        assert_eq!(imbe_of(&fs).len(), 50);
        // Back to analog (a DN bridge receives VW too).
        let mut b = Transcoder::new(vec![Family::Ysf, Family::Analog], reg.clone(), ident()).unwrap();
        let pcm: Vec<Emit> = fs.iter().flat_map(|f| b.ysf_in(f, t)).collect();
        assert_eq!(pcm.len(), 51);
        assert_eq!(b.stats.codec_errors, 0);

        // P25 -> YSF VW: the IMBE frames of the records, unchanged.
        let mut c = Transcoder::new(vec![Family::Analog, Family::P25], reg.clone(), ident()).unwrap();
        let mut recs: Vec<Emit> = (0..45).flat_map(|i| c.analog_in(&pcm_frame(4, i), t)).collect();
        recs.extend(c.analog_in(&PcmFrame { stream_id: 4, last: true, ..Default::default() }, t));
        let recs: Vec<DataFrame> = recs.into_iter().filter_map(|e| if let Emit::P25(f) = e { Some(f) } else { None }).collect();
        let sent: Vec<Vec<u8>> = recs.iter().filter_map(|r| r.imbe().map(|i| i.to_vec())).collect();
        assert_eq!(sent.len(), 45);
        let mut d = Transcoder::new(vec![Family::P25, Family::Ysf], reg.clone(), ident_vw()).unwrap();
        let vw = ysf(recs.iter().flat_map(|r| d.p25_in(r, t)).collect());
        assert_eq!(imbe_of(&vw), sent);
        assert_eq!((d.stats.passed, d.stats.codec_errors), (45, 0));
        assert!(vw.last().unwrap().is_end());
        // And back: YSF VW -> P25.
        let mut g = Transcoder::new(vec![Family::Ysf, Family::P25], reg, ident()).unwrap();
        let back: Vec<DataFrame> = vw.iter().flat_map(|f| g.ysf_in(f, t)).filter_map(|e| if let Emit::P25(f) = e { Some(f) } else { None }).collect();
        let got: Vec<Vec<u8>> = back.iter().filter_map(|r| r.imbe().map(|i| i.to_vec())).collect();
        assert_eq!(got, sent);
        assert!(back.last().unwrap().is_end());
        assert_eq!(g.stats.passed, 45);
    }

    #[test]
    fn analog_to_ysf_and_back() {
        let Some(reg) = registry().filter(|r| r.can_encode(Profile::Ambe2)) else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let mut a = Transcoder::new(vec![Family::Ysf, Family::Analog], reg.clone(), ident()).unwrap();
        let mut b = Transcoder::new(vec![Family::Ysf, Family::Analog], reg, ident()).unwrap();
        let t = Instant::now();
        let mut fs = vec![];
        for i in 0..50 {
            fs.extend(a.analog_in(&pcm_frame(3, i), t));
        }
        fs.extend(a.analog_in(&PcmFrame { stream_id: 3, last: true, ..Default::default() }, t));
        let fs: Vec<olu_ysf::DataFrame> = fs.into_iter().map(|e| if let Emit::Ysf(f) = e { f } else { panic!() }).collect();
        // 1 s: a header, 10 voice frames of five, a terminator; node 1999 has no callsign.
        assert_eq!(fs.len(), 12);
        assert_eq!(ysf_content(&fs[0]), YsfContent::Header { src: Some("N0OLU".into()) });
        assert!(fs[11].is_end() && !fs[10].is_end());
        assert!(fs.iter().all(|f| f.stream_id == fs[0].stream_id && f.src.text() == "N0OLU" && f.gateway.text() == "N0OLU"));
        let mut pcm = vec![];
        for f in &fs {
            pcm.extend(b.ysf_in(f, t));
        }
        assert_eq!(pcm.len(), 51);
        assert!(matches!(&pcm[0], Emit::Analog(f) if f.src == "N0OLU"));
        assert!(matches!(&pcm[50], Emit::Analog(f) if f.last));
        // Data FR is not voice: refused once.
        let mut c = Transcoder::new(vec![Family::Ysf, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut data = fs[3].clone();
        let mut fich = data.fich().unwrap();
        fich.dt = olu_ysf::fich::DT_DATA_FR;
        data.radio[5..30].copy_from_slice(&fich.encode());
        assert!(c.ysf_in(&data, t).is_empty() && c.ysf_in(&data, t).is_empty());
        assert_eq!((c.stats.refused, c.active()), (1, 0));
        // A callsign source is kept.
        let mut d = Transcoder::new(vec![Family::Ysf, Family::Analog], registry().unwrap(), ident()).unwrap();
        let mut f = pcm_frame(9, 0);
        f.src = "w1aw".into();
        assert!(matches!(&d.analog_in(&f, t)[..], [] ));
        let out: Vec<Emit> = (1..5).flat_map(|i| d.analog_in(&pcm_frame(9, i), t)).collect();
        assert!(matches!(&out[0], Emit::Ysf(h) if h.src.text() == "W1AW"));
    }
}
