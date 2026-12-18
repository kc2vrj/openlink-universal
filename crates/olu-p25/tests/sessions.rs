use olu_p25::client::{Client, ClientConfig, LinkState};
use olu_p25::frame::{imbe_offset, record_len, END};
use olu_p25::reflector::{Reflector, ReflectorConfig};
use olu_p25::{Callsign, DataFrame, Event, Output, Packet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn sends(out: &[Output]) -> Vec<(SocketAddr, Vec<u8>)> {
    out.iter().filter_map(|o| if let Output::Send(a, b) = o { Some((*a, b.clone())) } else { None }).collect()
}

/// One call: `superframes` × (LDU1 + LDU2), then an end record. IMBE byte 0 counts records.
fn call(src: u32, dst: u32, superframes: usize) -> Vec<DataFrame> {
    let mut v = vec![];
    let mut n = 0u8;
    for _ in 0..superframes {
        for k in (0x62..=0x6A).chain(0x6B..=0x73) {
            let mut r = vec![0u8; record_len(k).unwrap()];
            r[0] = k;
            if k == 0x65 {
                r[1..4].copy_from_slice(&dst.to_be_bytes()[1..]);
            }
            if k == 0x66 {
                r[1..4].copy_from_slice(&src.to_be_bytes()[1..]);
            }
            if k == 0x70 {
                r[1] = 0x80;
            }
            r[imbe_offset(k).unwrap()] = n;
            n = n.wrapping_add(1);
            v.push(DataFrame::new(r).unwrap());
        }
    }
    let mut end = vec![0u8; 17];
    end[0] = END;
    v.push(DataFrame::new(end).unwrap());
    v
}

fn poll(c: &str) -> Vec<u8> {
    Packet::Poll(Callsign::new(c)).encode()
}

#[test]
fn reflector_relays_one_call_with_one_stream_id() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new(10200));
    let (x, y) = (a("127.0.0.1:1"), a("127.0.0.1:2"));
    assert_eq!(sends(&r.handle(&poll("GW1"), x, t))[0].1, poll("GW1"));
    r.handle(&poll("GW2"), y, t);
    let mut ids = vec![];
    let mut srcs = vec![];
    let mut relayed = vec![];
    let c1 = call(3101, 10200, 2);
    for f in &c1 {
        let out = r.handle(&f.rec, x, t);
        relayed.extend(sends(&out));
        for o in &out {
            if let Output::Received(g) = o {
                ids.push(g.stream_id);
                srcs.push(g.src);
            }
        }
    }
    // Held until the first clear algorithm ID, then relayed in order, record for record.
    assert_eq!(relayed, c1.iter().map(|f| (y, f.rec.clone())).collect::<Vec<_>>());
    assert_eq!(ids.len(), 37);
    assert!(ids.iter().all(|&i| i == ids[0]));
    // Source is known from the 0x66 record onwards.
    assert_eq!(srcs[4..], [3101; 33]);
    // The next call gets a new ID; Y is blocked while X talks.
    let c2 = call(3101, 10200, 1);
    let out: Vec<Output> = c2[..15].iter().flat_map(|f| r.handle(&f.rec, x, t)).collect();
    let Some(Output::Received(g)) = out.last() else { panic!() };
    assert_ne!(g.stream_id, ids[0]);
    assert!(sends(&r.handle(&call(2002, 10200, 1)[0].rec, y, t)).is_empty());
    // Routed calls are re-addressed: 0x65 to the TG, 0x64 LCF to group.
    r.tick(t + Duration::from_secs(5));
    let mut routed = call(5, 31337, 1);
    routed[2].rec[1] = 0x03;
    let mut seen = vec![];
    for f in &routed {
        seen.extend(sends(&r.send_to_room(f, t + Duration::from_secs(5))).into_iter().filter(|(to, _)| *to == x));
    }
    assert_eq!(seen[2].1[1], 0x00);
    assert_eq!(&seen[3].1[1..4], &[0x00, 0x27, 0xD8]);
    assert_eq!(r.tick(t + Duration::from_secs(40)).iter().filter(|o| matches!(o, Output::Event(Event::GatewayUnlinked { .. }))).count(), 2);
}

#[test]
fn client_links_and_addresses_its_talkgroup() {
    let t = Instant::now();
    let refl = a("127.0.0.1:41000");
    let mut c = Client::new(ClientConfig::new("N0OLU", refl, 10));
    assert_eq!(sends(&c.tick(t))[0].1, poll("N0OLU"));
    c.handle(&poll("N0OLU"), refl, t);
    assert_eq!(c.state(), LinkState::Linked);
    let f = &call(7, 31337, 1)[3];
    let b = sends(&c.send_frame(f))[0].1.clone();
    assert_eq!(&b[1..4], &[0, 0, 10]);
    let got: usize = call(7, 31337, 1)[..15].iter().map(|f| c.handle(&f.rec, refl, t).len()).sum();
    assert_eq!(got, 15, "held until the clear algorithm ID, then all of them");
    assert!(c.handle(&f.rec, a("127.0.0.1:9"), t).is_empty());
    assert!(c.tick(t + Duration::from_secs(40)).iter().any(|o| matches!(o, Output::Event(Event::Unlinked { .. }))));
}

#[test]
fn encrypted_calls_are_blocked() {
    let t = Instant::now();
    let mut r = Reflector::new(ReflectorConfig::new(10200));
    let (x, y) = (a("127.0.0.1:1"), a("127.0.0.1:2"));
    r.handle(&poll("GW1"), x, t);
    r.handle(&poll("GW2"), y, t);
    // AES (0x84) in the LDU2: nothing of the call passes (its LDU1 was held), and the room is free.
    let mut c = call(3101, 10200, 2);
    for f in c.iter_mut().filter(|f| f.kind() == 0x70) {
        f.rec[1] = 0x84;
    }
    let mut relayed = 0;
    let mut events = 0;
    for f in &c {
        let out = r.handle(&f.rec, x, t);
        relayed += sends(&out).len();
        events += out.iter().filter(|o| matches!(o, Output::Event(Event::CallBlocked { .. }))).count();
    }
    assert_eq!((relayed, events), (0, 1));
    // The next call is held until its clear algorithm ID, then its first 15 records go at once.
    let next = call(2002, 10200, 1);
    let burst: Vec<usize> = next.iter().map(|f| sends(&r.handle(&f.rec, y, t)).len()).collect();
    assert_eq!(&burst[..14], &[0; 14]);
    assert_eq!(burst[14..], [15, 1, 1, 1, 1]);
    // A protected LCF blocks the call; its first two records were held and are dropped.
    let mut r = Reflector::new(ReflectorConfig::new(10200));
    r.handle(&poll("GW1"), x, t);
    r.handle(&poll("GW2"), y, t);
    let mut c = call(3101, 10200, 1);
    c[2].rec[1] = 0x80;
    let relayed: usize = c.iter().map(|f| sends(&r.handle(&f.rec, x, t)).len()).sum();
    assert_eq!(relayed, 0);
    // The client refuses an encrypted call from its reflector too.
    let refl = a("127.0.0.1:41000");
    let mut cl = Client::new(ClientConfig::new("N0OLU", refl, 10));
    cl.handle(&poll("N0OLU"), refl, t);
    let got = c.iter().filter(|f| cl.handle(&f.rec, refl, t).iter().any(|o| matches!(o, Output::Received(_)))).count();
    assert_eq!(got, 0);
}

#[test]
fn held_records_keep_their_order_and_short_calls_drop() {
    let t = Instant::now();
    let refl = a("127.0.0.1:41000");
    let mut cl = Client::new(ClientConfig::new("N0OLU", refl, 10));
    cl.handle(&poll("N0OLU"), refl, t);
    let c = call(3101, 10, 2);
    let got: Vec<u8> = c
        .iter()
        .flat_map(|f| cl.handle(&f.rec, refl, t))
        .filter_map(|o| if let Output::Received(f) = o { Some(f.imbe().map_or(0xFF, |b| b[0])) } else { None })
        .collect();
    let mut want: Vec<u8> = (0..36).collect();
    want.push(0xFF);
    assert_eq!(got, want, "every record, in order, then the end");
    // A call that ends inside its first LDU1 never showed its status: nothing of it passes.
    let short: Vec<DataFrame> = call(3102, 10, 1).into_iter().take(5).chain(std::iter::once(call(0, 0, 0).pop().unwrap())).collect();
    let n: usize = short.iter().map(|f| cl.handle(&f.rec, refl, t + Duration::from_secs(5)).iter().filter(|o| matches!(o, Output::Received(_))).count()).sum();
    assert_eq!(n, 0);
}
