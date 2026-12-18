use olu_dstar::client::{Client, ClientConfig, LinkState};
use olu_dstar::dextra::Packet;
use olu_dstar::dsvt::SEQ_LAST;
use olu_dstar::reflector::{Reflector, ReflectorConfig};
use olu_dstar::{Call, DvFrame, Event, Header, Output};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn sends(out: &[Output]) -> Vec<(SocketAddr, Vec<u8>)> {
    out.iter().filter_map(|o| if let Output::Send(a, b) = o { Some((*a, b.clone())) } else { None }).collect()
}

fn hdr(sid: u16, my: &str) -> DvFrame {
    let mut h = Header { flags: [0; 3], rpt2: Call::new("XRF999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new(my), suffix: *b"    ", crc: [0, 0] };
    h.fix_crc();
    DvFrame::Header { stream_id: sid, header: Box::new(h) }
}

fn voice(sid: u16, seq: u8) -> DvFrame {
    DvFrame::Voice { stream_id: sid, seq, ambe: [seq; 9], data: [0x16, 0x29, 0xF5] }
}

fn link(r: &mut Reflector, who: SocketAddr, call: &str, module: u8, t: Instant) -> Vec<Output> {
    r.handle(&Packet::Link { call: Call::with_module(call, b'B'), target: module }.encode(), who, t)
}

#[test]
fn link_relay_and_header_rewrite() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new("XRF999", b"AC"));
    let (x, y, z) = (a("127.0.0.1:1"), a("127.0.0.1:2"), a("127.0.0.1:3"));
    let out = link(&mut r, x, "N0CALL", b'C', t);
    assert_eq!(sends(&out)[0].1, b"N0CALL  BCACK\0");
    link(&mut r, y, "W1AW", b'C', t);
    link(&mut r, z, "K1ABC", b'A', t);
    assert_eq!(sends(&link(&mut r, z, "K1ABC", b'Q', t))[0].1, b"K1ABC   BQNAK\0");

    // X talks on C: Y hears a header addressed to XRF999 C with a valid CRC; Z (module A) does not.
    let mut h = hdr(0x4242, "W1XYZ");
    if let DvFrame::Header { header, .. } = &mut h {
        header.rpt2 = Call::new("ELSEWHRC");
        header.fix_crc();
    }
    let out = r.handle(&h.encode(), x, t);
    let s = sends(&out);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].0, y);
    let Some(Packet::Dv(DvFrame::Header { header, .. })) = Packet::parse(&s[0].1) else { panic!() };
    assert_eq!(header.rpt2.text(), "XRF999 C");
    assert!(header.crc_ok());
    assert!(matches!(out.last(), Some(Output::Received { module: b'C', .. })));

    // Voice follows; another stream on C is blocked until the last frame.
    assert_eq!(sends(&r.handle(&voice(0x4242, 0).encode(), x, t)).len(), 1);
    assert!(r.handle(&hdr(0x9999, "W1AW").encode(), y, t).is_empty());
    r.handle(&voice(0x4242, 1 | SEQ_LAST).encode(), x, t);
    assert_eq!(sends(&r.handle(&hdr(0x9999, "W1AW").encode(), y, t)).len(), 1);

    // Voice without a header never opens a stream.
    assert!(sends(&r.handle(&voice(0x7777, 0).encode(), z, t + Duration::from_secs(2))).is_empty());
    // A header with a stale CRC is accepted and forwarded with a correct one.
    link(&mut r, a("127.0.0.1:4"), "K2ABC", b'A', t);
    let mut stale = hdr(0x8888, "N0OLD").encode();
    stale[54] ^= 0xFF;
    let s = sends(&r.handle(&stale, z, t + Duration::from_secs(2)));
    let Some(Packet::Dv(DvFrame::Header { header, .. })) = Packet::parse(&s[0].1) else { panic!() };
    assert!(header.crc_ok());

    // Unlink and timeouts.
    let out = r.handle(&Packet::Unlink { call: Call::with_module("K1ABC", b'B') }.encode(), z, t);
    assert_eq!(sends(&out)[0].1, b"DISCONNECTED");
    let out = r.tick(t + Duration::from_secs(31));
    assert_eq!(out.iter().filter(|o| matches!(o, Output::Event(Event::ClientUnlinked { .. }))).count(), 3);
}

#[test]
fn client_follows_a_new_reflector_address() {
    let t = Instant::now();
    let (old, new) = (a("127.0.0.1:30001"), a("127.0.0.2:30001"));
    let mut c = Client::new(ClientConfig::new("N0OLU", b'B', old, b'C'));
    c.tick(t);
    c.handle(b"N0OLU   BCACK\0", old, t);
    assert_eq!(c.state(), LinkState::Linked);
    c.set_reflector(old);
    assert_eq!(c.state(), LinkState::Linked, "the same address changes nothing");
    c.set_reflector(new);
    assert_eq!(c.state(), LinkState::Unlinked);
    let s = sends(&c.tick(t + Duration::from_millis(10)));
    assert_eq!(s, vec![(new, b"N0OLU   BC\0".to_vec())], "links again at once, at the new address");
    assert!(c.handle(b"N0OLU   BCACK\0", old, t).is_empty(), "the old address is no longer heard");
    c.handle(b"N0OLU   BCACK\0", new, t);
    assert_eq!(c.state(), LinkState::Linked);
}

#[test]
fn client_links_learns_name_and_readdresses() {
    let t = Instant::now();
    let refl = a("127.0.0.1:30001");
    let mut c = Client::new(ClientConfig::new("N0OLU", b'B', refl, b'C'));
    assert_eq!(sends(&c.tick(t))[0].1, b"N0OLU   BC\0");
    c.handle(b"N0OLU   BCACK\0", refl, t);
    assert_eq!(c.state(), LinkState::Linked);
    // No reflector name yet: headers are held back.
    assert!(c.send_frame(&hdr(1, "W1AW")).is_empty());
    c.handle(b"XRF999  \0", refl, t);
    assert_eq!(c.reflector_callsign(), Some("XRF999"));
    let s = sends(&c.send_frame(&hdr(1, "W1AW")));
    let Some(Packet::Dv(DvFrame::Header { header, .. })) = Packet::parse(&s[0].1) else { panic!() };
    assert_eq!((header.rpt1.text().as_str(), header.rpt2.text().as_str()), ("N0OLU  B", "XRF999 C"));
    assert!(header.crc_ok());
    // Keepalives every 3 s while linked; relink after silence.
    assert_eq!(sends(&c.tick(t + Duration::from_secs(4)))[0].1, b"N0OLU   \0");
    let out = c.tick(t + Duration::from_secs(40));
    assert!(out.iter().any(|o| matches!(o, Output::Event(Event::Unlinked { .. }))));
    // NAK: slow retry.
    c.handle(b"N0OLU   BCNAK\0", refl, t);
    assert_eq!(c.state(), LinkState::Rejected);
    assert!(c.tick(t + Duration::from_secs(41)).is_empty());
}

#[test]
fn dcs_replies_belong_to_the_station_and_requested_module() {
    let t = Instant::now();
    let refl = a("127.0.0.1:30051");
    let mut cfg = ClientConfig::new("N0OLU", b'C', refl, b'I');
    cfg.proto = olu_dstar::Proto::Dcs;
    let mut client = Client::new(cfg);
    client.tick(t);
    let receipt = b"N0OLU   C NAK\0";
    assert!(client.confirms_unlink(receipt, refl));
    assert!(!client.confirms_unlink(receipt, a("127.0.0.1:30052")));
    assert!(!client.confirms_unlink(b"N0OLU   B NAK\0", refl));
    for old in [receipt, b"N0OLU   CSACK\0", b"N0OLU   CSNAK\0", b"N0OLU   BIACK\0"] {
        assert!(client.handle(old, refl, t).is_empty());
        assert_eq!(client.state(), LinkState::Connecting);
    }
    client.handle(b"N0OLU   CINAK\0", refl, t);
    assert_eq!(client.state(), LinkState::Rejected);
}

#[test]
fn dcs_reflector_and_client_round_trip() {
    use olu_dstar::dcs;
    use olu_dstar::Proto;
    let t = Instant::now();
    let mut rc = ReflectorConfig::new("DCS999", b"C");
    rc.proto = Proto::Dcs;
    let mut r = Reflector::new(rc);
    let refl = a("127.0.0.1:30051");
    let mut cc = ClientConfig::new("N0OLU", b'B', refl, b'C');
    cc.proto = Proto::Dcs;
    let mut c = Client::new(cc);
    let me = a("127.0.0.1:40000");
    let pump = |c: &mut Client, r: &mut Reflector, out: Vec<Output>| -> Vec<Output> {
        let mut back = vec![];
        for (to, b) in sends(&out) {
            assert_eq!(to, refl);
            for (to2, b2) in sends(&r.handle(&b, me, t)) {
                assert_eq!(to2, me);
                back.extend(c.handle(&b2, refl, t));
            }
        }
        back
    };
    let out = c.tick(t);
    assert_eq!(sends(&out)[0].1.len(), dcs::LINK_LEN);
    pump(&mut c, &mut r, out);
    assert_eq!(c.state(), LinkState::Linked);
    // Reflector keepalive (22 bytes) teaches the client the reflector callsign.
    for (_, b) in sends(&r.tick(t)) {
        assert_eq!(b.len(), 22);
        c.handle(&b, refl, t);
    }
    assert_eq!(c.reflector_callsign(), Some("DCS999"));

    // Reflector -> client: the router sends header + 3 voice frames; DCS carries the header in
    // each 100-byte packet, and the client yields a header then the voice frames.
    let mut got = vec![];
    for f in [hdr(0x1234, "W1AW"), voice(0x1234, 0), voice(0x1234, 1), voice(0x1234, 2 | SEQ_LAST)] {
        for (_, b) in sends(&r.send_to_module(b'C', &f, t)) {
            assert_eq!(b.len(), dcs::VOICE_LEN);
            got.extend(c.handle(&b, refl, t));
        }
    }
    let frames: Vec<DvFrame> = got.into_iter().filter_map(|o| if let Output::Received { frame, .. } = o { Some(frame) } else { None }).collect();
    assert_eq!(frames.len(), 4);
    let DvFrame::Header { header, .. } = &frames[0] else { panic!() };
    assert_eq!((header.my.text().as_str(), header.rpt2.text().as_str()), ("W1AW", "DCS999 C"));
    assert!(frames[3].is_last());

    // Client -> reflector: header is held, voice packets carry it.
    assert!(c.send_frame(&hdr(0x5555, "K1ABC")).is_empty());
    let b = sends(&c.send_frame(&voice(0x5555, 0)))[0].1.clone();
    let Some(dcs::Packet::Voice { header, counter: 0, .. }) = dcs::Packet::parse(&b) else { panic!() };
    assert_eq!(header.rpt1.text(), "N0OLU  B");
    let rx = r.handle(&b, me, t);
    assert!(rx.iter().any(|o| matches!(o, Output::Received { frame: DvFrame::Header { .. }, .. })));
    assert!(rx.iter().any(|o| matches!(o, Output::Received { frame: DvFrame::Voice { .. }, .. })));
}

#[test]
fn dplus_two_step_link_and_module_filter() {
    use olu_dstar::dplus;
    use olu_dstar::Proto;
    let t = Instant::now();
    let mut rc = ReflectorConfig::new("REF999", b"AC");
    rc.proto = Proto::DPlus;
    let mut r = Reflector::new(rc);
    let refl = a("127.0.0.1:20001");
    let (me, other) = (a("127.0.0.1:40001"), a("127.0.0.1:40002"));
    let mut cc = ClientConfig::new("N0OLU", b'B', refl, b'C');
    cc.proto = Proto::DPlus;
    cc.reflector_callsign = Some("REF999".into());
    let mut c = Client::new(cc);

    // connect -> echo -> login -> OKRW
    let mut wire = sends(&c.tick(t));
    assert_eq!(wire[0].1, dplus::CONNECT);
    for _ in 0..2 {
        let mut next = vec![];
        for (_, b) in wire {
            for (_, b2) in sends(&r.handle(&b, me, t)) {
                next.extend(sends(&c.handle(&b2, refl, t)));
            }
        }
        wire = next;
    }
    assert_eq!(c.state(), LinkState::Linked);
    assert_eq!(sends(&r.tick(t))[0].1, dplus::KEEPALIVE);

    // A second station talks on A, then on C: the reflector sends both to our client, which
    // keeps only C.
    r.handle(&dplus::CONNECT, other, t);
    r.handle(&dplus::Packet::Login { call: Call::new("W1AW") }.encode(), other, t);
    let mut kept = vec![];
    for (sid, m) in [(0x0A0A, 'A'), (0x0C0C, 'C')] {
        let mut h = hdr(sid, "W1AW");
        if let DvFrame::Header { header, .. } = &mut h {
            header.rpt2 = Call::with_module("REF999", m as u8);
        }
        for f in [h, voice(sid, 0), voice(sid, 1 | SEQ_LAST)] {
            let out = r.handle(&dplus::Packet::Dv(f).encode(), other, t);
            for (to, b) in sends(&out) {
                assert_eq!(to, me);
                kept.extend(c.handle(&b, refl, t).into_iter().filter_map(|o| if let Output::Received { frame, .. } = o { Some(frame.stream_id()) } else { None }));
            }
        }
    }
    assert_eq!(kept, [0x0C0C; 3]);
    // A header copy right after the last frame does not reopen the stream.
    let mut h = hdr(0x0C0C, "W1AW");
    if let DvFrame::Header { header, .. } = &mut h {
        header.rpt2 = Call::with_module("REF999", b'C');
    }
    assert!(c.handle(&dplus::Packet::Dv(h).encode(), refl, t).is_empty());

    // Client headers name REF999 C in RPT2, so the reflector routes them to C.
    c.send_frame(&hdr(0x7777, "N0OLU"));
    let b = sends(&c.send_frame(&hdr(0x7777, "N0OLU")))[0].1.clone();
    assert!(r.handle(&b, me, t + Duration::from_secs(2)).iter().any(|o| matches!(o, Output::Received { module: b'C', .. })));
    // Unlink is echoed.
    assert_eq!(sends(&r.handle(&dplus::DISCONNECT, me, t))[0].1, dplus::DISCONNECT);
}
