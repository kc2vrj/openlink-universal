//! G.711 mu-law and A-law (ITU-T G.711), and conversions between 160-sample frames.

const ULAW_BIAS: i32 = 0x84;
const ULAW_CLIP: i32 = 32635;

pub fn ulaw_encode(sample: i16) -> u8 {
    let mut s = i32::from(sample);
    let sign = if s < 0 { 0x80 } else { 0 };
    if s < 0 {
        s = -s;
    }
    s = s.min(ULAW_CLIP) + ULAW_BIAS;
    let mut exp = 7;
    let mut mask = 0x4000;
    while exp > 0 && s & mask == 0 {
        exp -= 1;
        mask >>= 1;
    }
    let mantissa = (s >> (exp + 3)) & 0x0F;
    !((sign | (exp << 4) | mantissa) as u8)
}

pub fn ulaw_decode(u: u8) -> i16 {
    let u = !u;
    let exp = (u >> 4) & 0x07;
    let mantissa = i32::from(u & 0x0F);
    let s = (((mantissa << 3) + ULAW_BIAS) << exp) - ULAW_BIAS;
    (if u & 0x80 != 0 { -s } else { s }) as i16
}

pub fn alaw_encode(sample: i16) -> u8 {
    let (mut s, mask) = if sample >= 0 { (i32::from(sample), 0xD5u8) } else { (-i32::from(sample) - 1, 0x55u8) };
    s >>= 3;
    const SEG_END: [i32; 8] = [0x1F, 0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF];
    let Some(seg) = SEG_END.iter().position(|&e| s <= e) else {
        return 0x7F ^ mask;
    };
    let mantissa = if seg < 2 { (s >> 1) & 0x0F } else { (s >> seg) & 0x0F };
    (((seg as i32) << 4) | mantissa) as u8 ^ mask
}

pub fn alaw_decode(a: u8) -> i16 {
    let a = a ^ 0x55;
    let mut t = i32::from(a & 0x0F) << 4;
    let seg = (a & 0x70) >> 4;
    t = match seg {
        0 => t + 8,
        1 => t + 0x108,
        _ => (t + 0x108) << (seg - 1),
    };
    (if a & 0x80 != 0 { t } else { -t }) as i16
}

/// Little-endian 16-bit PCM bytes to mu-law.
pub fn pcm_to_ulaw(pcm: &[u8]) -> Vec<u8> {
    pcm.chunks_exact(2).map(|c| ulaw_encode(i16::from_le_bytes([c[0], c[1]]))).collect()
}
pub fn ulaw_to_pcm(u: &[u8]) -> Vec<u8> {
    u.iter().flat_map(|&b| ulaw_decode(b).to_le_bytes()).collect()
}
pub fn pcm_to_alaw(pcm: &[u8]) -> Vec<u8> {
    pcm.chunks_exact(2).map(|c| alaw_encode(i16::from_le_bytes([c[0], c[1]]))).collect()
}
pub fn alaw_to_pcm(a: &[u8]) -> Vec<u8> {
    a.iter().flat_map(|&b| alaw_decode(b).to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_codes() {
        assert_eq!(ulaw_encode(0), 0xFF);
        assert_eq!(ulaw_decode(0xFF), 0);
        assert_eq!(ulaw_decode(0x7F), 0);
        assert_eq!(ulaw_decode(0x00), -32124);
        assert_eq!(ulaw_decode(0x80), 32124);
        assert_eq!(ulaw_encode(32767), 0x80);
        assert_eq!(ulaw_encode(-32768), 0x00);
        assert_eq!(alaw_encode(0), 0xD5);
        assert_eq!(alaw_decode(0xD5), 8);
        assert_eq!(alaw_decode(0x55), -8);
        assert_eq!(alaw_decode(0xAA), 32256);
        assert_eq!(alaw_decode(0x2A), -32256);
    }

    #[test]
    fn every_code_round_trips() {
        for c in 0..=255u8 {
            if c != 0x7F {
                assert_eq!(ulaw_encode(ulaw_decode(c)), c, "ulaw {c:#x}");
            }
            assert_eq!(alaw_encode(alaw_decode(c)), c, "alaw {c:#x}");
        }
    }

    #[test]
    fn quantisation_error_is_small() {
        for s in (-32768i32..32768).step_by(7) {
            let s = s as i16;
            let (u, a) = (i32::from(ulaw_decode(ulaw_encode(s))), i32::from(alaw_decode(alaw_encode(s))));
            // Half a quantisation step: steps are at most 1/16 of the value, and 16 near zero.
            let tol = i32::from(s).abs() / 32 + 16;
            assert!((u - i32::from(s)).abs() <= tol || i32::from(s).abs() > 32635, "ulaw {s} -> {u}");
            assert!((a - i32::from(s)).abs() <= tol, "alaw {s} -> {a}");
        }
    }
}
