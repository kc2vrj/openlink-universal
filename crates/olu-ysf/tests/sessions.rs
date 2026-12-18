use olu_ysf::client::{Client, ClientConfig, LinkState};
use olu_ysf::fich::{Fich, DT_VD_MODE2, FI_COMMUNICATIONS, FI_HEADER, FI_TERMINATOR};
use olu_ysf::frame::SYNC;
use olu_ysf::reflector::{Reflector, ReflectorConfig};
use olu_ysf::{Callsign, DataFrame, Event, Output, Packet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn frame(gw: &str, src: &str, fi: u8, counter: u8) -> DataFrame {
    let mut radio = [0u8; 120];
    radio[..5].copy_from_slice(&SYNC);
    radio[5..30].copy_from_slice(&Fich { fi, dt: DT_VD_MODE2, ft: 6, ..Default::default() }.encode());
    radio[30] = counter;
    DataFrame { gateway: Callsign::new(gw), src: Callsign::new(src), dst: Callsign::new("ALL"), counter, eot: fi == FI_TERMINATOR, radio, stream_id: 0 }
}

fn sends(out: &[Output]) -> Vec<(SocketAddr, Vec<u8>)> {
    out.iter().filter_map(|o| if let Output::Send(a, b) = o { Some((*a, b.clone())) } else { None }).collect()
}

#[test]
fn gateways_link_poll_relay_and_unlink() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new("OLU TEST"));
    let (g1, g2, g3) = (a("127.0.0.1:1"), a("127.0.0.1:2"), a("127.0.0.1:3"));
    for (g, c) in [(g1, "G0AAA"), (g2, "G0BBB"), (g3, "G0CCC")] {
        let out = r.handle(&Packet::Poll(Callsign::new(c)).encode(), g, t);
        assert_eq!(sends(&out), vec![(g, b"YSFPOLU       ".to_vec())]);
        assert!(matches!(out[0], Output::Event(Event::GatewayLinked { .. })));
    }
    // Status reply counts linked gateways.
    let out = r.handle(b"YSFS", g1, t);
    let Some(Packet::StatusReply(st)) = Packet::parse(&sends(&out)[0].1) else { panic!() };
    assert_eq!((st.name.as_str(), st.count), ("OLU TEST", 3));

    // G1 talks: G2 and G3 get the frame unchanged, the router gets it with a stream ID.
    let f = frame("G0AAA", "N0CALL", FI_HEADER, 0);
    let out = r.handle(&f.encode(), g1, t);
    let s = sends(&out);
    assert_eq!(s.len(), 2);
    assert!(s.iter().all(|(dst, b)| *dst != g1 && *b == f.encode()));
    let Some(Output::Received(rx)) = out.last() else { panic!() };
    assert!(rx.stream_id != 0);
    // G2 is blocked while G1 talks.
    assert!(sends(&r.handle(&frame("G0BBB", "W1AW", FI_HEADER, 0).encode(), g2, t + Duration::from_millis(50))).is_empty());
    // G1 ends; G2 may talk.
    r.handle(&frame("G0AAA", "N0CALL", FI_TERMINATOR, 1).encode(), g1, t + Duration::from_millis(100));
    assert_eq!(sends(&r.handle(&frame("G0BBB", "W1AW", FI_HEADER, 0).encode(), g2, t + Duration::from_millis(150))).len(), 2);

    // Unlinked gateways' data is ignored; unlink removes.
    r.handle(&Packet::Unlink(Callsign::new("G0CCC")).encode(), g3, t);
    assert_eq!(r.clients().count(), 2);
    assert!(r.handle(&frame("G0CCC", "K1ABC", FI_HEADER, 0).encode(), g3, t + Duration::from_secs(3)).is_empty());

    // Gateways that stop polling time out.
    let out = r.tick(t + Duration::from_secs(61));
    assert_eq!(out.iter().filter(|o| matches!(o, Output::Event(Event::GatewayUnlinked { .. }))).count(), 2);
}

#[test]
fn client_links_answers_and_sends_as_gateway() {
    let t = Instant::now();
    let refl = a("127.0.0.1:42000");
    let mut cfg = ClientConfig::new("N0OLU", refl);
    cfg.options = Some("DG-ID 10".into());
    let mut c = Client::new(cfg);
    let out = c.tick(t);
    assert_eq!(sends(&out), vec![(refl, b"YSFPN0OLU     ".to_vec())]);
    assert!(c.tick(t + Duration::from_secs(1)).is_empty(), "polls every 5 s");
    assert!(c.send_frame(&frame("X", "Y", FI_HEADER, 0)).is_empty(), "not linked yet");

    let out = c.handle(b"YSFPPARROT    ", refl, t);
    assert_eq!(c.state(), LinkState::Linked);
    assert_eq!(c.reflector_name(), "PARROT");
    assert!(sends(&out)[0].1.starts_with(b"YSFON0OLU     DG-ID 10"));

    let out = c.send_frame(&frame("G0AAA", "N0CALL", FI_COMMUNICATIONS, 9));
    let sent = DataFrame::parse(&sends(&out)[0].1).unwrap();
    assert_eq!(sent.gateway.text(), "N0OLU");
    assert_eq!(sent.src.text(), "N0CALL");

    let out = c.handle(&frame("G0ZZZ", "W1AW", FI_HEADER, 0).encode(), refl, t);
    assert!(matches!(&out[..], [Output::Received(_)]));
    assert!(c.handle(&frame("G0ZZZ", "W1AW", FI_HEADER, 0).encode(), a("127.0.0.1:9"), t).is_empty(), "other sources ignored");

    let out = c.tick(t + Duration::from_secs(70));
    assert!(out.iter().any(|o| matches!(o, Output::Event(Event::Unlinked { .. }))));
    assert_eq!(c.state(), LinkState::Linking);
}

#[test]
fn stream_ids_split_transmissions() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new("X"));
    let g = a("127.0.0.1:1");
    r.handle(&Packet::Poll(Callsign::new("G")).encode(), g, t);
    let id = |out: Vec<Output>| out.into_iter().find_map(|o| if let Output::Received(f) = o { Some(f.stream_id) } else { None }).unwrap();
    let a1 = id(r.handle(&frame("G", "A", FI_HEADER, 0).encode(), g, t));
    let a2 = id(r.handle(&frame("G", "A", FI_COMMUNICATIONS, 1).encode(), g, t + Duration::from_millis(100)));
    let a3 = id(r.handle(&frame("G", "A", FI_TERMINATOR, 2).encode(), g, t + Duration::from_millis(200)));
    let b1 = id(r.handle(&frame("G", "A", FI_HEADER, 0).encode(), g, t + Duration::from_millis(300)));
    assert!(a1 == a2 && a2 == a3 && b1 != a1);
}
