//! Hostile-input smoke test: a million pseudo-random datagrams (seeded, reproducible) through every
//! parser and state machine. Must never panic. A cargo-fuzz target will replace this in Phase 6.

use olu_dmr::hbp::Packet;
use olu_dmr::master::{Master, MasterConfig};
use olu_dmr::openbridge::{OpenBridge, OpenBridgeConfig};
use olu_dmr::peer::{PeerClient, PeerClientConfig};
use olu_dmr::{fec, lc, PeerConfig};
use std::time::Instant;

struct XorShift(u64);
impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn random_datagrams_never_panic() {
    let from = "127.0.0.1:9".parse().unwrap();
    let now = Instant::now();
    let mut m = Master::new(MasterConfig { passphrase: b"p".to_vec(), ..Default::default() });
    let mut p = PeerClient::new(PeerClientConfig {
        radio_id: 1,
        master: from,
        passphrase: b"p".to_vec(),
        config: PeerConfig::default(),
        options: None,
        loose: true,
        max_missed: 3,
        acls: vec![],
    });
    let ob = OpenBridge::new(OpenBridgeConfig { network_id: 1, passphrase: b"k".to_vec(), target: from, both_slots: true, acls: vec![] });
    let tags: [&[u8]; 14] = [b"DMRD", b"RPTL", b"RPTK", b"RPTC", b"RPTCL", b"RPTPING", b"RPTO", b"RPTACK", b"MSTNAK", b"MSTPONG", b"MSTCL", b"RPTSBKN", b"DMRA", b""];
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let mut buf = Vec::with_capacity(400);
    for i in 0..1_000_000u32 {
        buf.clear();
        buf.extend_from_slice(tags[(rng.next() % tags.len() as u64) as usize]);
        let len = (rng.next() % 340) as usize;
        while buf.len() < len {
            buf.extend_from_slice(&rng.next().to_le_bytes());
        }
        buf.truncate(len.max(buf.len().min(len)));
        let _ = Packet::parse(&buf);
        let _ = m.handle(&buf, from, now);
        let _ = p.handle(&buf, from, now);
        let _ = ob.receive(&buf, from);
        if i % 64 == 0 && buf.len() >= 33 {
            let mut burst = [0u8; 33];
            burst.copy_from_slice(&buf[..33]);
            let _ = lc::read_full(&burst, lc::LcKind::Header);
            let _ = fec::emb::decode(&[fec::emb::extract(&burst); 4]);
        }
    }
}
