//! FICH encode and decode must match an independent implementation byte for byte.

use olu_ysf::Fich;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn fich_matches_reference_encoder() {
    let text = include_str!("fixtures/fich_reference_vectors.txt");
    let mut n = 0;
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let raw: [u8; 4] = hex(cols[0]).try_into().unwrap();
        let encoded = hex(cols[1]);
        let f = Fich::from_raw(raw);
        assert_eq!(f.to_raw(), raw, "raw round trip {}", cols[0]);
        assert_eq!(f.encode().to_vec(), encoded, "encode {}", cols[0]);
        assert_eq!(Fich::decode(&encoded), Some(f), "decode {}", cols[0]);
        // Decoding still works with three scattered bit errors.
        let mut bad = encoded.clone();
        for &(byte, bit) in &[(1usize, 0x80u8), (12, 0x04), (23, 0x10)] {
            bad[byte] ^= bit;
        }
        assert_eq!(Fich::decode(&bad), Some(f), "corrected decode {}", cols[0]);
        n += 1;
    }
    assert_eq!(n, 64);
}
