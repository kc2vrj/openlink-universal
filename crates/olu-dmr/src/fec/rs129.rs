//! Reed-Solomon (12,9) over GF(2^8), primitive polynomial x^8+x^4+x^3+x^2+1 (0x11D),
//! generator g(x) = (x+a)(x+a^2)(x+a^3) = x^3 + 14x^2 + 56x + 64. Used for full LC.

const PRIM: u16 = 0x11D;
const POLY: [u8; 3] = [64, 56, 14];

fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p: u8 = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80 != 0;
        a <<= 1;
        if hi {
            a ^= (PRIM & 0xFF) as u8;
        }
        b >>= 1;
    }
    p
}

/// The three parity bytes for 9 message bytes, in transmission order (highest degree first).
pub fn parity(msg: &[u8; 9]) -> [u8; 3] {
    let mut p = [0u8; 3];
    for &m in msg {
        let fb = m ^ p[2];
        p[2] = p[1] ^ gmul(POLY[2], fb);
        p[1] = p[0] ^ gmul(POLY[1], fb);
        p[0] = gmul(POLY[0], fb);
    }
    [p[2], p[1], p[0]]
}

/// Evaluates the 12-byte codeword at a, a^2, a^3. All zero means a valid codeword.
pub fn syndromes(cw: &[u8; 12]) -> [u8; 3] {
    let mut out = [0u8; 3];
    let mut root = 1u8;
    for s in out.iter_mut() {
        root = gmul(root, 2);
        *s = cw.iter().fold(0u8, |acc, &c| gmul(acc, root) ^ c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_matches_roots() {
        // g(x) must vanish at a, a^2, a^3.
        for r in [2u8, 4, 8] {
            let v = [1u8, 14, 56, 64].iter().fold(0u8, |acc, &c| gmul(acc, r) ^ c);
            assert_eq!(v, 0, "root {r}");
        }
    }

    #[test]
    fn codewords_have_zero_syndromes() {
        let msgs: [[u8; 9]; 4] = [
            [0; 9],
            [0x00, 0x00, 0x00, 0x00, 0x0C, 0x1C, 0x00, 0xA3, 0xE7],
            [0x03, 0x00, 0x00, 0x00, 0x00, 0x09, 0x2F, 0x9F, 0x01],
            [0xFF; 9],
        ];
        for m in msgs {
            let p = parity(&m);
            let mut cw = [0u8; 12];
            cw[..9].copy_from_slice(&m);
            cw[9..].copy_from_slice(&p);
            assert_eq!(syndromes(&cw), [0, 0, 0], "{m:02x?}");
            cw[4] ^= 0x10;
            assert_ne!(syndromes(&cw), [0, 0, 0]);
        }
    }
}
