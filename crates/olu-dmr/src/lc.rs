//! DMR Link Control: build, decode and rewrite the LC carried in voice header, terminator and
//! embedded (bursts B-E) positions. Used when the router changes a stream's TG or source.

use crate::fec::{bptc, emb, rs129};
use olu_core::{be24, put_be24};

pub const HEADER_MASK: [u8; 3] = [0x96, 0x96, 0x96];
pub const TERMINATOR_MASK: [u8; 3] = [0x99, 0x99, 0x99];
/// Default "service options" for group voice LC.
pub const LC_OPT_GROUP: [u8; 3] = [0x00, 0x00, 0x20];

/// 9-byte LC: FLCO/feature-set/service-options (3), destination (3), source (3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lc(pub [u8; 9]);

impl Lc {
    pub fn new(opts: [u8; 3], dst: u32, src: u32) -> Lc {
        let mut b = [0u8; 9];
        b[..3].copy_from_slice(&opts);
        put_be24(&mut b[3..6], dst);
        put_be24(&mut b[6..9], src);
        Lc(b)
    }
    pub fn opts(&self) -> [u8; 3] {
        [self.0[0], self.0[1], self.0[2]]
    }
    pub fn dst(&self) -> u32 {
        be24(&self.0[3..6])
    }
    pub fn src(&self) -> u32 {
        be24(&self.0[6..9])
    }
    /// FLCO (6 bits): 0 = group voice, 3 = unit-to-unit voice.
    pub fn flco(&self) -> u8 {
        self.0[0] & 0x3F
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LcKind {
    Header,
    Terminator,
}

fn mask(kind: LcKind) -> [u8; 3] {
    match kind {
        LcKind::Header => HEADER_MASK,
        LcKind::Terminator => TERMINATOR_MASK,
    }
}

/// Write a full LC (BPTC-coded, RS(12,9)-protected) into a voice header/terminator burst.
pub fn write_full(lc: &Lc, kind: LcKind, burst: &mut [u8; 33]) {
    let p = rs129::parity(&lc.0);
    let m = mask(kind);
    let mut info = [0u8; 12];
    info[..9].copy_from_slice(&lc.0);
    for i in 0..3 {
        info[9 + i] = p[i] ^ m[i];
    }
    bptc::encode(&info, burst);
}

/// Read and verify a full LC from a voice header/terminator burst.
pub fn read_full(burst: &[u8; 33], kind: LcKind) -> Option<Lc> {
    let (info, _) = bptc::decode(burst);
    let m = mask(kind);
    let mut cw = [0u8; 12];
    cw[..9].copy_from_slice(&info[..9]);
    for i in 0..3 {
        cw[9 + i] = info[9 + i] ^ m[i];
    }
    if rs129::syndromes(&cw) != [0, 0, 0] {
        return None;
    }
    let mut lc = [0u8; 9];
    lc.copy_from_slice(&info[..9]);
    Some(Lc(lc))
}

/// Precomputed LC for one outgoing stream, applied burst by burst.
#[derive(Debug, Clone)]
pub struct LcRewriter {
    pub lc: Lc,
    emb: [[bool; 32]; 4],
}

impl LcRewriter {
    pub fn new(lc: Lc) -> LcRewriter {
        LcRewriter { lc, emb: emb::encode(&lc.0) }
    }

    /// Rewrite the LC inside a burst according to HBP frame type / dtype-vseq.
    /// Voice header and terminator get a new full LC; voice bursts B-E (vseq 1..4) get the
    /// matching embedded fragment. Other bursts are untouched.
    pub fn apply(&self, frame_type: u8, dtype_vseq: u8, burst: &mut [u8; 33]) {
        match (frame_type, dtype_vseq) {
            (crate::hbp::FT_DATA_SYNC, crate::hbp::DT_VOICE_HEADER) => write_full(&self.lc, LcKind::Header, burst),
            (crate::hbp::FT_DATA_SYNC, crate::hbp::DT_VOICE_TERMINATOR) => write_full(&self.lc, LcKind::Terminator, burst),
            (crate::hbp::FT_VOICE, n @ 1..=4) => emb::insert(burst, &self.emb[(n - 1) as usize]),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_lc_round_trip_both_kinds() {
        let lc = Lc::new(LC_OPT_GROUP, 3100, 3_120_101);
        for kind in [LcKind::Header, LcKind::Terminator] {
            let mut b = [0u8; 33];
            write_full(&lc, kind, &mut b);
            assert_eq!(read_full(&b, kind), Some(lc));
        }
    }

    #[test]
    fn wrong_mask_is_rejected() {
        let lc = Lc::new(LC_OPT_GROUP, 91, 1234567);
        let mut b = [0u8; 33];
        write_full(&lc, LcKind::Header, &mut b);
        assert_eq!(read_full(&b, LcKind::Terminator), None);
    }

    #[test]
    fn accessors() {
        let lc = Lc::new([0x03, 0, 0], 0x123456, 0xABCDEF);
        assert_eq!((lc.flco(), lc.dst(), lc.src()), (3, 0x123456, 0xABCDEF));
    }

    #[test]
    fn rewriter_changes_embedded_lc() {
        let rw = LcRewriter::new(Lc::new(LC_OPT_GROUP, 9, 1));
        let mut frags = [[false; 32]; 4];
        for n in 1..=4u8 {
            let mut b = [0u8; 33];
            rw.apply(crate::hbp::FT_VOICE, n, &mut b);
            frags[(n - 1) as usize] = emb::extract(&b);
        }
        assert_eq!(emb::decode(&frags), Some(rw.lc.0));
    }
}
