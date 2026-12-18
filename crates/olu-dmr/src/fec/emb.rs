//! Embedded LC carried in voice bursts B-E: 72 LC bits + 5-bit checksum, Hamming(16,11,4) rows,
//! column parity, read out column-wise as four 32-bit fragments (burst bits 116..148).

use super::hamming::{check_16_11_4, encode_16_11_4};
use super::{bytes_to_bits, get_bit, set_bit};

const CS_POS: [usize; 5] = [42, 58, 74, 90, 106]; // checksum bit 4 .. bit 0
const DATA_RANGES: [(usize, usize); 7] = [(0, 11), (16, 27), (32, 42), (48, 58), (64, 74), (80, 90), (96, 106)];

/// Build the four 32-bit fragments (index 0 = burst B) for a 9-byte LC.
pub fn encode(lc: &[u8; 9]) -> [[bool; 32]; 4] {
    let mut lcbits = [false; 72];
    bytes_to_bits(lc, &mut lcbits);
    let cs = (lc.iter().map(|&b| u16::from(b)).sum::<u16>() % 31) as u8;

    let mut d = [false; 128];
    for (k, &pos) in CS_POS.iter().enumerate() {
        d[pos] = cs & (0x10 >> k) != 0;
    }
    let mut b = 0;
    for &(s, e) in &DATA_RANGES {
        for v in d.iter_mut().take(e).skip(s) {
            *v = lcbits[b];
            b += 1;
        }
    }
    for row in 0..7 {
        encode_16_11_4(&mut d[row * 16..row * 16 + 16]);
    }
    for c in 0..16 {
        d[112 + c] = (0..7).fold(false, |acc, r| acc ^ d[r * 16 + c]);
    }

    let mut raw = [false; 128];
    let mut idx = 0usize;
    for v in raw.iter_mut() {
        *v = d[idx];
        idx += 16;
        if idx > 127 {
            idx -= 127;
        }
    }
    let mut frags = [[false; 32]; 4];
    for (n, f) in frags.iter_mut().enumerate() {
        f.copy_from_slice(&raw[n * 32..n * 32 + 32]);
    }
    frags
}

/// Write fragment `n` (0 = burst B .. 3 = burst E) into a burst.
pub fn insert(burst: &mut [u8; 33], frag: &[bool; 32]) {
    for (i, &v) in frag.iter().enumerate() {
        set_bit(burst, 116 + i, v);
    }
}

/// Read the 32-bit embedded fragment of a burst.
pub fn extract(burst: &[u8; 33]) -> [bool; 32] {
    let mut f = [false; 32];
    for (i, v) in f.iter_mut().enumerate() {
        *v = get_bit(burst, 116 + i);
    }
    f
}

/// Reassemble four fragments into the 9-byte LC; None if any Hamming row, column parity or
/// the checksum fails (no correction is attempted).
pub fn decode(frags: &[[bool; 32]; 4]) -> Option<[u8; 9]> {
    let mut raw = [false; 128];
    for (n, f) in frags.iter().enumerate() {
        raw[n * 32..n * 32 + 32].copy_from_slice(f);
    }
    let mut d = [false; 128];
    let mut idx = 0usize;
    for &v in raw.iter() {
        d[idx] = v;
        idx += 16;
        if idx > 127 {
            idx -= 127;
        }
    }
    for row in 0..7 {
        if !check_16_11_4(&d[row * 16..row * 16 + 16]) {
            return None;
        }
    }
    for c in 0..16 {
        if d[112 + c] != (0..7).fold(false, |acc, r| acc ^ d[r * 16 + c]) {
            return None;
        }
    }
    let mut lcbits = [false; 72];
    let mut b = 0;
    for &(s, e) in &DATA_RANGES {
        for &v in &d[s..e] {
            lcbits[b] = v;
            b += 1;
        }
    }
    let mut lc = [0u8; 9];
    super::bits_to_bytes(&lcbits, &mut lc);
    let cs = CS_POS.iter().enumerate().fold(0u8, |acc, (k, &p)| acc | ((d[p] as u8) << (4 - k)));
    let want = (lc.iter().map(|&b| u16::from(b)).sum::<u16>() % 31) as u8;
    (cs == want).then_some(lc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_ranges_hold_72_bits() {
        assert_eq!(DATA_RANGES.iter().map(|(s, e)| e - s).sum::<usize>(), 72);
    }

    #[test]
    fn column_readout_is_a_permutation() {
        let mut seen = [false; 128];
        let mut idx = 0usize;
        for _ in 0..128 {
            assert!(!seen[idx]);
            seen[idx] = true;
            idx += 16;
            if idx > 127 {
                idx -= 127;
            }
        }
    }

    #[test]
    fn round_trip_through_bursts() {
        let lc = [0x00, 0x00, 0x00, 0x00, 0x0C, 0x1C, 0x00, 0xA3, 0xE7];
        let frags = encode(&lc);
        let mut got = [[false; 32]; 4];
        for (n, f) in frags.iter().enumerate() {
            let mut burst = [0xFFu8; 33];
            insert(&mut burst, f);
            // EMB bits either side stay untouched.
            assert_eq!(burst[14] & 0xF0, 0xF0);
            assert_eq!(burst[18] & 0x0F, 0x0F);
            got[n] = extract(&burst);
        }
        assert_eq!(decode(&got), Some(lc));
    }

    #[test]
    fn detects_corruption() {
        let lc = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        let mut frags = encode(&lc);
        frags[2][7] = !frags[2][7];
        assert_eq!(decode(&frags), None);
    }
}
