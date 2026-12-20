//! The position a radio sends in the data channel of YSF V/D voice frames.
//!
//! The data channel's frames after the callsigns and radio IDs (6 and 7 in V/D mode 2, 3 to 7 in
//! mode 1) make up one block: a byte, a two-byte type (0x22 0x62 short, 0x47 0x64 long), a byte,
//! the radio model, the position, 0x03 and an 8-bit sum of everything before. The position is
//! coded as in APRS Mic-E: six destination characters, then longitude degrees, minutes and
//! hundredths, each plus 28.

use crate::fich::{DT_VD_MODE1, DT_VD_MODE2, FI_COMMUNICATIONS};
use crate::frame::DataFrame;
use crate::voice::{csd1, dch};

const SHORT: [u8; 2] = [0x22, 0x62];
const LONG: [u8; 2] = [0x47, 0x64];
const END: u8 = 0x03;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radio {
    Handheld,
    Mobile,
    Repeater,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub radio: Radio,
    /// Degrees, north positive.
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
}

/// Collects one stream's data channel. A missing or damaged frame discards the block.
#[derive(Debug, Default)]
pub struct Decoder {
    block: Vec<u8>,
    next: Option<u8>,
}

impl Decoder {
    pub fn push(&mut self, f: &DataFrame) -> Option<Position> {
        let fich = f.has_sync().then(|| f.fich()).flatten()?;
        if fich.fi != FI_COMMUNICATIONS {
            return None;
        }
        let first = match fich.dt {
            DT_VD_MODE2 => 6,
            DT_VD_MODE1 => 3,
            _ => return None,
        };
        if fich.fn_ < first {
            self.next = None;
            return None;
        }
        if fich.fn_ == first {
            self.block.clear();
            self.next = Some(first);
        }
        if self.next != Some(fich.fn_) || fich.fn_ > fich.ft {
            self.next = None;
            return None;
        }
        let Some(data) = (if fich.dt == DT_VD_MODE2 { dch(f) } else { csd1(f) }) else {
            self.next = None;
            return None;
        };
        self.block.extend(data);
        self.next = Some(fich.fn_ + 1);
        if fich.fn_ < fich.ft {
            return None;
        }
        self.next = None;
        parse(&self.block)
    }
}

fn parse(block: &[u8]) -> Option<Position> {
    let end = block[..block.len().checked_sub(1)?].iter().rposition(|&b| b == END)?;
    let sum = block[..=end].iter().fold(0u8, |s, &b| s.wrapping_add(b));
    // The position takes bytes 5 to 13.
    if sum != block[end + 1] || end < 14 || (block[1..3] != SHORT && block[1..3] != LONG) {
        return None;
    }
    let radio = match block[4] {
        0x24 | 0x28 | 0x30 | 0x33 => Radio::Handheld,
        0x25 | 0x29 | 0x31 => Radio::Mobile,
        0x20 | 0x26 => Radio::Repeater,
        _ => Radio::Other,
    };
    // Each character is a latitude digit and a flag: '0'-'9' or 'P'-'Y'.
    let mut digits = [0u32; 6];
    let mut flags = [false; 6];
    for (i, &c) in block[5..11].iter().enumerate() {
        flags[i] = match c {
            b'0'..=b'9' => false,
            b'P'..=b'Y' => true,
            _ => return None,
        };
        digits[i] = u32::from(c & 0x0F);
    }
    let [north, plus_100, west] = [flags[3], flags[4], flags[5]];
    let lat_min = digits[2] * 10 + digits[3];
    let lat = (digits[0] * 10 + digits[1]) * 6000 + lat_min * 100 + digits[4] * 10 + digits[5];
    if lat_min > 59 || lat > 90 * 6000 {
        return None;
    }
    let field = |i: usize| u32::from(block[i]).checked_sub(28);
    let degrees = match field(11)? + if plus_100 { 100 } else { 0 } {
        d @ (10..=179) => d,
        d @ 180..=189 => d - 80,
        d @ 190..=199 => d - 190,
        _ => return None,
    };
    let minutes = match field(12)? {
        m @ 10..=59 => m,
        m @ 60..=69 => m - 60,
        _ => return None,
    };
    let hundredths = field(13).filter(|&h| h < 100)?;
    let lon = degrees * 6000 + minutes * 100 + hundredths;
    // Zero for both is a receiver without a fix.
    if lat == 0 && lon == 0 {
        return None;
    }
    let signed = |v: u32, positive: bool| f64::from(v) / if positive { 6000.0 } else { -6000.0 };
    Some(Position { radio, latitude: signed(lat, north), longitude: signed(lon, !west) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Callsign;
    use crate::voice::{set_dch, CallBuilder};

    /// 35 45.00 N, 078 38.40 W from a handheld.
    const BLOCK: [u8; 20] = block([0x30, b'3', b'5', b'4', b'U', b'0', b'P', 78 + 28, 38 + 28, 40 + 28]);

    const fn block(p: [u8; 10]) -> [u8; 20] {
        let mut b = [0u8; 20];
        (b[1], b[2], b[3]) = (SHORT[0], SHORT[1], 0x5F);
        let mut i = 0;
        while i < 10 {
            b[4 + i] = p[i];
            i += 1;
        }
        (b[14], b[15], b[16], b[17], b[18]) = (0x6C, 0x20, 0x1C, 0x20, END);
        let mut i = 0;
        while i < 19 {
            b[19] = b[19].wrapping_add(b[i]);
            i += 1;
        }
        b
    }

    fn call(block: &[u8; 20]) -> Vec<DataFrame> {
        let mut b = CallBuilder::new(Callsign::new("N0GW"), Callsign::new("N0CALL"));
        (0..16)
            .map(|n| {
                let mut f = b.voice(&[[0; 7]; 5]);
                let mut fich = f.fich().unwrap();
                (fich.fn_, fich.ft) = (n % 8, 7);
                f.radio[5..30].copy_from_slice(&fich.encode());
                match n % 8 {
                    6 => set_dch(&mut f, block[..10].try_into().unwrap()),
                    7 => set_dch(&mut f, block[10..].try_into().unwrap()),
                    _ => {}
                }
                f
            })
            .collect()
    }

    fn positions(frames: &[DataFrame]) -> Vec<Position> {
        let mut d = Decoder::default();
        frames.iter().filter_map(|f| d.push(f)).collect()
    }

    #[test]
    fn position_in_a_voice_call() {
        let frames = call(&BLOCK);
        if let Ok(path) = std::env::var("OLU_DUMP_YSF") {
            std::fs::write(path, frames.iter().flat_map(|f| f.radio).collect::<Vec<u8>>()).unwrap();
        }
        let p = positions(&frames);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].radio, Radio::Handheld);
        assert!((p[0].latitude - 35.75).abs() < 1e-9 && (p[0].longitude + 78.64).abs() < 1e-9, "{p:?}");
        // Without frame 6 of the first round, or with it damaged, only the second is whole.
        let mut lost = frames.clone();
        lost.remove(6);
        assert_eq!(positions(&lost).len(), 1);
        let mut damaged = frames;
        damaged[6].radio[30..60].fill(0x55);
        assert_eq!(positions(&damaged).len(), 1);
    }

    #[test]
    fn longitude_ranges() {
        let lon = |flag: u8, d: u8| parse(&block([0x25, b'3', b'5', b'4', b'5', flag, b'0', d, 60 + 28, 28])).map(|p| p.longitude.round() as i32);
        assert_eq!(lon(b'P', 118), Some(0));
        assert_eq!(lon(b'P', 127), Some(9));
        assert_eq!(lon(b'0', 38), Some(10));
        assert_eq!(lon(b'0', 127), Some(99));
        assert_eq!(lon(b'P', 108), Some(100));
        assert_eq!(lon(b'P', 38), Some(110));
        assert_eq!(lon(b'P', 107), Some(179));
        assert_eq!(lon(b'0', 30), None);
        assert!(parse(&block([0x25, b'3', b'5', b'4', b'5', b'0', b'0', 38, 88, 28])).unwrap().latitude < 0.0, "south");
    }

    #[test]
    fn refuses_what_is_not_a_position() {
        let mut b = BLOCK;
        b[19] ^= 1;
        assert_eq!(parse(&b), None, "sum");
        assert_eq!(parse(&block([0x30, b' ', b'5', b'4', b'U', b'0', b'P', 106, 66, 68])), None, "not a digit");
        assert_eq!(parse(&block([0x30, b'3', b'5', b'6', b'U', b'0', b'P', 106, 66, 68])), None, "65 minutes");
        for n in 0..20 {
            assert_eq!(parse(&BLOCK[..n]), None);
        }
        assert_eq!(parse(&[0; 20]), None);
    }
}
