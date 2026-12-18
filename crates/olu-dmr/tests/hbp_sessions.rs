//! Simulator tests: master, peer and OpenBridge state machines wired together in memory.

use olu_core::{Acl, Slot};
use olu_dmr::hbp::{Dmrd, Packet, PeerConfig};
use olu_dmr::master::{Master, MasterConfig, PeerState};
use olu_dmr::openbridge::{OpenBridge, OpenBridgeConfig};
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::{AclSet, DropReason, Event, Output};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const MASTER: &str = "127.0.0.1:62031";

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn master(pass: &str) -> Master {
    let mut salts = 0x1000u32;
    Master::with_salt_source(
        MasterConfig { passphrase: pass.into(), ..Default::default() },
        Box::new(move || {
            salts += 1;
            salts
        }),
    )
}

fn peer(id: u32, pass: &str, options: Option<&str>) -> PeerClient {
    PeerClient::new(PeerClientConfig {
        radio_id: id,
        master: addr(MASTER),
        passphrase: pass.into(),
        config: PeerConfig { callsign: format!("N0CALL{}", id % 10), ..Default::default() },
        options: options.map(String::from),
        loose: false,
        max_missed: 3,
        acls: vec![],
    })
}

/// Pump packets between one peer (at `paddr`) and the master until quiet.
fn pump(m: &mut Master, p: &mut PeerClient, paddr: SocketAddr, first: Vec<Output>, now: Instant) -> (Vec<Output>, Vec<Output>) {
    let mut to_master: Vec<Vec<u8>> = first.into_iter().filter_map(|o| if let Output::Send(_, b) = o { Some(b) } else { None }).collect();
    let (mut m_other, mut p_other) = (vec![], vec![]);
    for _ in 0..20 {
        if to_master.is_empty() {
            break;
        }
        let mut to_peer = vec![];
        for b in to_master.drain(..) {
            for o in m.handle(&b, paddr, now) {
                match o {
                    Output::Send(a, b) if a == paddr => to_peer.push(b),
                    other => m_other.push(other),
                }
            }
        }
        for b in to_peer {
            for o in p.handle(&b, addr(MASTER), now) {
                match o {
                    Output::Send(_, b) => to_master.push(b),
                    other => p_other.push(other),
                }
            }
        }
    }
    (m_other, p_other)
}

fn voice(peer_id: u32, src: u32, dst: u32, stream: u32, bits: u8) -> Dmrd {
    Dmrd { seq: 0, src, dst, peer_id, bits, stream_id: stream, payload: [0x11; 33], ber: None, rssi: None }
}

#[test]
fn peer_logs_into_master_and_exchanges_traffic() {
    let now = Instant::now();
    let mut m = master("s3cr37");
    let (pa, pb) = (addr("127.0.0.1:50001"), addr("127.0.0.1:50002"));
    let mut a = peer(3_120_001, "s3cr37", None);
    let mut b = peer(3_120_002, "s3cr37", Some("TS2=3100"));

    let first = a.tick(now);
    let (mev, pev) = pump(&mut m, &mut a, pa, first, now);
    assert_eq!(a.state(), UplinkState::Connected);
    assert!(mev.contains(&Output::Event(Event::PeerConnected { peer_id: 3_120_001, callsign: "N0CALL1".into() })));
    assert!(pev.contains(&Output::Event(Event::UplinkConnected)));

    let first = b.tick(now);
    pump(&mut m, &mut b, pb, first, now);
    assert_eq!(b.state(), UplinkState::Connected);
    assert_eq!(m.connected_peer_ids(), vec![3_120_001, 3_120_002]);
    assert_eq!(m.peers().find(|p| p.peer_id == 3_120_002).unwrap().options.as_deref(), Some("TS2=3100"));

    // A voice header from A is repeated to B (with B's peer ID) and handed to the router.
    let d = voice(0, 3_120_101, 3100, 77, 0x80 | 0x21);
    let sent = a.send_dmrd(&d);
    let Output::Send(_, bytes) = &sent[0] else { panic!() };
    let out = m.handle(bytes, pa, now);
    let mut saw_repeat = false;
    let mut saw_router = false;
    for o in out {
        match o {
            Output::Send(to, bytes) => {
                assert_eq!(to, pb);
                let f = Dmrd::parse(&bytes).unwrap();
                assert_eq!((f.peer_id, f.dst, f.slot()), (3_120_002, 3100, Slot::Two));
                saw_repeat = true;
                // B accepts it from the master.
                assert!(matches!(b_handle(&mut b, &b_bytes(&f), now)[..], [Output::Received(_)]));
            }
            Output::Received(f) => {
                assert_eq!(f.peer_id, 3_120_001);
                saw_router = true;
            }
            o => panic!("{o:?}"),
        }
    }
    assert!(saw_repeat && saw_router);
}

fn b_bytes(f: &Dmrd) -> Vec<u8> {
    f.encode(true)
}
fn b_handle(p: &mut PeerClient, b: &[u8], now: Instant) -> Vec<Output> {
    p.handle(b, addr(MASTER), now)
}

#[test]
fn wrong_passphrase_is_rejected() {
    let now = Instant::now();
    let mut m = master("right");
    let mut p = peer(1234, "wrong", None);
    let first = p.tick(now);
    let (mev, _) = pump(&mut m, &mut p, addr("127.0.0.1:50003"), first, now);
    assert_ne!(p.state(), UplinkState::Connected);
    assert!(mev.iter().any(|o| matches!(o, Output::Event(Event::LoginRejected { reason, .. }) if reason == "bad passphrase")));
    assert!(m.connected_peer_ids().is_empty());
}

#[test]
fn registration_acl_and_max_peers() {
    let now = Instant::now();
    let mut m = Master::new(MasterConfig {
        passphrase: b"x".to_vec(),
        max_peers: 1,
        reg_acls: vec![Acl::parse("DENY:666", u32::MAX).unwrap()],
        ..Default::default()
    });
    let out = m.handle(&Packet::Login { peer_id: 666 }.encode(), addr("127.0.0.1:1"), now);
    assert!(matches!(&out[0], Output::Send(_, b) if Packet::parse(b) == Ok(Packet::Nak { peer_id: 666 })));
    // A login still answering its challenge does not use up max_peers; a logged-in peer does.
    let salt = salt_of(&m.handle(&Packet::Login { peer_id: 1 }.encode(), addr("127.0.0.1:2"), now)).unwrap();
    let out = m.handle(&Packet::Login { peer_id: 2 }.encode(), addr("127.0.0.1:3"), now);
    assert!(salt_of(&out).is_some(), "{out:?}");
    m.handle(&Packet::Key { peer_id: 1, hash: olu_dmr::hbp::login_hash(salt, b"x") }.encode(), addr("127.0.0.1:2"), now);
    let out = m.handle(&Packet::Login { peer_id: 3 }.encode(), addr("127.0.0.1:4"), now);
    assert!(matches!(&out[1], Output::Event(Event::LoginRejected { reason, .. }) if reason == "max peers reached"));
}

#[test]
fn traffic_from_wrong_address_or_unregistered_peer_is_ignored() {
    let now = Instant::now();
    let mut m = master("p");
    let mut p = peer(42, "p", None);
    let pa = addr("127.0.0.1:50010");
    let first = p.tick(now);
    pump(&mut m, &mut p, pa, first, now);
    let f = voice(42, 1, 9, 5, 0x21).encode(true);
    assert!(m.handle(&f, addr("127.0.0.1:59999"), now).is_empty(), "spoofed source address");
    let g = voice(43, 1, 9, 5, 0x21).encode(true);
    assert!(m.handle(&g, pa, now).is_empty(), "unregistered peer id");
    // A login for a connected ID from another address must not hijack the session.
    let out = m.handle(&Packet::Login { peer_id: 42 }.encode(), addr("127.0.0.1:59999"), now);
    assert!(matches!(&out[0], Output::Send(_, b) if Packet::parse(b) == Ok(Packet::Nak { peer_id: 42 })));
    assert_eq!(m.peers().next().unwrap().state, PeerState::Connected);
}

#[test]
fn ping_pong_and_timeouts() {
    let t0 = Instant::now();
    let mut m = master("p");
    let mut p = peer(7, "p", None);
    let pa = addr("127.0.0.1:50020");
    let first = p.tick(t0);
    pump(&mut m, &mut p, pa, first, t0);

    // Ping answered → stays connected.
    let t1 = t0 + Duration::from_secs(5);
    let first = p.tick(t1);
    pump(&mut m, &mut p, pa, first, t1);
    assert_eq!(p.stats().pongs_received, 1);
    assert!(m.tick(t1).is_empty());

    // Master silent for 3 pings → peer drops and re-sends RPTL.
    let mut out = vec![];
    for i in 2..=5 {
        out = p.tick(t0 + Duration::from_secs(5 * i));
    }
    assert!(matches!(&out[..], [Output::Event(Event::UplinkLost { .. }), Output::Send(_, b)] if Packet::parse(b) == Ok(Packet::Login { peer_id: 7 })));

    // Master side: no ping for > ping_time*max_missed (15 s) → removed.
    let out = m.tick(t1 + Duration::from_secs(16));
    assert_eq!(out, vec![Output::Event(Event::PeerRemoved { peer_id: 7, reason: "timed out".into() })]);
}

#[test]
fn master_applies_traffic_acls_once_per_stream() {
    let now = Instant::now();
    let mut m = Master::with_salt_source(
        MasterConfig {
            passphrase: b"p".to_vec(),
            acls: vec![AclSet { subscriber: "DENY:1".parse().unwrap(), tg_ts1: "PERMIT:ALL".parse().unwrap(), tg_ts2: "PERMIT:3100".parse().unwrap() }],
            ..Default::default()
        },
        Box::new(|| 9),
    );
    let mut p = peer(5, "p", None);
    let pa = addr("127.0.0.1:50030");
    let first = p.tick(now);
    pump(&mut m, &mut p, pa, first, now);

    let bad_src = voice(5, 1, 3100, 10, 0x80 | 0x21).encode(true);
    let out1 = m.handle(&bad_src, pa, now);
    let out2 = m.handle(&bad_src, pa, now);
    assert!(matches!(&out1[..], [Output::Event(Event::Dropped { reason: DropReason::SubscriberAcl, .. })]));
    assert!(out2.is_empty(), "logged once per stream");

    let bad_tg = voice(5, 2, 91, 11, 0x80 | 0x21).encode(true);
    assert!(matches!(&m.handle(&bad_tg, pa, now)[..], [Output::Event(Event::Dropped { reason: DropReason::TalkgroupAcl, .. })]));
    let ok = voice(5, 2, 3100, 12, 0x80 | 0x21).encode(true);
    assert!(matches!(&m.handle(&ok, pa, now)[..], [Output::Received(_)]));
}

fn ob(net: u32, target: &str, both: bool) -> OpenBridge {
    OpenBridge::new(OpenBridgeConfig { network_id: net, passphrase: b"password".to_vec(), target: addr(target), both_slots: both, acls: vec![] })
}

#[test]
fn openbridge_hmac_matches_python_hmac() {
    // python3: hmac.new(b'password', frame, hashlib.sha1) over this exact 53-byte frame.
    let a = ob(3_129_100, "127.0.0.1:62035", false);
    let d = Dmrd { seq: 7, src: 3_120_101, dst: 3100, peer_id: 0, bits: 0x21, stream_id: 0xDEADBEEF, payload: [0xA5; 33], ber: None, rssi: None };
    let Output::Send(_, b) = a.send(&d) else { panic!() };
    assert_eq!(b.len(), 73);
    let hex: String = b[53..].iter().map(|x| format!("{x:02x}")).collect();
    assert_eq!(hex, "8980603765036bfd02800e441ca08c289d50e998");
}

#[test]
fn openbridge_pair_round_trip_and_rejections() {
    let a = ob(1, "127.0.0.1:2000", false); // A's target is B
    let b = ob(2, "127.0.0.1:1000", false); // B's target is A
    let d = voice(0, 3_120_101, 3100, 99, 0x80 | 0x21); // TS2 on input
    let Output::Send(_, bytes) = a.send(&d) else { panic!() };
    let got = b.receive(&bytes, addr("127.0.0.1:1000")).unwrap();
    assert_eq!((got.peer_id, got.slot(), got.dst), (1, Slot::One, 3100), "slot forced to TS1 without BOTH_SLOTS");

    let mut tampered = bytes.clone();
    tampered[30] ^= 1;
    assert_eq!(b.receive(&tampered, addr("127.0.0.1:1000")), Err(DropReason::BadAuth));
    assert_eq!(b.receive(&bytes, addr("127.0.0.1:1001")), Err(DropReason::BadAuth), "wrong source");

    // TS2 group call only accepted with BOTH_SLOTS.
    let a2 = ob(1, "127.0.0.1:2000", true);
    let Output::Send(_, ts2) = a2.send(&d) else { panic!() };
    assert_eq!(b.receive(&ts2, addr("127.0.0.1:1000")), Err(DropReason::WrongSlot));
    let b2 = ob(2, "127.0.0.1:1000", true);
    assert_eq!(b2.receive(&ts2, addr("127.0.0.1:1000")).unwrap().slot(), Slot::Two);
}

fn send(m: &mut Master, p: Packet, from: SocketAddr, now: Instant) -> Vec<Output> {
    m.handle(&p.encode(), from, now)
}

fn salt_of(out: &[Output]) -> Option<u32> {
    out.iter().find_map(|o| match o {
        Output::Send(_, b) => match Packet::parse(b) {
            Ok(Packet::Ack { value }) => Some(value),
            _ => None,
        },
        _ => None,
    })
}

#[test]
fn bad_passphrases_lock_the_address_out() {
    let mut m = master("right");
    let t0 = Instant::now();
    let bad = addr("192.0.2.9:50000");
    for i in 0..olu_dmr::master::MAX_LOGIN_FAILURES {
        let salt = salt_of(&send(&mut m, Packet::Login { peer_id: 3100 }, bad, t0)).expect("challenge");
        let out = send(&mut m, Packet::Key { peer_id: 3100, hash: olu_dmr::hbp::login_hash(salt, b"wrong") }, bad, t0);
        let locked = out.iter().any(|o| matches!(o, Output::Event(Event::LoginRejected { reason, .. }) if reason.contains("locked out")));
        assert_eq!(locked, i + 1 == olu_dmr::master::MAX_LOGIN_FAILURES, "attempt {i}");
    }
    // Locked: no answer at all, even with the right passphrase, from any port of that address.
    assert!(send(&mut m, Packet::Login { peer_id: 3100 }, bad, t0).is_empty());
    assert!(send(&mut m, Packet::Login { peer_id: 3100 }, addr("192.0.2.9:50001"), t0 + Duration::from_secs(60)).is_empty());
    // Another address is not affected.
    let good = addr("198.51.100.1:50000");
    let salt = salt_of(&send(&mut m, Packet::Login { peer_id: 3101 }, good, t0)).unwrap();
    let out = send(&mut m, Packet::Key { peer_id: 3101, hash: olu_dmr::hbp::login_hash(salt, b"right") }, good, t0);
    assert!(salt_of(&out).is_some(), "{out:?}");
    // After the lockout the address may try again.
    let later = t0 + olu_dmr::master::LOCKOUT + Duration::from_secs(1);
    m.tick(later);
    assert!(salt_of(&send(&mut m, Packet::Login { peer_id: 3100 }, bad, later)).is_some());
}

#[test]
fn a_login_flood_does_not_lock_real_peers_out() {
    let mut m = Master::new(MasterConfig { passphrase: b"right".to_vec(), max_peers: 2, ..Default::default() });
    let t0 = Instant::now();
    // Thousands of logins that never answer their challenge, from many addresses.
    for i in 0..5000u32 {
        let from = SocketAddr::from(([10, (i >> 16) as u8, (i >> 8) as u8, i as u8], 40000));
        send(&mut m, Packet::Login { peer_id: 1_000_000 + i }, from, t0);
    }
    assert!(m.peers().count() <= 2 * 2 + 8, "pending logins are capped: {}", m.peers().count());
    // Real peers still get in, up to max_peers.
    for (id, a) in [(3100, "198.51.100.1:1"), (3101, "198.51.100.2:1")] {
        let from = addr(a);
        let salt = salt_of(&send(&mut m, Packet::Login { peer_id: id }, from, t0)).unwrap();
        send(&mut m, Packet::Key { peer_id: id, hash: olu_dmr::hbp::login_hash(salt, b"right") }, from, t0);
        send(&mut m, Packet::Config { peer_id: id, config: PeerConfig::default() }, from, t0);
    }
    assert_eq!(m.connected_peer_ids(), vec![3100, 3101]);
    // A third is refused (max_peers 2), and pending logins expire.
    let out = send(&mut m, Packet::Login { peer_id: 3102 }, addr("198.51.100.3:1"), t0);
    assert!(out.iter().any(|o| matches!(o, Output::Event(Event::LoginRejected { .. }))));
    m.tick(t0 + Duration::from_secs(11));
    assert_eq!(m.peers().count(), 2);
}
