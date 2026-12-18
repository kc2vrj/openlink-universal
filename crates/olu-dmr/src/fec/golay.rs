//! Golay (20,8): the code that protects the slot type (colour code and data type) of data bursts
//! (ETSI TS 102 361-1 B.3.1). Linear and systematic: the 12 parity bits are the XOR of one
//! generator row per set data bit. Minimum distance 8, so up to 3 bit errors are corrected.

/// Parity (12 bits) of each data bit, most significant data bit first.
const ROWS: [u16; 8] = [0x3DA, 0xD99, 0x6CD, 0x367, 0xDC6, 0xA97, 0x93E, 0x8EB];

/// Parity of an 8-bit value.
pub fn parity(data: u8) -> u16 {
    ROWS.iter().enumerate().filter(|(i, _)| data & (0x80 >> i) != 0).fold(0, |p, (_, r)| p ^ r)
}

/// The 20-bit codeword: data in the top 8 bits, parity below.
pub fn encode(data: u8) -> u32 {
    (u32::from(data) << 12) | u32::from(parity(data))
}

/// The data of the nearest codeword, if it is at most 3 bits away.
pub fn decode(word: u32) -> Option<u8> {
    let (d, dist) = (0..=255u8).map(|d| (d, (encode(d) ^ (word & 0xF_FFFF)).count_ones())).min_by_key(|&(_, n)| n)?;
    (dist <= 3).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_distance_is_8() {
        let min = (1..=255u8).map(|d| encode(d).count_ones()).min();
        assert_eq!(min, Some(8));
    }

    #[test]
    fn corrects_three_errors() {
        for d in [0x00u8, 0x11, 0x16, 0x1A, 0xA5, 0xFF] {
            let w = encode(d) ^ 0b1000_0000_0100_0000_0001;
            assert_eq!(decode(w), Some(d));
            // Four errors are never "corrected" back to the sent value.
            assert_ne!(decode(w ^ 0x8), Some(d));
        }
    }
}
