//! The FEC of a full-rate IMBE frame as radios send it (7200 bit/s: 88 voice bits in 144), used by
//! YSF Voice FR. The 88 bits (the `imbe` profile, MSB first) are u0-u3 (12 bits each), u4-u6 (11
//! each) and u7 (7). u0-u3 become Golay(23,12) codewords, u4-u6 Hamming(15,11) codewords and u7
//! is sent as is: c0 c1 c2 c3 c4 c5 c6 c7, 144 bits. Bits 23-136 (c1-c6) are then scrambled with
//! the sequence p(0) = 16 u0, p(n) = (173 p(n-1) + 13849) mod 65536, bit n-1 = top bit of p(n).
//! The interleave belongs to the mode that carries the frame.

use crate::ambe2::{decode23, encode23};

pub const BITS: usize = 144;
pub const IMBE_BYTES: usize = 11;

/// Data bits of each Hamming(15,11) parity check (parity bit 11 + k for check k).
const HAMMING: [[usize; 7]; 4] = [[0, 1, 2, 3, 4, 5, 6], [0, 1, 2, 3, 7, 8, 9], [0, 1, 4, 5, 7, 8, 10], [0, 2, 4, 6, 7, 9, 10]];

fn hamming_parity(d: &[bool]) -> [bool; 4] {
    HAMMING.map(|c| c.iter().fold(false, |p, &i| p ^ d[i]))
}

/// Corrects one error in a 15-bit word; returns the bits flipped (0 or 1).
fn hamming_correct(w: &mut [bool]) -> u32 {
    let p = hamming_parity(w);
    let syn: Vec<bool> = (0..4).map(|k| p[k] ^ w[11 + k]).collect();
    if !syn.iter().any(|&s| s) {
        return 0;
    }
    let column = |j: usize| -> Vec<bool> { (0..4).map(|k| if j < 11 { HAMMING[k].contains(&j) } else { j == 11 + k }).collect() };
    match (0..15).find(|&j| column(j) == syn) {
        Some(j) => {
            w[j] = !w[j];
            1
        }
        None => 0,
    }
}

fn scramble(c: &mut [bool; BITS], u0: u32) {
    let mut p = 16 * u0;
    for b in &mut c[23..137] {
        p = (173 * p + 13849) & 0xFFFF;
        *b ^= p >> 15 != 0;
    }
}

fn get(b: &[u8], at: usize, n: usize) -> u32 {
    (at..at + n).fold(0, |v, i| v << 1 | u32::from(b[i / 8] >> (7 - i % 8) & 1))
}

/// Lengths of u0..u7 and where each codeword starts in the 144 bits.
const U: [(usize, usize); 8] = [(12, 0), (12, 23), (12, 46), (12, 69), (11, 92), (11, 107), (11, 122), (7, 137)];

/// 88 voice bits to the 144 coded bits, before interleaving.
pub fn encode(u: &[u8; IMBE_BYTES]) -> [bool; BITS] {
    let mut c = [false; BITS];
    let mut at = 0;
    for (k, &(len, pos)) in U.iter().enumerate() {
        let v = get(u, at, len);
        at += len;
        let (word, n) = if k < 4 { (encode23(v), 23) } else { (v, len) };
        for i in 0..n {
            c[pos + i] = word >> (n - 1 - i) & 1 != 0;
        }
        if (4..7).contains(&k) {
            let p = hamming_parity(&c[pos..pos + 11]);
            c[pos + 11..pos + 15].copy_from_slice(&p);
        }
    }
    scramble(&mut c, get(u, 0, 12));
    c
}

/// 144 coded bits (de-interleaved) to the 88 voice bits, and the number of bits corrected.
pub fn decode(coded: &[bool; BITS]) -> ([u8; IMBE_BYTES], u32) {
    let mut c = *coded;
    let word = |c: &[bool], pos: usize, n: usize| (pos..pos + n).fold(0u32, |v, i| v << 1 | u32::from(c[i]));
    let (u0, mut errors) = decode23(word(&c, 0, 23));
    scramble(&mut c, u0);
    let mut u = [0u8; IMBE_BYTES];
    let mut at = 0;
    for (k, &(len, pos)) in U.iter().enumerate() {
        let v = match k {
            0 => u0,
            1..=3 => {
                let (v, e) = decode23(word(&c, pos, 23));
                errors += e;
                v
            }
            4..=6 => {
                errors += hamming_correct(&mut c[pos..pos + 15]);
                word(&c, pos, 11)
            }
            _ => word(&c, pos, 7),
        };
        for i in 0..len {
            if v >> (len - 1 - i) & 1 != 0 {
                u[(at + i) / 8] |= 0x80 >> ((at + i) % 8);
            }
        }
        at += len;
    }
    (u, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_correction() {
        let u = [0xA5, 0x3C, 0x0F, 0xF0, 0x81, 0x7E, 0x55, 0x12, 0xC3, 0x99, 0xE0];
        let c = encode(&u);
        assert_eq!(decode(&c), (u, 0));
        // Three errors in c0, one in c2, one in c5: all corrected; the scrambling follows c0.
        let mut d = c;
        for i in [1, 9, 20, 50, 110] {
            d[i] = !d[i];
        }
        assert_eq!(decode(&d), (u, 5));
        // c7 is not protected.
        let mut d = c;
        d[140] = !d[140];
        assert_ne!(decode(&d).0, u);
    }

    #[test]
    fn hamming_corrects_every_single_error() {
        let mut w = [false; 15];
        w[..11].copy_from_slice(&[true, false, true, true, false, false, true, false, true, true, false]);
        let p = hamming_parity(&w);
        w[11..].copy_from_slice(&p);
        for j in 0..15 {
            let mut e = w;
            e[j] = !e[j];
            assert_eq!(hamming_correct(&mut e), 1);
            assert_eq!(e, w);
        }
    }
}
