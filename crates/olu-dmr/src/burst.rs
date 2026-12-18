//! DMR voice bursts (ETSI TS 102 361-1): the 264-bit burst carried in a DMRD payload, for building
//! a call from vocoder frames and reading one back.
//!
//! Layout: bits 0..108 and 156..264 carry the payload (three 72-bit AMBE+2 frames in voice
//! bursts; 196 BPTC-coded bits in data bursts). The 48 bits between are the sync pattern (voice
//! burst A, data bursts) or the EMB and an embedded signalling fragment (voice bursts B-F). Data
//! bursts carry their slot type (Golay (20,8)) in bits 98..108 and 156..166.

use crate::fec::{emb, get_bit, golay, qr, set_bit};
use crate::hbp::{Dmrd, DT_VOICE_HEADER, DT_VOICE_TERMINATOR, FT_DATA_SYNC, FT_VOICE, FT_VOICE_SYNC};
use crate::lc::{read_full, write_full, Lc, LcKind};

/// Base-station sourced sync patterns (48 bits).
pub const BS_VOICE_SYNC: u64 = 0x755F_D7DF_75F7;
pub const BS_DATA_SYNC: u64 = 0xDFF5_7D75_DF5D;
/// Mobile-sourced sync patterns, accepted on input.
pub const MS_VOICE_SYNC: u64 = 0x7F7D_5DD5_7DFD;
pub const MS_DATA_SYNC: u64 = 0xD5D7_F77F_D757;

/// LC start/stop of the EMB: where a burst's embedded fragment sits in the LC.
pub const LCSS_SINGLE: u8 = 0;
pub const LCSS_FIRST: u8 = 1;
pub const LCSS_LAST: u8 = 2;
pub const LCSS_CONTINUE: u8 = 3;

/// Bytes of one AMBE+2 frame as carried on the air (72 bits).
pub const AMBE_BYTES: usize = 9;

const SYNC_AT: usize = 108;

fn bits_at(b: &[u8; 33], at: usize, n: usize) -> u64 {
    (0..n).fold(0, |v, i| (v << 1) | u64::from(get_bit(b, at + i)))
}

fn put_bits(b: &mut [u8; 33], at: usize, n: usize, v: u64) {
    for i in 0..n {
        set_bit(b, at + i, v >> (n - 1 - i) & 1 != 0);
    }
}

pub fn sync(b: &[u8; 33]) -> u64 {
    bits_at(b, SYNC_AT, 48)
}

pub fn set_sync(b: &mut [u8; 33], pattern: u64) {
    put_bits(b, SYNC_AT, 48, pattern);
}

/// Slot type: colour code and data type, Golay (20,8) coded around the sync.
pub fn set_slot_type(b: &mut [u8; 33], cc: u8, data_type: u8) {
    let w = u64::from(golay::encode((cc & 0x0F) << 4 | (data_type & 0x0F)));
    put_bits(b, 98, 10, w >> 10);
    put_bits(b, 156, 10, w & 0x3FF);
}

/// (colour code, data type), if the slot type decodes.
pub fn slot_type(b: &[u8; 33]) -> Option<(u8, u8)> {
    let w = (bits_at(b, 98, 10) << 10 | bits_at(b, 156, 10)) as u32;
    golay::decode(w).map(|d| (d >> 4, d & 0x0F))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Emb {
    pub cc: u8,
    /// Privacy indicator: the voice is encrypted.
    pub pi: bool,
    pub lcss: u8,
}

pub fn set_emb(b: &mut [u8; 33], e: Emb) {
    let w = u64::from(qr::encode((e.cc & 0x0F) << 3 | u8::from(e.pi) << 2 | (e.lcss & 3)));
    put_bits(b, SYNC_AT, 8, w >> 8);
    put_bits(b, SYNC_AT + 40, 8, w & 0xFF);
}

pub fn emb(b: &[u8; 33]) -> Option<Emb> {
    let w = (bits_at(b, SYNC_AT, 8) << 8 | bits_at(b, SYNC_AT + 40, 8)) as u16;
    qr::decode(w).map(|d| Emb { cc: d >> 3, pi: d & 4 != 0, lcss: d & 3 })
}

/// The three AMBE+2 frames of a voice burst, each as 9 bytes, bits in air order (MSB first).
pub fn ambe(b: &[u8; 33]) -> [[u8; AMBE_BYTES]; 3] {
    let mut out = [[0u8; AMBE_BYTES]; 3];
    for (k, f) in out.iter_mut().enumerate() {
        for i in 0..72 {
            set_bit(f, i, get_bit(b, ambe_pos(k * 72 + i)));
        }
    }
    out
}

pub fn set_ambe(b: &mut [u8; 33], frames: &[[u8; AMBE_BYTES]; 3]) {
    for (k, f) in frames.iter().enumerate() {
        for i in 0..72 {
            set_bit(b, ambe_pos(k * 72 + i), get_bit(f, i));
        }
    }
}

/// Burst bit of the n-th of the 216 voice bits: the second frame straddles the sync field.
fn ambe_pos(n: usize) -> usize {
    if n < 108 {
        n
    } else {
        n + 48
    }
}

/// Builds the DMRD frames of one group voice call, burst by burst.
pub struct CallBuilder {
    lc: Lc,
    frags: [[bool; 32]; 4],
    cc: u8,
    slot2: bool,
    stream_id: u32,
    seq: u8,
    /// Voice bursts sent so far.
    pub voice: u32,
}

impl CallBuilder {
    pub fn new(lc: Lc, cc: u8, slot2: bool, stream_id: u32) -> CallBuilder {
        CallBuilder { lc, frags: emb::encode(&lc.0), cc, slot2, stream_id, seq: 0, voice: 0 }
    }

    fn frame(&mut self, bits: u8, payload: [u8; 33]) -> Dmrd {
        let d = Dmrd {
            seq: self.seq,
            src: self.lc.src(),
            dst: self.lc.dst(),
            peer_id: 0,
            bits: if self.slot2 { 0x80 } else { 0 } | if self.lc.flco() == 3 { 0x40 } else { 0 } | bits,
            stream_id: self.stream_id,
            payload,
            ber: None,
            rssi: None,
        };
        self.seq = self.seq.wrapping_add(1);
        d
    }

    fn data(&mut self, kind: LcKind) -> Dmrd {
        let mut p = [0u8; 33];
        write_full(&self.lc, kind, &mut p);
        let dt = if kind == LcKind::Header { DT_VOICE_HEADER } else { DT_VOICE_TERMINATOR };
        set_slot_type(&mut p, self.cc, dt);
        set_sync(&mut p, BS_DATA_SYNC);
        self.frame(FT_DATA_SYNC << 4 | dt, p)
    }

    pub fn header(&mut self) -> Dmrd {
        self.data(LcKind::Header)
    }

    /// The next voice burst (A-F in turn): A carries the sync, B-E the embedded LC, F a null
    /// embedded fragment.
    pub fn voice(&mut self, frames: &[[u8; AMBE_BYTES]; 3]) -> Dmrd {
        let n = (self.voice % 6) as u8;
        self.voice += 1;
        let mut p = [0u8; 33];
        set_ambe(&mut p, frames);
        if n == 0 {
            set_sync(&mut p, BS_VOICE_SYNC);
            return self.frame(FT_VOICE_SYNC << 4, p);
        }
        let lcss = match n {
            1 => LCSS_FIRST,
            2 | 3 => LCSS_CONTINUE,
            4 => LCSS_LAST,
            _ => LCSS_SINGLE,
        };
        set_emb(&mut p, Emb { cc: self.cc, pi: false, lcss });
        let frag = if (1..=4).contains(&n) { self.frags[(n - 1) as usize] } else { [false; 32] };
        emb::insert(&mut p, &frag);
        self.frame(FT_VOICE << 4 | n, p)
    }

    pub fn terminator(&mut self) -> Dmrd {
        self.data(LcKind::Terminator)
    }
}

/// What a received DMRD frame is, for a decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Burst {
    Header(Option<Lc>),
    Voice { frames: [[u8; AMBE_BYTES]; 3], encrypted: bool },
    Terminator,
    Other,
}

pub fn classify(d: &Dmrd) -> Burst {
    match d.frame_type() {
        FT_DATA_SYNC if d.dtype_vseq() == DT_VOICE_HEADER => Burst::Header(read_full(&d.payload, LcKind::Header)),
        FT_DATA_SYNC if d.dtype_vseq() == DT_VOICE_TERMINATOR => Burst::Terminator,
        FT_VOICE_SYNC => Burst::Voice { frames: ambe(&d.payload), encrypted: false },
        // The EMB's PI flag means privacy in bursts B-E only. In burst F it marks reverse-channel
        // signalling in the embedded field (a repeater's "cease transmission", for example), not
        // encrypted voice.
        FT_VOICE => Burst::Voice { frames: ambe(&d.payload), encrypted: (1..=4).contains(&d.dtype_vseq()) && emb(&d.payload).is_some_and(|e| e.pi) },
        _ => Burst::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lc::LC_OPT_GROUP;

    #[test]
    fn fields_round_trip_and_stay_apart() {
        let mut b = [0u8; 33];
        let frames = [[0xA5u8; 9], [0x3C; 9], [0xFF; 9]];
        set_ambe(&mut b, &frames);
        set_emb(&mut b, Emb { cc: 7, pi: true, lcss: LCSS_LAST });
        emb::insert(&mut b, &[true; 32]);
        assert_eq!(ambe(&b), frames);
        assert_eq!(emb(&b), Some(Emb { cc: 7, pi: true, lcss: LCSS_LAST }));
        let mut d = [0u8; 33];
        write_full(&Lc::new(LC_OPT_GROUP, 9, 1), LcKind::Header, &mut d);
        set_slot_type(&mut d, 1, DT_VOICE_HEADER);
        set_sync(&mut d, BS_DATA_SYNC);
        assert_eq!(slot_type(&d), Some((1, DT_VOICE_HEADER)));
        assert_eq!(sync(&d), BS_DATA_SYNC);
        assert_eq!(read_full(&d, LcKind::Header), Some(Lc::new(LC_OPT_GROUP, 9, 1)));
    }

    #[test]
    fn a_call_reads_back() {
        let lc = Lc::new(LC_OPT_GROUP, 9, 3_100_001);
        let mut c = CallBuilder::new(lc, 1, false, 0x1234);
        let mut v = vec![c.header()];
        for i in 0..12u8 {
            v.push(c.voice(&[[i; 9]; 3]));
        }
        v.push(c.terminator());
        assert_eq!(classify(&v[0]), Burst::Header(Some(lc)));
        assert!(v[0].is_voice_header() && v[13].is_terminator());
        assert_eq!(v.iter().map(|d| d.seq).collect::<Vec<_>>(), (0..14).collect::<Vec<u8>>());
        // A then B-F, twice; the embedded LC of B-E decodes to the call's LC.
        let kinds: Vec<(u8, u8)> = v[1..13].iter().map(|d| (d.frame_type(), d.dtype_vseq())).collect();
        assert_eq!(&kinds[..6], &[(1, 0), (0, 1), (0, 2), (0, 3), (0, 4), (0, 5)]);
        assert_eq!(sync(&v[1].payload), BS_VOICE_SYNC);
        let frags = [2, 3, 4, 5].map(|i| emb::extract(&v[i].payload));
        assert_eq!(emb::decode(&frags), Some(lc.0));
        assert_eq!(v[3].payload.len(), 33);
        assert_eq!(emb(&v[2].payload).map(|e| e.lcss), Some(LCSS_FIRST));
        assert_eq!(emb(&v[6].payload).map(|e| (e.lcss, e.cc, e.pi)), Some((LCSS_SINGLE, 1, false)));
        assert_eq!(classify(&v[8]), Burst::Voice { frames: [[7; 9]; 3], encrypted: false });
        assert_eq!(classify(&v[13]), Burst::Terminator);
    }

    #[test]
    fn privacy_flag_counts_in_bursts_b_to_e_only() {
        let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, 31340, 1234568), 1, true, 9);
        let v: Vec<Dmrd> = (0..6).map(|_| b.voice(&[[1; 9]; 3])).collect();
        let with_pi = |d: &Dmrd| {
            let mut d = d.clone();
            let e = emb(&d.payload).unwrap();
            set_emb(&mut d.payload, Emb { pi: true, ..e });
            d
        };
        // Burst F with PI set: reverse-channel signalling (as MMDVMHost sends), not encryption.
        assert_eq!(v[5].dtype_vseq(), 5);
        assert_eq!(classify(&with_pi(&v[5])), Burst::Voice { frames: [[1; 9]; 3], encrypted: false });
        // Bursts B-E with PI set: encrypted.
        for d in &v[1..5] {
            assert!(matches!(classify(&with_pi(d)), Burst::Voice { encrypted: true, .. }), "{}", d.dtype_vseq());
        }
    }
}
