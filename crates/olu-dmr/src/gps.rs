//! The position a radio sends in the embedded signalling of a voice call: the GPS Info link
//! control of ETSI TS 102 361-2 (FLCO 8). It takes the place of the voice link control in bursts
//! B to E of some superframes.

use crate::burst::emb as read_emb;
use crate::fec::emb;
use crate::hbp::{Dmrd, FT_VOICE};
use crate::lc::Lc;

const FLCO_GPS: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    /// Degrees, north positive.
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
}

impl Position {
    /// Reserved (4 bits), position error (3), longitude (25), latitude (24), after the FLCO and
    /// feature set ID.
    pub fn from_lc(lc: &Lc) -> Option<Position> {
        let b = &lc.0;
        // A protected or another maker's link control is not this one.
        if b[0] & 0x80 != 0 || lc.flco() != FLCO_GPS || b[1] != 0 {
            return None;
        }
        // 4 to 6: the position is off by more than 2 km. 7: the error is not known.
        if (4..=6).contains(&(b[2] >> 1 & 7)) {
            return None;
        }
        let lon = i32::from_be_bytes([b[2], b[3], b[4], b[5]]) << 7 >> 7;
        let lat = i32::from_be_bytes([b[6], b[7], b[8], 0]) >> 8;
        // Zero for both is a receiver without a fix.
        (lat != 0 || lon != 0).then(|| Position { latitude: f64::from(lat) * 180.0 / f64::from(1 << 24), longitude: f64::from(lon) * 360.0 / f64::from(1 << 25) })
    }
}

/// Collects the embedded link control of one stream. A missing burst discards it.
#[derive(Debug, Default)]
pub struct Decoder {
    frags: [[bool; 32]; 4],
    have: u8,
}

impl Decoder {
    pub fn push(&mut self, d: &Dmrd) -> Option<Position> {
        let n = d.dtype_vseq();
        if d.frame_type() != FT_VOICE || !(1..=4).contains(&n) || (n != 1 && self.have != n - 1) || read_emb(&d.payload).is_some_and(|e| e.pi) {
            self.have = 0;
            return None;
        }
        self.frags[usize::from(n - 1)] = emb::extract(&d.payload);
        self.have = n;
        if n < 4 {
            return None;
        }
        Position::from_lc(&Lc(emb::decode(&self.frags)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::burst::CallBuilder;
    use crate::lc::LC_OPT_GROUP;

    /// 35.75 N, 78.64 W, within 20 m.
    const GPS: Lc = Lc([0x08, 0x00, 0x03, 0x90, 0x28, 0x0D, 0x32, 0xD8, 0x2E]);

    fn bursts(lc: Lc) -> Vec<Dmrd> {
        let mut b = CallBuilder::new(lc, 1, false, 7);
        (0..6).map(|_| b.voice(&[[0; 9]; 3])).collect()
    }

    #[test]
    fn position_between_voice_link_controls() {
        let voice = bursts(Lc::new(LC_OPT_GROUP, 9, 3_120_001));
        let gps = bursts(GPS);
        let run = |frames: &[&Dmrd]| {
            let mut d = Decoder::default();
            frames.iter().filter_map(|f| d.push(f)).collect::<Vec<_>>()
        };
        let all: Vec<&Dmrd> = voice.iter().chain(&gps).chain(&voice).collect();
        let p = run(&all);
        assert_eq!(p.len(), 1);
        assert!((p[0].latitude - 35.75).abs() < 2e-5 && (p[0].longitude + 78.64).abs() < 2e-5, "{p:?}");
        for lost in 7..=10 {
            let mut some = all.clone();
            some.remove(lost);
            assert!(run(&some).is_empty(), "without burst {lost}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_usable_position() {
        let with = |i: usize, v: u8| {
            let mut lc = GPS;
            lc.0[i] = v;
            Position::from_lc(&lc)
        };
        assert!(Position::from_lc(&GPS).is_some());
        assert_eq!(with(0, 0x00), None, "a voice link control");
        assert_eq!(with(0, 0x88), None, "protected");
        assert_eq!(with(1, 0x10), None, "another feature set");
        assert_eq!(with(2, 0x0D), None, "off by over 200 km");
        assert!(with(2, 0x0F).is_some(), "error not known");
        assert_eq!(Position::from_lc(&Lc([0x08, 0, 0, 0, 0, 0, 0, 0, 0])), None, "no fix");
        let edge = Position::from_lc(&Lc([0x08, 0, 0x01, 0, 0, 0, 0x80, 0, 0])).unwrap();
        assert_eq!((edge.latitude, edge.longitude), (-90.0, -180.0));
    }
}
