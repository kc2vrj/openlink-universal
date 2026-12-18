//! FEC used by the YSF FICH: CRC-16/CCITT, Golay(24,12), and the rate-1/2 K=5 convolutional
//! code with a hard-decision Viterbi decoder.

use std::sync::OnceLock;

/// CRC-16/CCITT, polynomial 0x1021, initial value 0, output inverted, MSB first.
pub fn crc_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    !crc
}

/// Golay(23,12) generator x^11+x^10+x^6+x^5+x^4+x^2+1.
const GOLAY_G: u32 = 0xC75;

fn golay23_parity(data: u32) -> u32 {
    let mut r = (data & 0xFFF) << 11;
    for bit in (11..23).rev() {
        if r & (1 << bit) != 0 {
            r ^= GOLAY_G << (bit - 11);
        }
    }
    r & 0x7FF
}

/// Extended Golay(24,12) codeword: data in bits 23..12, Golay(23,12) parity in bits 11..1,
/// overall even parity in bit 0.
pub fn golay24_encode(data: u32) -> u32 {
    let c23 = ((data & 0xFFF) << 11) | golay23_parity(data);
    (c23 << 1) | (c23.count_ones() & 1)
}

/// Syndrome → error pattern for every pattern of weight ≤ 3 (the code is perfect: 2048 entries).
fn syndrome_table() -> &'static [u32; 2048] {
    static T: OnceLock<Box<[u32; 2048]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0u32; 2048]);
        let syn = |e: u32| golay23_parity(e >> 11) ^ (e & 0x7FF);
        for a in 0..23 {
            t[syn(1 << a) as usize] = 1 << a;
            for b in (a + 1)..23 {
                t[syn((1 << a) | (1 << b)) as usize] = (1 << a) | (1 << b);
                for c in (b + 1)..23 {
                    let e = (1 << a) | (1 << b) | (1 << c);
                    t[syn(e) as usize] = e;
                }
            }
        }
        t
    })
}

/// Decode a 24-bit codeword to its 12 data bits, correcting up to 3 errors in the first 23 bits.
pub fn golay24_decode(code: u32) -> u32 {
    let c23 = (code >> 1) & 0x7F_FFFF;
    let syn = golay23_parity(c23 >> 11) ^ (c23 & 0x7FF);
    (c23 ^ syndrome_table()[syn as usize]) >> 11
}

/// Rate-1/2 convolutional encoder, K=5, G1 = 1+D^3+D^4, G2 = 1+D+D^2+D^4. Returns 2 bits per
/// input bit, G1 first.
pub fn conv_encode(bits: &[u8]) -> Vec<u8> {
    let mut sr: u8 = 0; // bit0 = D1 .. bit3 = D4
    let mut out = Vec::with_capacity(bits.len() * 2);
    for &d in bits {
        let d = d & 1;
        let (d1, d2, d3, d4) = (sr & 1, (sr >> 1) & 1, (sr >> 2) & 1, (sr >> 3) & 1);
        out.push(d ^ d3 ^ d4);
        out.push(d ^ d1 ^ d2 ^ d4);
        sr = ((sr << 1) | d) & 0xF;
    }
    out
}

/// Hard-decision Viterbi decoder for [`conv_encode`]. `pairs` holds 2 bits per input bit.
pub fn viterbi_decode(pairs: &[u8]) -> Vec<u8> {
    let n = pairs.len() / 2;
    let mut metric = [u32::MAX / 2; 16];
    metric[0] = 0;
    let mut history: Vec<[u8; 16]> = Vec::with_capacity(n);
    for i in 0..n {
        let (s0, s1) = (pairs[2 * i] & 1, pairs[2 * i + 1] & 1);
        let mut next = [u32::MAX / 2; 16];
        let mut from = [0u8; 16];
        for (state, &m) in metric.iter().enumerate() {
            let st = state as u8;
            let (d1, d2, d3, d4) = (st & 1, (st >> 1) & 1, (st >> 2) & 1, (st >> 3) & 1);
            for d in 0..2u8 {
                let g1 = d ^ d3 ^ d4;
                let g2 = d ^ d1 ^ d2 ^ d4;
                let cost = m + u32::from(g1 ^ s0) + u32::from(g2 ^ s1);
                let ns = (((st << 1) | d) & 0xF) as usize;
                if cost < next[ns] {
                    next[ns] = cost;
                    from[ns] = st;
                }
            }
        }
        metric = next;
        history.push(from);
    }
    let mut state = metric.iter().enumerate().min_by_key(|(_, &m)| m).map(|(s, _)| s as u8).unwrap_or(0);
    let mut out = vec![0u8; n];
    for i in (0..n).rev() {
        out[i] = state & 1;
        state = history[i][state as usize];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_ccitt_matches_known_values() {
        // CRC-16/GENIBUS (poly 0x1021, init 0xFFFF, xorout 0xFFFF) is a different variant; this one
        // is init 0, xorout 0xFFFF: check value for "123456789" is !0x31C3.
        assert_eq!(crc_ccitt(b"123456789"), !0x31C3);
    }

    #[test]
    fn golay_codewords_and_correction() {
        assert_eq!(golay24_encode(1), 0x0018EB);
        assert_eq!(golay24_encode(0), 0);
        for data in (0..4096).step_by(37) {
            let c = golay24_encode(data);
            assert_eq!(golay24_decode(c), data);
            for (a, b, cc) in [(1, 5, 9), (23, 0, 12), (2, 3, 4)] {
                assert_eq!(golay24_decode(c ^ (1 << a) ^ (1 << b) ^ (1 << cc)), data, "3 errors");
            }
        }
    }

    #[test]
    fn viterbi_round_trip_with_errors() {
        let bits: Vec<u8> = (0..100u32).map(|i| ((i * 7 + 3) % 5 == 0) as u8).chain([0, 0, 0, 0]).collect();
        let mut enc = conv_encode(&bits);
        assert_eq!(viterbi_decode(&enc), bits);
        enc[10] ^= 1;
        enc[77] ^= 1;
        enc[150] ^= 1;
        assert_eq!(viterbi_decode(&enc), bits);
    }
}
