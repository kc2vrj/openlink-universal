//! Quadratic residue (16,7,6): the code that protects the EMB field of voice bursts B-F (colour
//! code, privacy indicator, LC start/stop) (ETSI TS 102 361-1 B.3.2). Linear and systematic:
//! 9 parity bits, one generator row per data bit. Minimum distance 6 (2 errors corrected).

/// Parity (9 bits) of each data bit, most significant data bit first.
const ROWS: [u16; 7] = [0x04F, 0x11E, 0x1B7, 0x1E2, 0x1C9, 0x0E5, 0x073];

pub fn parity(data: u8) -> u16 {
    ROWS.iter().enumerate().filter(|(i, _)| data & (0x40 >> i) != 0).fold(0, |p, (_, r)| p ^ r)
}

/// The 16-bit codeword: 7 data bits on top, parity below.
pub fn encode(data: u8) -> u16 {
    (u16::from(data & 0x7F) << 9) | parity(data & 0x7F)
}

/// The data of the nearest codeword, if it is at most 2 bits away.
pub fn decode(word: u16) -> Option<u8> {
    let (d, dist) = (0..=127u8).map(|d| (d, (encode(d) ^ word).count_ones())).min_by_key(|&(_, n)| n)?;
    (dist <= 2).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_distance_is_6() {
        assert_eq!((1..=127u8).map(|d| encode(d).count_ones()).min(), Some(6));
    }

    #[test]
    fn corrects_two_errors_detects_three() {
        for d in 0..=127u8 {
            assert_eq!(decode(encode(d) ^ 0x8001), Some(d));
            // Three errors are never silently "corrected" back to the sent value.
            assert_ne!(decode(encode(d) ^ 0x8401), Some(d));
        }
    }
}
