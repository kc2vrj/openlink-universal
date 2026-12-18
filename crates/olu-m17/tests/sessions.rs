use olu_m17::client::{Client, ClientConfig, LinkState};
use olu_m17::reflector::{Reflector, ReflectorConfig};
use olu_m17::{Address, Event, Lsf, Output, Packet, StreamFrame, TypeField};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const REF: &str = "127.0.0.1:17000";

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn reflector() -> Reflector {
    Reflector::new(ReflectorConfig::new(Address::parse("M17-OLU").unwrap(), vec!['A', 'C']))
}

fn client(call: &str, module: char, listen: bool) -> Client {
    let mut c = ClientConfig::new(Address::parse(call).unwrap(), a(REF), module);
    c.listen_only = listen;
    Client::new(c)
}

/// Deliver every packet each side sends to the other until nothing is left.
fn pump(r: &mut Reflector, clients: &mut [(SocketAddr, &mut Client)], mut pending: Vec<(SocketAddr, Output)>, now: Instant) -> Vec<(SocketAddr, Output)> {
    let mut seen = Vec::new();
    while let Some((src, o)) = pending.pop() {
        if let Output::Send(dst, bytes) = &o {
            if *dst == a(REF) {
                pending.extend(r.handle(bytes, src, now).into_iter().map(|x| (a(REF), x)));
            } else if let Some((addr, c)) = clients.iter_mut().find(|(addr, _)| addr == dst) {
                let addr = *addr;
                pending.extend(c.handle(bytes, src, now).into_iter().map(|x| (addr, x)));
            }
        }
        seen.push((src, o));
    }
    seen
}

fn frame(src: &str, sid: u16, fn_: u16) -> StreamFrame {
    StreamFrame {
        stream_id: sid,
        lsf: Lsf { dst: Address::parse("M17-OLU C").unwrap(), src: Address::parse(src).unwrap(), type_field: TypeField::VOICE_3200, meta: [0; 14] },
        fn_,
        payload: [fn_ as u8; 16],
    }
}

#[test]
fn link_relay_keepalive_and_unlink() {
    let now = Instant::now();
    let mut r = reflector();
    let (a1, a2, a3) = (a("127.0.0.1:40001"), a("127.0.0.1:40002"), a("127.0.0.1:40003"));
    let mut c1 = client("N0CALL", 'C', false);
    let mut c2 = client("W1AW", 'C', true);
    let mut c3 = client("K1ABC", 'A', false);

    let mut start = Vec::new();
    start.extend(c1.tick(now).into_iter().map(|o| (a1, o)));
    start.extend(c2.tick(now).into_iter().map(|o| (a2, o)));
    start.extend(c3.tick(now).into_iter().map(|o| (a3, o)));
    let seen = pump(&mut r, &mut [(a1, &mut c1), (a2, &mut c2), (a3, &mut c3)], start, now);
    assert_eq!((c1.state(), c2.state(), c3.state()), (LinkState::Linked, LinkState::Linked, LinkState::Linked));
    assert!(seen.iter().any(|(_, o)| matches!(o, Output::Event(Event::ClientLinked { listen_only: true, .. }))));
    assert_eq!(r.clients().count(), 3);

    // Keepalive: the reflector PINGs, clients PONG; the client learns the reflector name.
    let pings: Vec<_> = r.tick(now).into_iter().map(|o| (a(REF), o)).collect();
    assert_eq!(pings.len(), 3);
    pump(&mut r, &mut [(a1, &mut c1), (a2, &mut c2), (a3, &mut c3)], pings, now);

    // c1 talks on C: c2 (listen-only, same module) hears it, c3 (module A) does not.
    let f = frame("N0CALL", 7, 0);
    let tx: Vec<_> = c1.send_frame(&f).into_iter().map(|o| (a1, o)).collect();
    let Output::Send(_, bytes) = &tx[0].1 else { panic!() };
    let sent = StreamFrame::parse(bytes).unwrap();
    assert_eq!(sent.lsf.dst.to_string(), "M17-OLU C", "client addresses the reflector module");
    let seen = pump(&mut r, &mut [(a1, &mut c1), (a2, &mut c2), (a3, &mut c3)], tx, now);
    let heard: Vec<_> = seen.iter().filter_map(|(who, o)| matches!(o, Output::Received { .. }).then_some(*who)).collect();
    assert!(heard.contains(&a(REF)) && heard.contains(&a2) && !heard.contains(&a3) && !heard.contains(&a1));
    // The relayed copy is addressed to the receiving client.
    let to_c2 = seen.iter().find_map(|(_, o)| match o { Output::Send(d, b) if *d == a2 => Some(StreamFrame::parse(b).unwrap()), _ => None }).unwrap();
    assert_eq!(to_c2.lsf.dst.to_string(), "W1AW");

    // A listen-only client cannot transmit.
    assert!(c2.send_frame(&f).is_empty());
    assert!(r.handle(&f.encode(), a2, now).is_empty());

    // Unlink.
    let bye: Vec<_> = c3.shutdown().into_iter().map(|o| (a3, o)).collect();
    let seen = pump(&mut r, &mut [(a1, &mut c1), (a2, &mut c2), (a3, &mut c3)], bye, now);
    assert!(seen.iter().any(|(_, o)| matches!(o, Output::Event(Event::ClientUnlinked { .. }))));
    assert_eq!(r.clients().count(), 2);
}

#[test]
fn rejects_unknown_module_and_bad_callsign() {
    let now = Instant::now();
    let mut r = reflector();
    let conn = Packet::Conn { callsign: Address::parse("N0CALL").unwrap(), module: 'Z' }.encode();
    assert_eq!(r.handle(&conn, a("127.0.0.1:1"), now)[0], Output::Send(a("127.0.0.1:1"), b"NACK".to_vec()));
    let conn = Packet::Conn { callsign: Address::Broadcast, module: 'A' }.encode();
    assert_eq!(r.handle(&conn, a("127.0.0.1:1"), now)[0], Output::Send(a("127.0.0.1:1"), b"NACK".to_vec()));
    // NACK puts a client into a slow-retry state.
    let mut c = client("N0CALL", 'Z', false);
    c.tick(now);
    c.handle(b"NACK", a(REF), now);
    assert_eq!(c.state(), LinkState::Rejected);
    assert!(c.tick(now + Duration::from_secs(5)).is_empty());
}

#[test]
fn unlinked_traffic_is_ignored_and_timeouts_expire() {
    let now = Instant::now();
    let mut r = reflector();
    assert!(r.handle(&frame("N0CALL", 1, 0).encode(), a("127.0.0.1:9"), now).is_empty());
    let conn = Packet::Conn { callsign: Address::parse("N0CALL").unwrap(), module: 'A' }.encode();
    r.handle(&conn, a("127.0.0.1:9"), now);
    let out = r.tick(now + Duration::from_secs(31));
    assert!(out.contains(&Output::Send(a("127.0.0.1:9"), b"DISC".to_vec())));
    assert_eq!(r.clients().count(), 0);

    // Client side: no traffic for the link timeout → relink.
    let mut c = client("N0CALL", 'A', false);
    c.tick(now);
    c.handle(b"ACKN", a(REF), now);
    assert_eq!(c.state(), LinkState::Linked);
    let out = c.tick(now + Duration::from_secs(61));
    assert!(out.iter().any(|o| matches!(o, Output::Event(Event::Unlinked { .. }))));
    assert_eq!(c.state(), LinkState::Connecting);
    // Packets from anyone but the reflector are ignored.
    assert!(c.handle(b"ACKN", a("127.0.0.1:2"), now).is_empty());
}

#[test]
fn one_stream_per_module_and_encrypted_dropped() {
    let now = Instant::now();
    let mut r = reflector();
    let (x, y) = (a("127.0.0.1:1"), a("127.0.0.1:2"));
    for (who, call) in [(x, "N0CALL"), (y, "W1AW")] {
        r.handle(&Packet::Conn { callsign: Address::parse(call).unwrap(), module: 'C' }.encode(), who, now);
    }
    assert!(!r.handle(&frame("N0CALL", 1, 0).encode(), x, now).is_empty());
    // A second stream on the busy module is blocked...
    assert!(r.handle(&frame("W1AW", 2, 0).encode(), y, now).is_empty());
    // ...until the first ends.
    r.handle(&frame("N0CALL", 1, 1 | 0x8000).encode(), x, now);
    assert!(!r.handle(&frame("W1AW", 2, 0).encode(), y, now).is_empty());
    // ...or times out.
    let later = now + Duration::from_secs(2);
    assert!(!r.handle(&frame("N0CALL", 3, 0).encode(), x, later).is_empty());

    let mut enc = frame("N0CALL", 9, 0);
    enc.lsf.type_field = TypeField(0x0005 | (2 << 3));
    let out = r.handle(&enc.encode(), x, later + Duration::from_secs(2));
    assert!(matches!(&out[..], [Output::Event(Event::Dropped { .. })]));
}
