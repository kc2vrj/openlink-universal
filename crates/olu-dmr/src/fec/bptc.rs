//! BPTC(196,96): block product turbo code for full LC, CSBK and data headers.
//! 13x15 matrix (rows Hamming(15,11,3), columns Hamming(13,9,3)), interleave index = i*181 mod 196.
//! The 196 coded bits occupy burst bits 0..98 and 166..264 around the sync/slot-type field.

use super::hamming::{decode_13_9_3, decode_15_11_3, encode_13_9_3, encode_15_11_3};
use super::{bytes_to_bits, get_bit, set_bit};

/// Positions in the de-interleaved matrix that carry the 96 information bits.
fn data_positions() -> impl Iterator<Item = usize> {
    let row0 = 4..=11;
    let rows = (1..9).flat_map(|r| (r * 15 + 1)..=(r * 15 + 11));
    row0.chain(rows)
}

/// Encode 12 information bytes into the LC region of a 33-byte burst (other bits untouched).
pub fn encode(info: &[u8; 12], burst: &mut [u8; 33]) {
    let mut bits = [false; 96];
    bytes_to_bits(info, &mut bits);
    let mut m = [false; 196];
    for (pos, &b) in data_positions().zip(bits.iter()) {
        m[pos] = b;
    }
    for r in 0..9 {
        let start = r * 15 + 1;
        encode_15_11_3(&mut m[start..start + 15]);
    }
    for c in 0..15 {
        let mut col = [false; 13];
        for (a, v) in col.iter_mut().enumerate() {
            *v = m[c + 1 + a * 15];
        }
        encode_13_9_3(&mut col);
        for (a, v) in col.iter().enumerate() {
            m[c + 1 + a * 15] = *v;
        }
    }
    let mut raw = [false; 196];
    for (a, &v) in m.iter().enumerate() {
        raw[(a * 181) % 196] = v;
    }
    for (i, &v) in raw.iter().enumerate() {
        set_bit(burst, burst_bit(i), v);
    }
}

/// Decode the LC region of a burst, correcting single-bit errors per row/column (up to 3 passes).
/// Returns the 12 information bytes and whether every row and column check passed afterwards.
pub fn decode(burst: &[u8; 33]) -> ([u8; 12], bool) {
    let mut m = [false; 196];
    for (i, v) in m.iter_mut().enumerate() {
        *v = get_bit(burst, burst_bit((i * 181) % 196));
    }
    let mut clean = false;
    for _ in 0..3 {
        let mut fixed = false;
        for c in 0..15 {
            let mut col = [false; 13];
            for (a, v) in col.iter_mut().enumerate() {
                *v = m[c + 1 + a * 15];
            }
            if decode_13_9_3(&mut col) {
                fixed = true;
                for (a, v) in col.iter().enumerate() {
                    m[c + 1 + a * 15] = *v;
                }
            }
        }
        for r in 0..9 {
            let start = r * 15 + 1;
            if decode_15_11_3(&mut m[start..start + 15]) {
                fixed = true;
            }
        }
        if !fixed {
            clean = true;
            break;
        }
    }
    let mut bits = [false; 96];
    for (b, pos) in bits.iter_mut().zip(data_positions()) {
        *b = m[pos];
    }
    let mut out = [0u8; 12];
    super::bits_to_bytes(&bits, &mut out);
    (out, clean)
}

/// Map coded bit index (0..196) to burst bit index (0..264).
fn burst_bit(i: usize) -> usize {
    if i < 98 {
        i
    } else {
        i + 68
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleave_is_a_permutation() {
        let mut seen = [false; 196];
        for a in 0..196 {
            seen[(a * 181) % 196] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn data_positions_count() {
        assert_eq!(data_positions().count(), 96);
    }

    #[test]
    fn round_trip_and_leaves_sync_alone() {
        let info = [0x00, 0x00, 0x00, 0x00, 0x0C, 0x1C, 0x00, 0xA3, 0xE7, 0x12, 0x34, 0x56];
        let mut burst = [0u8; 33];
        // Pretend sync/slot-type bits are set: they must survive encoding.
        for i in 98..166 {
            set_bit(&mut burst, i, i % 3 == 0);
        }
        let before = burst;
        encode(&info, &mut burst);
        for i in 98..166 {
            assert_eq!(get_bit(&burst, i), get_bit(&before, i));
        }
        let (out, clean) = decode(&burst);
        assert!(clean);
        assert_eq!(out, info);
    }

    #[test]
    fn corrects_scattered_single_errors() {
        let info = [0x5A; 12];
        let mut burst = [0u8; 33];
        encode(&info, &mut burst);
        for &i in &[3usize, 50, 97, 170, 230, 263] {
            let v = get_bit(&burst, i);
            set_bit(&mut burst, i, !v);
        }
        let (out, _) = decode(&burst);
        assert_eq!(out, info);
    }
}
