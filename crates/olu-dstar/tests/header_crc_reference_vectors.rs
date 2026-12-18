//! The header CRC must match an independent implementation.

use olu_dstar::header::{crc, Header};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn header_crc_matches_reference() {
    let mut n = 0;
    for line in include_str!("fixtures/header_crc_reference_vectors.txt").lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        let (body, want) = line.split_once(' ').unwrap();
        let body = hex(body);
        let want = hex(want);
        assert_eq!(crc(&body).to_vec(), want, "{line}");
        let full = [body.clone(), want.clone()].concat();
        let h = Header::parse(&full).unwrap();
        assert!(h.crc_ok());
        assert_eq!(h.encode().to_vec(), full);
        n += 1;
    }
    assert_eq!(n, 40);
}
