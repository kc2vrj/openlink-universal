//! The inside of a 33-byte network frame of an NXDN voice call (4800 bit/s, EHR).
//!
//! Byte 0 is the LICH: RF channel type (2 bits), functional channel type (2), option (2),
//! direction (1), parity (1). Bytes 1-4 are the SACCH: structure (2 bits) and RAN (6), 18 bits of
//! layer-3 message, a 6-bit CRC. Bytes 5-32 are two 14-byte halves, each holding either two
//! voice frames (49-bit AMBE+2, without FEC: one at bit 0 of the half, one at bit 49) or a
//! FACCH1: 80 bits of layer-3 message and a 12-bit CRC.
//!
//! The LICH option says which halves are voice. A call's header and trailer steal both halves
//! for FACCH1 (a VCALL or TX_REL message, the same in each); voice frames carry the call's VCALL
//! message across four SACCHs (structure 3, 2, 1, 0: message bits 0-17, 18-35, 36-53, 54-71).

use crate::frame::{DataFrame, FLAG_END, FLAG_GROUP, FLAG_START, FRAME_LEN, MSG_TX_REL, MSG_VCALL};

/// AMBE+2 frame bytes: 49 bits, MSB first.
pub const AMBE_BYTES: usize = 7;
pub const AMBE_BITS: usize = 49;

/// RF channel types (LICH bits 7-6).
pub const RFCT_RTCH: u8 = 1;
pub const RFCT_RDCH: u8 = 2;
/// Functional channel types (LICH bits 5-4).
pub const FCT_SACCH_NS: u8 = 0;
pub const FCT_SACCH_SS: u8 = 2;
/// LICH options (bits 3-2): which halves are stolen for FACCH1.
pub const STEAL_BOTH: u8 = 0;
pub const STEAL_FIRST: u8 = 1;
pub const STEAL_SECOND: u8 = 2;
pub const STEAL_NONE: u8 = 3;

/// Layer-3 message type of the SACCH in frames that carry no part of a call message.
pub const MSG_IDLE: u8 = 0x10;

/// A LICH byte with its parity bit (inbound: as a radio sends it).
pub fn lich(rfct: u8, fct: u8, option: u8) -> u8 {
    let b = (rfct & 3) << 6 | (fct & 3) << 4 | (option & 3) << 2;
    // Even parity over the top four bits.
    b | u8::from(matches!((b >> 4).count_ones() % 2, 1))
}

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

fn crc(b: &[u8], bits: usize, width: u32, poly: u16) -> u16 {
    let top = 1u16 << (width - 1);
    let mask = (1u16 << width) - 1;
    let mut c = mask;
    for i in 0..bits {
        let fb = bit(b, i) ^ (c & top != 0);
        c = (c << 1) & mask;
        if fb {
            c ^= poly;
        }
    }
    c
}

/// CRC-6 of the SACCH (first 26 bits; x^6+x^5+x^2+x+1, all ones initially).
pub fn crc6(sacch: &[u8]) -> u8 {
    crc(sacch, 26, 6, 0x27) as u8
}

/// CRC-12 of a FACCH1 (first 80 bits; x^12+x^11+x^3+x^2+x+1, all ones initially).
pub fn crc12(facch: &[u8]) -> u16 {
    crc(facch, 80, 12, 0x80F)
}

fn put(b: &mut [u8], at: usize, width: usize, v: u32) {
    for i in 0..width {
        set_bit(b, at + i, v >> (width - 1 - i) & 1 != 0);
    }
}

fn get(b: &[u8], at: usize, width: usize) -> u32 {
    (0..width).fold(0, |v, i| v << 1 | u32::from(bit(b, at + i)))
}

/// A SACCH: structure, RAN and 18 message bits, with its CRC.
pub fn sacch(structure: u8, ran: u8, data18: u32) -> [u8; 4] {
    let mut s = [0u8; 4];
    s[0] = (structure & 3) << 6 | (ran & 0x3F);
    put(&mut s, 8, 18, data18);
    let c = crc6(&s);
    put(&mut s, 26, 6, u32::from(c));
    s
}

pub fn sacch_ok(s: &[u8]) -> bool {
    get(s, 26, 6) == u32::from(crc6(s))
}

/// A FACCH1 half: 10 bytes of layer-3 message and its CRC (14 bytes, the last two bits spare).
pub fn facch1(msg: &[u8; 10]) -> [u8; 14] {
    let mut f = [0u8; 14];
    f[..10].copy_from_slice(msg);
    let c = crc12(&f);
    put(&mut f, 80, 12, u32::from(c));
    f
}

pub fn facch1_ok(f: &[u8]) -> bool {
    get(f, 80, 12) == u32::from(crc12(f))
}

/// A VCALL or TX_REL message: group call from `src` to `dst`, clear (no cipher).
pub fn call_message(msg: u8, src: u16, dst: u16) -> [u8; 10] {
    let [s0, s1] = src.to_be_bytes();
    let [d0, d1] = dst.to_be_bytes();
    // Byte 2: call type 001 (conference, i.e. a group). Byte 7: cipher type 0, key 0.
    [msg, 0x00, 0x20, s0, s1, d0, d1, 0x00, 0x00, 0x00]
}

/// What a received frame of a voice call holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A header (VCALL) or trailer (TX_REL) message, from a FACCH1.
    Call { msg: u8, src: u16, dst: u16, encrypted: bool },
    /// Voice: the 49-bit frames of the halves that are not stolen, in order.
    Voice(Vec<[u8; AMBE_BYTES]>),
    /// Data or control: no audio.
    Other,
}

/// The voice frame `i` (0-3) of a frame's payload.
pub fn ambe(frame: &[u8; FRAME_LEN], i: usize) -> [u8; AMBE_BYTES] {
    let at = 5 * 8 + (i / 2) * 14 * 8 + (i % 2) * AMBE_BITS;
    let mut a = [0u8; AMBE_BYTES];
    for k in 0..AMBE_BITS {
        set_bit(&mut a, k, bit(frame, at + k));
    }
    a
}

pub fn set_ambe(frame: &mut [u8; FRAME_LEN], i: usize, a: &[u8; AMBE_BYTES]) {
    let at = 5 * 8 + (i / 2) * 14 * 8 + (i % 2) * AMBE_BITS;
    for k in 0..AMBE_BITS {
        set_bit(frame, at + k, bit(a, k));
    }
}

pub fn content(f: &DataFrame) -> Content {
    let l = f.frame[0];
    if f.flags & crate::frame::FLAG_DATA != 0 || !matches!(l >> 6, RFCT_RTCH | RFCT_RDCH) {
        return Content::Other;
    }
    match (l >> 2) & 3 {
        STEAL_BOTH => {
            let m = &f.frame[5..15];
            match m[0] & 0x3F {
                MSG_VCALL | MSG_TX_REL => Content::Call {
                    msg: m[0] & 0x3F,
                    src: u16::from_be_bytes([m[3], m[4]]),
                    dst: u16::from_be_bytes([m[5], m[6]]),
                    // Byte 7: cipher type in the top two bits.
                    encrypted: m[7] & 0xC0 != 0,
                },
                _ => Content::Other,
            }
        }
        STEAL_FIRST => Content::Voice(vec![ambe(&f.frame, 2), ambe(&f.frame, 3)]),
        STEAL_SECOND => Content::Voice(vec![ambe(&f.frame, 0), ambe(&f.frame, 1)]),
        _ => Content::Voice((0..4).map(|i| ambe(&f.frame, i)).collect()),
    }
}

/// Builds the network frames of one group call from `src` to `dst` (a system that sends it may
/// re-address the header and trailer to its own talkgroup).
#[derive(Debug, Clone)]
pub struct CallBuilder {
    src: u16,
    dst: u16,
    /// Voice frames sent so far.
    pub voice: u32,
}

impl CallBuilder {
    pub fn new(src: u16, dst: u16) -> CallBuilder {
        CallBuilder { src, dst, voice: 0 }
    }

    fn control(&self, msg: u8, flags: u8) -> DataFrame {
        let mut frame = [0u8; FRAME_LEN];
        frame[0] = lich(RFCT_RDCH, FCT_SACCH_NS, STEAL_BOTH);
        frame[1..5].copy_from_slice(&sacch(0, 0, u32::from(MSG_IDLE) << 10));
        let f = facch1(&call_message(msg, self.src, self.dst));
        frame[5..19].copy_from_slice(&f);
        frame[19..33].copy_from_slice(&f);
        DataFrame { src: self.src, dst: self.dst, flags: FLAG_GROUP | flags, frame, stream_id: 0 }
    }

    pub fn header(&self) -> DataFrame {
        self.control(MSG_VCALL, FLAG_START)
    }

    pub fn trailer(&self) -> DataFrame {
        self.control(MSG_TX_REL, FLAG_END)
    }

    /// Four voice frames (80 ms); the SACCH carries a quarter of the VCALL message.
    pub fn voice(&mut self, frames: &[[u8; AMBE_BYTES]; 4]) -> DataFrame {
        let mut frame = [0u8; FRAME_LEN];
        frame[0] = lich(RFCT_RDCH, FCT_SACCH_SS, STEAL_NONE);
        let part = (self.voice % 4) as usize;
        let m = call_message(MSG_VCALL, self.src, self.dst);
        frame[1..5].copy_from_slice(&sacch(3 - part as u8, 0, get(&m, part * 18, 18)));
        for (i, a) in frames.iter().enumerate() {
            set_ambe(&mut frame, i, a);
        }
        self.voice += 1;
        DataFrame { src: self.src, dst: self.dst, flags: FLAG_GROUP, frame, stream_id: 0 }
    }
}

/// Re-address a header or trailer: both FACCH1 copies, keeping their CRCs valid.
pub(crate) fn readdress(frame: &mut [u8; FRAME_LEN], tg: u16) {
    for at in [5, 19] {
        let half = &mut frame[at..at + 14];
        if !matches!(half[0] & 0x3F, MSG_VCALL | MSG_TX_REL) {
            continue;
        }
        let was_ok = facch1_ok(half);
        half[2] |= 0x20;
        half[5..7].copy_from_slice(&tg.to_be_bytes());
        if was_ok {
            let c = crc12(half);
            put(half, 80, 12, u32::from(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lich_values() {
        // As radios send them: header/trailer 0x81, voice 0xAC.
        assert_eq!(lich(RFCT_RDCH, FCT_SACCH_NS, STEAL_BOTH), 0x81);
        assert_eq!(lich(RFCT_RDCH, FCT_SACCH_SS, STEAL_NONE), 0xAC);
    }

    #[test]
    fn crcs_check_and_catch_errors() {
        let s = sacch(3, 1, 0x2_0304);
        assert!(sacch_ok(&s));
        let mut t = s;
        t[2] ^= 0x10;
        assert!(!sacch_ok(&t));
        let f = facch1(&call_message(MSG_VCALL, 1234, 10200));
        assert!(facch1_ok(&f));
        let mut g = f;
        g[4] ^= 1;
        assert!(!facch1_ok(&g));
    }

    #[test]
    fn call_round_trip() {
        let mut b = CallBuilder::new(1234, 10200);
        let h = b.header();
        assert_eq!(content(&h), Content::Call { msg: MSG_VCALL, src: 1234, dst: 10200, encrypted: false });
        let frames: [[u8; 7]; 4] = core::array::from_fn(|i| [0x11 * (i as u8 + 1), 1, 2, 3, 4, 5, 0x80]);
        let v = b.voice(&frames);
        assert_eq!(content(&v), Content::Voice(frames.to_vec()));
        assert!(sacch_ok(&v.frame[1..5]) && v.frame[1] >> 6 == 3);
        // The VCALL message, from the SACCHs of four voice frames.
        let mut msg = [0u8; 9];
        let mut b2 = CallBuilder::new(1234, 10200);
        for part in 0..4 {
            let v = b2.voice(&frames);
            assert_eq!(v.frame[1] >> 6, 3 - part as u8);
            put(&mut msg, part * 18, 18, get(&v.frame[1..5], 8, 18));
        }
        assert_eq!(&msg[..7], &call_message(MSG_VCALL, 1234, 10200)[..7]);
        let t = b.trailer();
        assert!(t.is_end() && matches!(content(&t), Content::Call { msg: MSG_TX_REL, .. }));
        // Halves stolen for FACCH1 carry no voice.
        let mut s = v.clone();
        s.frame[0] = lich(RFCT_RDCH, FCT_SACCH_SS, STEAL_FIRST);
        assert_eq!(content(&s), Content::Voice(frames[2..].to_vec()));
    }

    #[test]
    fn readdressed_header_keeps_valid_crcs() {
        let mut h = CallBuilder::new(1234, 10200).header();
        h.set_group_destination(65000);
        assert_eq!(content(&h), Content::Call { msg: MSG_VCALL, src: 1234, dst: 65000, encrypted: false });
        assert!(facch1_ok(&h.frame[5..19]) && facch1_ok(&h.frame[19..33]));
        assert_eq!(h.frame[5..19], h.frame[19..33]);
    }
}
