use olu_nxdn::client::{Client, ClientConfig, LinkState};
use olu_nxdn::frame::{FLAG_END, FLAG_GROUP, FLAG_START, FRAME_LEN, MSG_TX_REL, MSG_VCALL};
use olu_nxdn::reflector::{Reflector, ReflectorConfig};
use olu_nxdn::{Callsign, DataFrame, Event, Output, Packet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn sends(out: &[Output]) -> Vec<(SocketAddr, Vec<u8>)> {
    out.iter().filter_map(|o| if let Output::Send(a, b) = o { Some((*a, b.clone())) } else { None }).collect()
}

fn hdr(src: u16, dst: u16, msg: u8) -> DataFrame {
    let mut frame = [0u8; FRAME_LEN];
    frame[0] = 0x81;
    frame[5] = msg;
    frame[7] = 0x20;
    frame[8..10].copy_from_slice(&src.to_be_bytes());
    frame[10..12].copy_from_slice(&dst.to_be_bytes());
    DataFrame { src, dst, flags: FLAG_GROUP | if msg == MSG_TX_REL { FLAG_END } else { FLAG_START }, frame, stream_id: 0 }
}

fn voice(src: u16, dst: u16, marker: u8) -> DataFrame {
    let mut frame = [0u8; FRAME_LEN];
    frame[0] = 0xAE;
    frame[20] = marker;
    DataFrame { src, dst, flags: FLAG_GROUP, frame, stream_id: 0 }
}

fn poll(call: &str, tg: u16) -> Vec<u8> {
    Packet::Poll { callsign: Callsign::new(call), tg }.encode()
}

#[test]
fn reflector_links_relays_and_locks() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new(10200));
    let (x, y, z) = (a("127.0.0.1:1"), a("127.0.0.1:2"), a("127.0.0.1:3"));
    // Poll echo; wrong TG ignored.
    assert_eq!(sends(&r.handle(&poll("GW1", 10200), x, t))[0].1, poll("GW1", 10200));
    r.handle(&poll("GW2", 10200), y, t);
    assert!(sends(&r.handle(&poll("GW3", 99), z, t)).is_empty());
    // X talks: Y hears it unchanged, with one stream ID across the call.
    let mut ids = vec![];
    for f in [hdr(1001, 10200, MSG_VCALL), voice(1001, 10200, 1), hdr(1001, 10200, MSG_TX_REL)] {
        let out = r.handle(&f.encode(), x, t);
        assert_eq!(sends(&out), vec![(y, f.encode())]);
        if let Some(Output::Received(g)) = out.last() {
            ids.push(g.stream_id);
        }
    }
    assert!(ids.iter().all(|&i| i == ids[0]));
    // While X talks, Y is blocked; after X's end, Y may talk.
    r.handle(&hdr(1001, 10200, MSG_VCALL).encode(), x, t);
    assert!(sends(&r.handle(&hdr(2002, 10200, MSG_VCALL).encode(), y, t)).is_empty());
    assert!(sends(&r.handle(&hdr(2002, 10200, MSG_VCALL).encode(), y, t + Duration::from_secs(2))).len() == 1);
    // Routed-in frames are re-addressed to the TG.
    r.tick(t + Duration::from_secs(5));
    let out = r.send_to_room(&hdr(3003, 65000, MSG_VCALL), t + Duration::from_secs(5));
    let Some(Packet::Data(f)) = Packet::parse(&sends(&out)[0].1) else { panic!() };
    assert_eq!((f.dst, &f.frame[10..12]), (10200, &10200u16.to_be_bytes()[..]));
    // Unpolled gateways time out.
    let out = r.tick(t + Duration::from_secs(40));
    assert_eq!(out.iter().filter(|o| matches!(o, Output::Event(Event::GatewayUnlinked { .. }))).count(), 2);
}

#[test]
fn client_links_filters_and_readdresses() {
    let t = Instant::now();
    let refl = a("127.0.0.1:41400");
    let mut c = Client::new(ClientConfig::new("N0OLU", refl, 10200));
    assert_eq!(sends(&c.tick(t))[0].1, poll("N0OLU", 10200));
    assert!(c.send_frame(&voice(1, 2, 0)).is_empty());
    c.handle(&poll("N0OLU", 10200), refl, t);
    assert_eq!(c.state(), LinkState::Linked);
    // Only group frames for our TG are taken.
    assert_eq!(c.handle(&voice(5, 10200, 0).encode(), refl, t).len(), 1);
    assert!(c.handle(&voice(5, 31, 0).encode(), refl, t).is_empty());
    let b = sends(&c.send_frame(&hdr(7, 65000, MSG_VCALL)))[0].1.clone();
    let Some(Packet::Data(f)) = Packet::parse(&b) else { panic!() };
    assert_eq!(f.dst, 10200);
    assert!(c.tick(t + Duration::from_secs(40)).iter().any(|o| matches!(o, Output::Event(Event::Unlinked { .. }))));
}
