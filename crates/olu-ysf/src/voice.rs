//! The payload of YSF voice frames in V/D mode 2 ("DN": AMBE+2 half rate).
//!
//! The 90-byte payload after sync and FICH is five 18-byte sub-blocks. In a header or terminator
//! each sub-block holds 9 bytes of CSD1 (destination and source callsigns) and then 9 bytes of
//! CSD2 (downlink and uplink callsigns). In a V/D mode 2 communications frame each sub-block holds
//! 40 bits of DCH (one 10-byte data field per frame, chosen by the FICH frame number: 0
//! destination, 1 source, 2 downlink, 3 uplink, ...) and 104 bits of VCH (one 20 ms voice frame).
//!
//! Data channels: the bytes are whitened, a CRC-16/CCITT is appended, then 4 zero tail bits, all
//! rate-1/2 convolutionally coded, and the coded bit pairs are interleaved (columns of 40 bits).
//! A VCH: the 49 AMBE+2 bits (a: 12, b: 12, c: 25) with a, b and the first 3 bits of c each sent
//! three times, then the other 22 bits of c and a zero, whitened and interleaved 26x4.
//!
//! V/D mode 1: each sub-block holds 9 bytes of a data channel laid out as CSD1 (20 bytes per
//! frame: destination and source in frame 0, downlink and uplink in frame 1), then one AMBE+2
//! frame as DMR sends it (72 bits with FEC, `olu_codec::ambe2`), not whitened.
//!
//! Voice FR ("VW"): each sub-block is one full-rate IMBE frame with its FEC (`olu_codec::imbe`),
//! 144 bits interleaved 24x6. The first communications frame of a call may instead carry data in
//! its first 45 bytes (frame number 0, frame total 1) and voice only in sub-blocks 3 and 4.

use crate::fec::{conv_encode, crc_ccitt, viterbi_decode};
use crate::fich::{Fich, DT_VD_MODE1, DT_VD_MODE2, DT_VOICE_FR, FI_COMMUNICATIONS, FI_HEADER, FI_TERMINATOR};
use olu_codec::imbe;
pub use olu_codec::imbe::IMBE_BYTES;
use crate::frame::{Callsign, DataFrame, CALLSIGN_LEN, SYNC};

pub const AMBE_BYTES: usize = 7;
/// Voice frames per YSF frame (100 ms).
pub const VOICE_FRAMES: usize = 5;
const PAYLOAD: usize = 30;
/// Message route "busy", as reflectors and gateways send.
const MR_BUSY: u8 = 2;

fn bit(b: &[u8], i: usize) -> bool {
    b[i / 8] & (0x80 >> (i % 8)) != 0
}

fn set_bit(b: &mut [u8], i: usize, v: bool) {
    if v {
        b[i / 8] |= 0x80 >> (i % 8);
    } else {
        b[i / 8] &= !(0x80 >> (i % 8));
    }
}

/// The whitening sequence: x^9 + x^5 + 1, from the state that starts it with 0x93, 0xD7, ...
pub fn whitening(n: usize) -> Vec<u8> {
    let mut s: Vec<bool> = [1, 0, 0, 1, 0, 0, 1, 1, 1].iter().map(|&b| b == 1).collect();
    while s.len() < n * 8 {
        let k = s.len();
        s.push(s[k - 5] ^ s[k - 9]);
    }
    let mut out = vec![0u8; n];
    for (i, &b) in s.iter().take(n * 8).enumerate() {
        set_bit(&mut out, i, b);
    }
    out
}

/// A data channel of `bytes` data bytes spread over `per` bytes of each of the 5 sub-blocks,
/// starting at byte `at` of each.
struct Channel {
    bytes: usize,
    per: usize,
    at: usize,
}

const CSD1: Channel = Channel { bytes: 20, per: 9, at: 0 };
const CSD2: Channel = Channel { bytes: 20, per: 9, at: 9 };
const DCH: Channel = Channel { bytes: 10, per: 5, at: 0 };

impl Channel {
    /// Coded bit pairs.
    fn pairs(&self) -> usize {
        (self.bytes + 2) * 8 + 4
    }

    /// Bit position (in the channel's own bytes) of coded pair `i`.
    fn position(&self, i: usize) -> usize {
        (i % self.per) * 40 + (i / self.per) * 2
    }

    fn write(&self, payload: &mut [u8], data: &[u8]) {
        let mut b: Vec<u8> = data.iter().zip(whitening(self.bytes)).map(|(d, w)| d ^ w).collect();
        b.extend(crc_ccitt(&b).to_be_bytes());
        let mut bits: Vec<u8> = (0..b.len() * 8).map(|i| u8::from(bit(&b, i))).collect();
        bits.extend([0; 4]);
        let coded = conv_encode(&bits);
        let mut ch = vec![0u8; self.per * 5];
        for i in 0..self.pairs() {
            let n = self.position(i);
            set_bit(&mut ch, n, coded[2 * i] != 0);
            set_bit(&mut ch, n + 1, coded[2 * i + 1] != 0);
        }
        for k in 0..5 {
            payload[18 * k + self.at..][..self.per].copy_from_slice(&ch[k * self.per..][..self.per]);
        }
    }

    /// The data bytes, if the CRC matches after decoding.
    fn read(&self, payload: &[u8]) -> Option<Vec<u8>> {
        let mut ch = vec![0u8; self.per * 5];
        for k in 0..5 {
            ch[k * self.per..][..self.per].copy_from_slice(&payload[18 * k + self.at..][..self.per]);
        }
        let mut pairs = Vec::with_capacity(self.pairs() * 2);
        for i in 0..self.pairs() {
            let n = self.position(i);
            pairs.push(u8::from(bit(&ch, n)));
            pairs.push(u8::from(bit(&ch, n + 1)));
        }
        let bits = viterbi_decode(&pairs);
        let mut b = vec![0u8; self.bytes + 2];
        for (i, &v) in bits.iter().take(b.len() * 8).enumerate() {
            set_bit(&mut b, i, v != 0);
        }
        if crc_ccitt(&b[..self.bytes]).to_be_bytes() != b[self.bytes..] {
            return None;
        }
        Some(b[..self.bytes].iter().zip(whitening(self.bytes)).map(|(d, w)| d ^ w).collect())
    }
}

/// Bit position of VCH bit `i` (0-103) in sub-block `k`, counted from the payload's start.
fn vch_position(k: usize, i: usize) -> usize {
    40 + 144 * k + (i % 26) * 4 + i / 26
}

fn write_vch(payload: &mut [u8], k: usize, ambe: &[u8; AMBE_BYTES]) {
    let mut v = [0u8; 13];
    for i in 0..27 {
        // a (12), b (12), then the first 3 bits of c: each three times.
        let s = bit(ambe, i);
        for r in 0..3 {
            set_bit(&mut v, 3 * i + r, s);
        }
    }
    for i in 0..22 {
        set_bit(&mut v, 81 + i, bit(ambe, 27 + i));
    }
    for (b, w) in v.iter_mut().zip(whitening(13)) {
        *b ^= w;
    }
    for i in 0..104 {
        set_bit(payload, vch_position(k, i), bit(&v, i));
    }
}

/// The AMBE+2 frame of sub-block `k`, and the number of repeated bits that disagreed (each
/// triple is decided by majority).
fn read_vch(payload: &[u8], k: usize) -> ([u8; AMBE_BYTES], u32) {
    let w = whitening(13);
    let mut v = [0u8; 13];
    for i in 0..104 {
        set_bit(&mut v, i, bit(payload, vch_position(k, i)));
    }
    for (b, w) in v.iter_mut().zip(w) {
        *b ^= w;
    }
    let mut a = [0u8; AMBE_BYTES];
    let mut errs = 0;
    for i in 0..27 {
        let ones = (0..3).filter(|&r| bit(&v, 3 * i + r)).count();
        if matches!(ones, 1 | 2) {
            errs += 1;
        }
        set_bit(&mut a, i, ones >= 2);
    }
    for i in 0..22 {
        set_bit(&mut a, 27 + i, bit(&v, 81 + i));
    }
    (a, errs)
}

/// Where coded bit i of a VW sub-block goes: rows of 24 (row r = i / 24, column k = i % 24),
/// columns in pairs of 12 bits.
fn vw_position(i: usize) -> usize {
    let (r, k) = (i / 24, i % 24);
    12 * (k / 2) + if matches!(k % 2, 0) { r } else { 6 + (r ^ 1) }
}

fn write_vw(payload: &mut [u8], k: usize, u: &[u8; IMBE_BYTES]) {
    let c = imbe::encode(u);
    for (i, &b) in c.iter().enumerate() {
        set_bit(payload, 144 * k + vw_position(i), b);
    }
}

fn read_vw(payload: &[u8], k: usize) -> ([u8; IMBE_BYTES], u32) {
    let mut c = [false; imbe::BITS];
    for (i, b) in c.iter_mut().enumerate() {
        *b = bit(payload, 144 * k + vw_position(i));
    }
    imbe::decode(&c)
}

/// What a received frame holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A header: the source callsign from CSD1 (if it decoded).
    Header { src: Option<String> },
    /// V/D mode 2 voice: five AMBE+2 frames.
    Voice { frames: Vec<[u8; AMBE_BYTES]>, repeat_errors: u32 },
    /// V/D mode 1: five AMBE+2 frames in DMR's 72-bit form.
    VoiceDmr { frames: Vec<[u8; 9]> },
    /// Voice FR ("VW"): full-rate IMBE frames (five, or two in a call's first frame), and the
    /// bits their FEC corrected.
    VoiceFr { frames: Vec<[u8; IMBE_BYTES]>, fec_errors: u32 },
    Terminator,
    /// Data (Data FR mode), or a data type not known.
    Unsupported { dt: u8 },
    /// No valid sync or FICH.
    Other,
}

pub fn content(f: &DataFrame) -> Content {
    let Some(fich) = f.has_sync().then(|| f.fich()).flatten() else {
        return Content::Other;
    };
    let p = &f.radio[PAYLOAD..];
    match fich.fi {
        FI_HEADER => Content::Header { src: CSD1.read(p).map(|d| Callsign::from_slice(&d[CALLSIGN_LEN..]).text()) },
        FI_TERMINATOR => Content::Terminator,
        FI_COMMUNICATIONS if fich.dt == DT_VD_MODE2 => {
            let mut frames = vec![];
            let mut repeat_errors = 0;
            for k in 0..VOICE_FRAMES {
                let (a, e) = read_vch(p, k);
                frames.push(a);
                repeat_errors += e;
            }
            Content::Voice { frames, repeat_errors }
        }
        FI_COMMUNICATIONS if fich.dt == DT_VD_MODE1 => {
            let frames = (0..VOICE_FRAMES).map(|k| p[18 * k + 9..18 * k + 18].try_into().expect("9 bytes")).collect();
            Content::VoiceDmr { frames }
        }
        FI_COMMUNICATIONS if fich.dt == DT_VOICE_FR => {
            let first = if fich.fn_ == 0 && fich.ft == 1 { 3 } else { 0 };
            let mut frames = vec![];
            let mut fec_errors = 0;
            for k in first..VOICE_FRAMES {
                let (u, e) = read_vw(p, k);
                frames.push(u);
                fec_errors += e;
            }
            Content::VoiceFr { frames, fec_errors }
        }
        FI_COMMUNICATIONS => Content::Unsupported { dt: fich.dt },
        _ => Content::Other,
    }
}

/// The DCH field of a V/D mode 2 frame, if its CRC matches.
pub fn dch(f: &DataFrame) -> Option<Vec<u8>> {
    DCH.read(&f.radio[PAYLOAD..])
}

/// Puts `data` in the DCH field of a V/D mode 2 frame.
pub fn set_dch(f: &mut DataFrame, data: &[u8; 10]) {
    DCH.write(&mut f.radio[PAYLOAD..], data);
}

/// The CSD1 field (destination, source) of a header or terminator, if its CRC matches.
pub fn csd1(f: &DataFrame) -> Option<Vec<u8>> {
    CSD1.read(&f.radio[PAYLOAD..])
}

/// Builds the network frames of one call from `src`, sent by `gateway`: V/D mode 2 unless
/// [`CallBuilder::full_rate`] makes it Voice FR.
#[derive(Debug, Clone)]
pub struct CallBuilder {
    gateway: Callsign,
    src: Callsign,
    dt: u8,
    /// Communications frames sent so far.
    pub voice: u32,
}

impl CallBuilder {
    pub fn new(gateway: Callsign, src: Callsign) -> CallBuilder {
        CallBuilder { gateway, src, dt: DT_VD_MODE2, voice: 0 }
    }

    /// A Voice FR ("VW") call: send its voice with [`CallBuilder::voice_fr`].
    pub fn full_rate(mut self) -> CallBuilder {
        self.dt = DT_VOICE_FR;
        self
    }

    fn frame(&self, fich: Fich, counter: u8, eot: bool) -> DataFrame {
        let mut radio = [0u8; 120];
        radio[..5].copy_from_slice(&SYNC);
        radio[5..PAYLOAD].copy_from_slice(&fich.encode());
        DataFrame { gateway: self.gateway, src: self.src, dst: Callsign::new("ALL"), counter, eot, radio, stream_id: 0 }
    }

    fn fich(&self, fi: u8, fn_: u8, ft: u8) -> Fich {
        Fich { fi, cs: 2, fn_, ft, mr: MR_BUSY, dt: self.dt, ..Fich::default() }
    }

    fn control(&self, fi: u8, counter: u8, eot: bool) -> DataFrame {
        let mut f = self.frame(self.fich(fi, 0, 7), counter, eot);
        let csd1 = [*b"**********", self.src.0].concat();
        CSD1.write(&mut f.radio[PAYLOAD..], &csd1);
        CSD2.write(&mut f.radio[PAYLOAD..], &[b' '; 20]);
        f
    }

    pub fn header(&self) -> DataFrame {
        self.control(FI_HEADER, 0, false)
    }

    pub fn terminator(&self) -> DataFrame {
        self.control(FI_TERMINATOR, ((self.voice + 1) & 0x7F) as u8, true)
    }

    /// Five voice frames (100 ms). The DCH carries the destination, the source and the
    /// downlink (this gateway) in frames 0-2, blanks after.
    pub fn voice(&mut self, frames: &[[u8; AMBE_BYTES]; VOICE_FRAMES]) -> DataFrame {
        debug_assert_eq!(self.dt, DT_VD_MODE2);
        let fn_ = (self.voice % 7) as u8;
        let mut f = self.frame(self.fich(FI_COMMUNICATIONS, fn_, 6), ((self.voice + 1) & 0x7F) as u8, false);
        let p = &mut f.radio[PAYLOAD..];
        let field = match fn_ {
            0 => *b"**********",
            1 => self.src.0,
            2 => self.gateway.0,
            _ => [b' '; 10],
        };
        DCH.write(p, &field);
        for (k, a) in frames.iter().enumerate() {
            write_vch(p, k, a);
        }
        self.voice += 1;
        f
    }
}

impl CallBuilder {
    /// Five full-rate IMBE frames (100 ms) of a Voice FR call; every frame carries voice in all
    /// five sub-blocks.
    pub fn voice_fr(&mut self, frames: &[[u8; IMBE_BYTES]; VOICE_FRAMES]) -> DataFrame {
        debug_assert_eq!(self.dt, DT_VOICE_FR);
        let fn_ = (self.voice % 7) as u8;
        let mut f = self.frame(self.fich(FI_COMMUNICATIONS, fn_, 6), ((self.voice + 1) & 0x7F) as u8, false);
        for (k, u) in frames.iter().enumerate() {
            write_vw(&mut f.radio[PAYLOAD..], k, u);
        }
        self.voice += 1;
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mode 1 data channel in frame 0 (destination, source) and the voice as is.
    #[test]
    fn vd_mode1_voice() {
        let b = CallBuilder::new(Callsign::new("N0GW"), Callsign::new("N0SRC"));
        let mut f = b.header();
        let fich = Fich { fi: FI_COMMUNICATIONS, cs: 2, fn_: 0, ft: 6, mr: MR_BUSY, dt: DT_VD_MODE1, ..Fich::default() };
        f.radio[5..PAYLOAD].copy_from_slice(&fich.encode());
        let p = &mut f.radio[PAYLOAD..];
        p.fill(0);
        CSD1.write(p, &[*b"**********", *b"N0SRC     "].concat());
        let frames: Vec<[u8; 9]> = (0..5).map(|k| core::array::from_fn(|i| (k * 31 + i * 7) as u8)).collect();
        for (k, a) in frames.iter().enumerate() {
            p[18 * k + 9..18 * k + 18].copy_from_slice(a);
        }
        assert_eq!(content(&f), Content::VoiceDmr { frames });
        assert_eq!(&csd1(&f).unwrap()[10..15], b"N0SRC");
    }

    #[test]
    fn vw_interleave() {
        let mut v: Vec<usize> = (0..144).map(vw_position).collect();
        assert_eq!(&v[..8], &[0, 7, 12, 19, 24, 31, 36, 43]);
        assert_eq!(&v[24..28], &[1, 6, 13, 18]);
        assert_eq!(v[143], 142);
        v.sort();
        assert_eq!(v, (0..144).collect::<Vec<_>>());
    }

    #[test]
    fn voice_fr_call() {
        let mut b = CallBuilder::new(Callsign::new("N0GW"), Callsign::new("N0SRC")).full_rate();
        let h = b.header();
        assert_eq!(h.fich().unwrap().dt, DT_VOICE_FR);
        assert_eq!(content(&h), Content::Header { src: Some("N0SRC".into()) });
        let frames: [[u8; IMBE_BYTES]; 5] = core::array::from_fn(|k| core::array::from_fn(|i| (k * 37 + i * 11) as u8));
        let mut v = b.voice_fr(&frames);
        assert_eq!(content(&v), Content::VoiceFr { frames: frames.to_vec(), fec_errors: 0 });
        v.radio[PAYLOAD + 40] ^= 0x10;
        assert_eq!(content(&v), Content::VoiceFr { frames: frames.to_vec(), fec_errors: 1 });
        // A first frame with data: frame total 1, voice in sub-blocks 3 and 4.
        let mut fich = v.fich().unwrap();
        (fich.fn_, fich.ft) = (0, 1);
        v.radio[5..PAYLOAD].copy_from_slice(&fich.encode());
        assert_eq!(content(&v), Content::VoiceFr { frames: frames[3..].to_vec(), fec_errors: 0 });
        assert!(b.terminator().is_end());
    }

    #[test]
    fn whitening_sequence() {
        assert_eq!(whitening(20), [0x93, 0xD7, 0x51, 0x21, 0x9C, 0x2F, 0x6C, 0xD0, 0xEF, 0x0F, 0xF8, 0x3D, 0xF1, 0x73, 0x20, 0x94, 0xED, 0x1E, 0x7C, 0xD8]);
    }

    #[test]
    fn interleavers_are_permutations() {
        for ch in [CSD1, DCH] {
            let mut seen: Vec<usize> = (0..ch.pairs()).flat_map(|i| [ch.position(i), ch.position(i) + 1]).collect();
            seen.sort();
            assert_eq!(seen, (0..ch.pairs() * 2).collect::<Vec<_>>());
        }
        let mut v: Vec<usize> = (0..104).map(|i| vch_position(0, i) - 40).collect();
        v.sort();
        assert_eq!(v, (0..104).collect::<Vec<_>>());
    }

    #[test]
    fn call_round_trip() {
        let mut b = CallBuilder::new(Callsign::new("OLU"), Callsign::new("N0CALL"));
        let h = b.header();
        assert_eq!(content(&h), Content::Header { src: Some("N0CALL".into()) });
        assert_eq!(h.fich().unwrap().fi, FI_HEADER);
        let frames: [[u8; 7]; 5] = core::array::from_fn(|i| [0x10 * i as u8 + 1, 2, 3, 4, 5, 6, 0x80]);
        for n in 0..8 {
            let v = b.voice(&frames);
            assert_eq!(content(&v), Content::Voice { frames: frames.to_vec(), repeat_errors: 0 });
            let f = v.fich().unwrap();
            assert_eq!((f.fn_, f.ft, f.dt), ((n % 7) as u8, 6, DT_VD_MODE2));
            let d = dch(&v).unwrap();
            if n == 1 {
                assert_eq!(&d, b"N0CALL    ");
            }
        }
        let t = b.terminator();
        assert!(t.is_end() && content(&t) == Content::Terminator);
        assert_eq!(&csd1(&t).unwrap()[..10], b"**********");
    }

    #[test]
    fn repeated_bits_correct_single_errors() {
        let mut b = CallBuilder::new(Callsign::new("OLU"), Callsign::new("N0CALL"));
        let frames: [[u8; 7]; 5] = core::array::from_fn(|i| [0xA5 ^ i as u8, 0x5A, 3, 4, 5, 6, 0x80]);
        let mut v = b.voice(&frames);
        // One bit of a repeated triple flipped on the air.
        let n = PAYLOAD * 8 + vch_position(2, 4);
        v.radio[n / 8] ^= 0x80 >> (n % 8);
        assert_eq!(content(&v), Content::Voice { frames: frames.to_vec(), repeat_errors: 1 });
    }
}
