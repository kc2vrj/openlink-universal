//! FICH (Frame Information Channel Header): 32 information bits protected by CRC-16/CCITT,
//! Golay(24,12), a rate-1/2 K=5 convolutional code and a 20x10 interleaver, carried in the 25
//! bytes after the 5-byte frame sync.

use crate::fec::{conv_encode, crc_ccitt, golay24_decode, golay24_encode, viterbi_decode};

pub const FICH_LEN: usize = 25;

/// Frame indicator.
pub const FI_HEADER: u8 = 0;
pub const FI_COMMUNICATIONS: u8 = 1;
pub const FI_TERMINATOR: u8 = 2;
pub const FI_TEST: u8 = 3;

/// Data type.
pub const DT_VD_MODE1: u8 = 0;
pub const DT_DATA_FR: u8 = 1;
pub const DT_VD_MODE2: u8 = 2;
pub const DT_VOICE_FR: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct Fich {
    /// Frame indicator (2 bits).
    pub fi: u8,
    /// Callsign information (2 bits).
    pub cs: u8,
    /// Call mode (2 bits).
    pub cm: u8,
    /// Block number (2 bits).
    pub bn: u8,
    /// Block total (2 bits).
    pub bt: u8,
    /// Frame number (3 bits).
    pub fn_: u8,
    /// Frame total (3 bits).
    pub ft: u8,
    /// Message route (3 bits).
    pub mr: u8,
    pub voip: bool,
    pub dev: bool,
    /// Data type (2 bits).
    pub dt: u8,
    /// Digital group ID (7 bits).
    pub dgid: u8,
    /// Byte 2 bit 7 and byte 3 bit 7, kept so a FICH round-trips bit for bit.
    pub spare: [bool; 2],
}

fn bit(bytes: &[u8], n: usize) -> u8 {
    (bytes[n / 8] >> (7 - n % 8)) & 1
}

fn set_bit(bytes: &mut [u8], n: usize, v: u8) {
    if v & 1 != 0 {
        bytes[n / 8] |= 0x80 >> (n % 8);
    } else {
        bytes[n / 8] &= !(0x80 >> (n % 8));
    }
}

/// Position of the i-th pair of coded bits in the 200-bit FICH field.
fn interleave(i: usize) -> usize {
    (i % 5) * 40 + (i / 5) * 2
}

impl Fich {
    pub fn to_raw(&self) -> [u8; 4] {
        [
            (self.fi & 3) << 6 | (self.cs & 3) << 4 | (self.cm & 3) << 2 | (self.bn & 3),
            (self.bt & 3) << 6 | (self.fn_ & 7) << 3 | (self.ft & 7),
            u8::from(self.spare[0]) << 7 | u8::from(self.dev) << 6 | (self.mr & 7) << 3 | u8::from(self.voip) << 2 | (self.dt & 3),
            u8::from(self.spare[1]) << 7 | (self.dgid & 0x7F),
        ]
    }

    pub fn from_raw(r: [u8; 4]) -> Fich {
        Fich {
            fi: r[0] >> 6,
            cs: (r[0] >> 4) & 3,
            cm: (r[0] >> 2) & 3,
            bn: r[0] & 3,
            bt: r[1] >> 6,
            fn_: (r[1] >> 3) & 7,
            ft: r[1] & 7,
            dev: r[2] & 0x40 != 0,
            mr: (r[2] >> 3) & 7,
            voip: r[2] & 0x04 != 0,
            dt: r[2] & 3,
            dgid: r[3] & 0x7F,
            spare: [r[2] & 0x80 != 0, r[3] & 0x80 != 0],
        }
    }

    pub fn encode(&self) -> [u8; FICH_LEN] {
        let raw = self.to_raw();
        let crc = crc_ccitt(&raw).to_be_bytes();
        let b = [raw[0], raw[1], raw[2], raw[3], crc[0], crc[1]];
        let words = [
            (u32::from(b[0]) << 4) | (u32::from(b[1]) >> 4),
            ((u32::from(b[1]) & 0xF) << 8) | u32::from(b[2]),
            (u32::from(b[3]) << 4) | (u32::from(b[4]) >> 4),
            ((u32::from(b[4]) & 0xF) << 8) | u32::from(b[5]),
        ];
        let mut bits = Vec::with_capacity(100);
        for w in words {
            let c = golay24_encode(w);
            bits.extend((0..24).rev().map(|k| ((c >> k) & 1) as u8));
        }
        bits.extend([0u8; 4]);
        let coded = conv_encode(&bits);
        let mut out = [0u8; FICH_LEN];
        for i in 0..100 {
            let n = interleave(i);
            set_bit(&mut out, n, coded[2 * i]);
            set_bit(&mut out, n + 1, coded[2 * i + 1]);
        }
        out
    }

    /// Decode a FICH field (the 25 bytes after the sync). `None` if the CRC does not match after
    /// error correction.
    pub fn decode(field: &[u8]) -> Option<Fich> {
        if field.len() < FICH_LEN {
            return None;
        }
        let mut pairs = Vec::with_capacity(200);
        for i in 0..100 {
            let n = interleave(i);
            pairs.push(bit(field, n));
            pairs.push(bit(field, n + 1));
        }
        let bits = viterbi_decode(&pairs);
        let word = |k: usize| bits[k * 24..k * 24 + 24].iter().fold(0u32, |a, &b| (a << 1) | u32::from(b));
        let d: Vec<u32> = (0..4).map(|k| golay24_decode(word(k))).collect();
        let b = [
            (d[0] >> 4) as u8,
            (((d[0] & 0xF) << 4) | (d[1] >> 8)) as u8,
            d[1] as u8,
            (d[2] >> 4) as u8,
            (((d[2] & 0xF) << 4) | (d[3] >> 8)) as u8,
            d[3] as u8,
        ];
        (crc_ccitt(&b[..4]).to_be_bytes() == [b[4], b[5]]).then(|| Fich::from_raw([b[0], b[1], b[2], b[3]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_correction() {
        let f = Fich { fi: FI_COMMUNICATIONS, fn_: 3, ft: 6, mr: 1, dt: DT_VD_MODE2, dgid: 42, ..Default::default() };
        let mut e = f.encode();
        assert_eq!(Fich::decode(&e), Some(f));
        e[3] ^= 0x10;
        e[17] ^= 0x01;
        assert_eq!(Fich::decode(&e), Some(f), "two bit errors corrected");
        assert_eq!(Fich::decode(&[0x55; 25]).filter(|x| *x == f), None);
    }
}
