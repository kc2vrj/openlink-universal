//! Hamming codes used by BPTC(196,96) and the embedded LC.

/// Hamming(15,11,3) as used in BPTC rows: sets d[11..15] from d[0..11].
pub fn encode_15_11_3(d: &mut [bool]) {
    d[11] = d[0] ^ d[1] ^ d[2] ^ d[3] ^ d[5] ^ d[7] ^ d[8];
    d[12] = d[1] ^ d[2] ^ d[3] ^ d[4] ^ d[6] ^ d[8] ^ d[9];
    d[13] = d[2] ^ d[3] ^ d[4] ^ d[5] ^ d[7] ^ d[9] ^ d[10];
    d[14] = d[0] ^ d[1] ^ d[2] ^ d[4] ^ d[6] ^ d[7] ^ d[10];
}

/// Corrects a single-bit error in a Hamming(15,11,3) word. Returns true if a bit was changed.
pub fn decode_15_11_3(d: &mut [bool]) -> bool {
    let c0 = d[0] ^ d[1] ^ d[2] ^ d[3] ^ d[5] ^ d[7] ^ d[8];
    let c1 = d[1] ^ d[2] ^ d[3] ^ d[4] ^ d[6] ^ d[8] ^ d[9];
    let c2 = d[2] ^ d[3] ^ d[4] ^ d[5] ^ d[7] ^ d[9] ^ d[10];
    let c3 = d[0] ^ d[1] ^ d[2] ^ d[4] ^ d[6] ^ d[7] ^ d[10];
    let s = (c0 != d[11]) as u8 | ((c1 != d[12]) as u8) << 1 | ((c2 != d[13]) as u8) << 2 | ((c3 != d[14]) as u8) << 3;
    let pos = match s {
        0x01 => 11,
        0x02 => 12,
        0x04 => 13,
        0x08 => 14,
        0x09 => 0,
        0x0B => 1,
        0x0F => 2,
        0x07 => 3,
        0x0E => 4,
        0x05 => 5,
        0x0A => 6,
        0x0D => 7,
        0x03 => 8,
        0x06 => 9,
        0x0C => 10,
        _ => return false,
    };
    d[pos] = !d[pos];
    true
}

/// Hamming(13,9,3) as used in BPTC columns: sets d[9..13] from d[0..9].
pub fn encode_13_9_3(d: &mut [bool]) {
    d[9] = d[0] ^ d[1] ^ d[3] ^ d[5] ^ d[6];
    d[10] = d[0] ^ d[1] ^ d[2] ^ d[4] ^ d[6] ^ d[7];
    d[11] = d[0] ^ d[1] ^ d[2] ^ d[3] ^ d[5] ^ d[7] ^ d[8];
    d[12] = d[0] ^ d[2] ^ d[4] ^ d[5] ^ d[8];
}

/// Corrects a single-bit error in a Hamming(13,9,3) word. Returns true if a bit was changed.
pub fn decode_13_9_3(d: &mut [bool]) -> bool {
    let mut e = [false; 13];
    e.copy_from_slice(&d[..13]);
    encode_13_9_3(&mut e);
    let s = (e[9] != d[9]) as u8 | ((e[10] != d[10]) as u8) << 1 | ((e[11] != d[11]) as u8) << 2 | ((e[12] != d[12]) as u8) << 3;
    if s == 0 {
        return false;
    }
    // Find the single bit whose flip yields this syndrome.
    for pos in 0..13 {
        let mut t = [false; 13];
        t.copy_from_slice(&d[..13]);
        t[pos] = !t[pos];
        let mut u = t;
        encode_13_9_3(&mut u);
        if u[9..13] == t[9..13] {
            d[pos] = !d[pos];
            return true;
        }
    }
    false
}

/// Hamming(16,11,4) as used in the embedded LC: sets d[11..16] from d[0..11].
pub fn encode_16_11_4(d: &mut [bool]) {
    d[11] = d[0] ^ d[1] ^ d[2] ^ d[3] ^ d[5] ^ d[7] ^ d[8];
    d[12] = d[1] ^ d[2] ^ d[3] ^ d[4] ^ d[6] ^ d[8] ^ d[9];
    d[13] = d[2] ^ d[3] ^ d[4] ^ d[5] ^ d[7] ^ d[9] ^ d[10];
    d[14] = d[0] ^ d[1] ^ d[2] ^ d[4] ^ d[6] ^ d[7] ^ d[10];
    d[15] = d[0] ^ d[2] ^ d[5] ^ d[6] ^ d[8] ^ d[9] ^ d[10];
}

/// True if a Hamming(16,11,4) word has a zero syndrome.
pub fn check_16_11_4(d: &[bool]) -> bool {
    let mut e = [false; 16];
    e.copy_from_slice(&d[..16]);
    encode_16_11_4(&mut e);
    e[11..16] == d[11..16]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(v: u32, n: usize) -> Vec<bool> {
        (0..n).map(|i| v & (1 << (n - 1 - i)) != 0).collect()
    }

    #[test]
    fn h15_corrects_every_single_bit_error() {
        for v in 0..(1u32 << 11) {
            let mut w = word(v, 11);
            w.resize(15, false);
            encode_15_11_3(&mut w);
            let good = w.clone();
            assert!(!decode_15_11_3(&mut w.clone()));
            for p in 0..15 {
                let mut e = good.clone();
                e[p] = !e[p];
                assert!(decode_15_11_3(&mut e), "v={v} p={p}");
                assert_eq!(e, good);
            }
        }
    }

    #[test]
    fn h13_corrects_every_single_bit_error() {
        for v in 0..(1u32 << 9) {
            let mut w = word(v, 9);
            w.resize(13, false);
            encode_13_9_3(&mut w);
            let good = w.clone();
            for p in 0..13 {
                let mut e = good.clone();
                e[p] = !e[p];
                assert!(decode_13_9_3(&mut e), "v={v} p={p}");
                assert_eq!(e, good);
            }
        }
    }

    #[test]
    fn h16_detects_single_errors() {
        for v in 0..(1u32 << 11) {
            let mut w = word(v, 11);
            w.resize(16, false);
            encode_16_11_4(&mut w);
            assert!(check_16_11_4(&w));
            for p in 0..16 {
                let mut e = w.clone();
                e[p] = !e[p];
                assert!(!check_16_11_4(&e));
            }
        }
    }
}
