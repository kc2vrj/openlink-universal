//! Byte-exact comparison of OLU's LC FEC against reference vectors from an independent encoder.

use olu_dmr::fec::emb;
use olu_dmr::lc::{read_full, write_full, Lc, LcKind};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn full_and_embedded_lc_match_reference() {
    let text = include_str!("fixtures/lc_reference_vectors.txt");
    let mut n = 0;
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let lc = Lc(unhex(f[0]).try_into().unwrap());
        for (kind, want) in [(LcKind::Header, f[1]), (LcKind::Terminator, f[2])] {
            let mut b = [0u8; 33];
            write_full(&lc, kind, &mut b);
            assert_eq!(b.to_vec(), unhex(want), "{kind:?} for LC {}", f[0]);
            let theirs: [u8; 33] = unhex(want).try_into().unwrap();
            assert_eq!(read_full(&theirs, kind), Some(lc), "OLU decodes reference {kind:?}");
        }
        let frags = emb::encode(&lc.0);
        let mut decoded = [[false; 32]; 4];
        for i in 0..4 {
            let mut b = [0u8; 33];
            emb::insert(&mut b, &frags[i]);
            assert_eq!(b[14..19].to_vec(), unhex(f[3 + i]), "embedded fragment {} for LC {}", i + 1, f[0]);
            let mut theirs = [0u8; 33];
            theirs[14..19].copy_from_slice(&unhex(f[3 + i]));
            decoded[i] = emb::extract(&theirs);
        }
        assert_eq!(emb::decode(&decoded), Some(lc.0));
        n += 1;
    }
    assert_eq!(n, 5);
}
