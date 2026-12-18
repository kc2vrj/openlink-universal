//! AMBE+2 half-rate frames without decoding to audio: the 49 parameter bits (a: 12, b: 12,
//! c: 25, MSB first; the `ambe2` profile, as NXDN and YSF V/D mode 2 carry them) and the 72-bit
//! DMR frame with FEC (the `ambe2-dmr` profile).
//!
//! In the 72-bit frame, a is a Golay(24,12) codeword, b a Golay(23,12) codeword scrambled with a
//! sequence seeded by a's 12 data bits, and c is sent as is; the 72 bits a|b|c are interleaved
//! 18 x 4 (bit k at position 4 * (k % 18) + k / 18).

/// Golay(23,12) generator x^11+x^10+x^6+x^5+x^4+x^2+1.
const G: u32 = 0xC75;

fn parity23(data: u32) -> u32 {
    let mut r = (data & 0xFFF) << 11;
    for bit in (11..23).rev() {
        if r & (1 << bit) != 0 {
            r ^= G << (bit - 11);
        }
    }
    r & 0x7FF
}

pub(crate) fn encode23(data: u32) -> u32 {
    (data & 0xFFF) << 11 | parity23(data)
}

/// The 12 data bits of a Golay(23,12) codeword and the number of bits corrected (up to 3; a
/// word with more errors decodes to some other codeword).
pub(crate) fn decode23(code: u32) -> (u32, u32) {
    let syn = |c: u32| parity23(c >> 11) ^ (c & 0x7FF);
    let s = syn(code);
    if s == 0 {
        return (code >> 11, 0);
    }
    for w in 1..=3u32 {
        let mut found = None;
        for_patterns(w, &mut |e| {
            if found.is_none() && syn(e) == s {
                found = Some(e);
            }
        });
        if let Some(e) = found {
            return ((code ^ e) >> 11, w);
        }
    }
    (code >> 11, 4)
}

fn for_patterns(w: u32, f: &mut dyn FnMut(u32)) {
    for a in 0..23 {
        if w == 1 {
            f(1 << a);
            continue;
        }
        for b in a + 1..23 {
            if w == 2 {
                f(1 << a | 1 << b);
                continue;
            }
            for c in b + 1..23 {
                f(1 << a | 1 << b | 1 << c);
            }
        }
    }
}

/// The 23-bit scrambling mask for b: p(0) = 16 * a, p(n) = (173 p(n-1) + 13849) mod 65536, and
/// bit n-1 (from the top) is the top bit of p(n), n = 1..23.
fn scramble_mask(a: u32) -> u32 {
    let mut p = 16 * (a & 0xFFF);
    let mut m = 0;
    for _ in 0..23 {
        p = (173 * p + 13849) & 0xFFFF;
        m = m << 1 | p >> 15;
    }
    m
}

fn bit(b: &[u8], i: usize) -> bool {
    b[i / 8] & (0x80 >> (i % 8)) != 0
}

fn set_bit(b: &mut [u8], i: usize, v: bool) {
    if v {
        b[i / 8] |= 0x80 >> (i % 8);
    } else {
        b[i / 8] &= !(0x80 >> (i % 8));
    }
}

fn position(k: usize) -> usize {
    4 * (k % 18) + k / 18
}

fn get(b: &[u8], at: usize, n: usize, pos: impl Fn(usize) -> usize) -> u32 {
    (0..n).fold(0, |v, i| v << 1 | u32::from(bit(b, pos(at + i))))
}

fn put(b: &mut [u8], at: usize, n: usize, v: u32, pos: impl Fn(usize) -> usize) {
    for i in 0..n {
        set_bit(b, pos(at + i), v >> (n - 1 - i) & 1 != 0);
    }
}

/// A 72-bit DMR frame to its 49 parameter bits, and the number of bits the Golay codes corrected.
pub fn dmr_to_params(f: &[u8; 9]) -> ([u8; 7], u32) {
    let a24 = get(f, 0, 24, position);
    let b23 = get(f, 24, 23, position);
    let c = get(f, 47, 25, position);
    let (a, ea) = decode23(a24 >> 1);
    let (b, eb) = decode23(b23 ^ scramble_mask(a));
    let mut p = [0u8; 7];
    let id = |i| i;
    put(&mut p, 0, 12, a, id);
    put(&mut p, 12, 12, b, id);
    put(&mut p, 24, 25, c, id);
    (p, ea + eb)
}

/// 49 parameter bits to a 72-bit DMR frame.
pub fn params_to_dmr(p: &[u8; 7]) -> [u8; 9] {
    let id = |i| i;
    let (a, b, c) = (get(p, 0, 12, id), get(p, 12, 12, id), get(p, 24, 25, id));
    let a23 = encode23(a);
    let a24 = a23 << 1 | (a23.count_ones() & 1);
    let mut f = [0u8; 9];
    put(&mut f, 0, 24, a24, position);
    put(&mut f, 24, 23, encode23(b) ^ scramble_mask(a), position);
    put(&mut f, 47, 25, c, position);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleave_is_a_permutation() {
        let mut v: Vec<usize> = (0..72).map(position).collect();
        v.sort();
        assert_eq!(v, (0..72).collect::<Vec<_>>());
    }

    #[test]
    fn round_trip_and_correction() {
        let p = [0xA5, 0x3C, 0x0F, 0xF0, 0x81, 0x7E, 0x80];
        let f = params_to_dmr(&p);
        assert_eq!(dmr_to_params(&f), (p, 0));
        // Three errors in a and two in b are corrected; c is not protected.
        let mut g = f;
        for k in [0, 5, 20, 30, 40] {
            let n = position(k);
            g[n / 8] ^= 0x80 >> (n % 8);
        }
        assert_eq!(dmr_to_params(&g), (p, 5));
    }

    /// Codewords and scrambling masks for a few values of a; all 4096 were compared with an
    /// independent encoder's tables when this was written.
    #[test]
    fn known_codewords() {
        let g24 = |a| {
            let g = encode23(a);
            g << 1 | (g.count_ones() & 1)
        };
        assert_eq!((g24(0), scramble_mask(0)), (0, 2188835));
        assert_eq!((g24(1), encode23(1), scramble_mask(1)), (6379, 3189, 846719));
    }

    /// With OLU_TCD_LIB: the provider's 49-bit frames have their unused bits clear, and its
    /// 72-bit frames are the same speech with the DMR FEC added.
    #[test]
    fn provider_frames() {
        let Ok(lib) = std::env::var("OLU_TCD_LIB") else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        use crate::{Profile, Provider};
        let t = crate::tcd::Tcd::load(&lib).unwrap();
        let mut e72 = t.encoder(Profile::Ambe2Dmr).unwrap();
        let mut e49 = t.encoder(Profile::Ambe2).unwrap();
        let mut ones = 0;
        for n in 0..200 {
            let pcm: Vec<i16> = (0..160).map(|i| (((n * 160 + i) as f64 * 0.07).sin() * 3000.0 * (1.0 + (n as f64 * 0.3).sin())) as i16).collect();
            let f: [u8; 9] = e72.encode(&pcm).unwrap().try_into().unwrap();
            let p: [u8; 7] = e49.encode(&pcm).unwrap().try_into().unwrap();
            assert_eq!(p[6] & 0x7F, 0, "frame {n}");
            ones += usize::from(bit(&p, 48));
            assert_eq!(dmr_to_params(&f), (p, 0), "frame {n}");
        }
        assert!(ones > 0, "bit 48 never set: the frames are probably silence");
    }
}
