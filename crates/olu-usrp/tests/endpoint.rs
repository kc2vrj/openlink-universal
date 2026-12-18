use olu_usrp::packet::VOICE_LEN;
use olu_usrp::{AudioFrame, Endpoint, EndpointConfig, Event, Output, Packet, Kind, Stats};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn received(out: &[Output]) -> Vec<AudioFrame> {
    out.iter()
        .filter_map(|o| {
            if let Output::Received(f) = o {
                Some(f.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn receive_key_voice_unkey_and_timeout() {
    let t = Instant::now();
    let peer = a("127.0.0.1:32001");
    let mut e = Endpoint::new(EndpointConfig::new(peer));
    let pcm = vec![7u8; VOICE_LEN];
    let f1 = received(&e.handle(&Packet::voice(0, 0, &pcm).encode(), peer, t));
    let f2 = received(&e.handle(&Packet::voice(1, 0, &pcm).encode(), peer, t));
    assert_eq!(f1[0].stream_id, f2[0].stream_id);
    assert!(
        received(&e.handle(&Packet::voice(1, 0, &pcm).encode(), a("127.0.0.1:9"), t)).is_empty()
    );
    let end = received(&e.handle(&Packet::unkey(2, 0).encode(), peer, t));
    assert!(end[0].last && end[0].stream_id == f1[0].stream_id);
    // A new transmission gets a new stream; silence ends it.
    let g = received(&e.handle(&Packet::voice(3, 0, &pcm).encode(), peer, t));
    assert_ne!(g[0].stream_id, f1[0].stream_id);
    let out = e.tick(t + Duration::from_secs(1));
    assert!(out.contains(&Output::Event(Event::RxTimeout)) && received(&out)[0].last);
}

#[test]
fn send_keys_and_unkeys() {
    let t = Instant::now();
    let peer = a("127.0.0.1:32001");
    let mut cfg = EndpointConfig::new(peer);
    cfg.talkgroup = 9;
    let mut e = Endpoint::new(cfg);
    let v = AudioFrame {
        stream_id: 1,
        pcm: vec![1; VOICE_LEN],
        last: false,
        ..Default::default()
    };
    let Output::Send(to, b) = &e.send_frame(&v, t)[0] else {
        panic!()
    };
    let p = Packet::parse(b).unwrap();
    assert_eq!((*to, p.seq, p.keyup, p.talkgroup), (peer, 0, true, 9));
    assert!(e
        .send_frame(
            &AudioFrame {
                pcm: vec![1; 100],
                ..v.clone()
            },
            t
        )
        .is_empty());
    let Output::Send(_, b) = &e.send_frame(
        &AudioFrame {
            pcm: vec![],
            last: true,
            ..v.clone()
        },
        t,
    )[0] else {
        panic!()
    };
    assert!(Packet::parse(b).unwrap().is_unkey());
    // A stream that stops without a last frame is unkeyed by tick.
    e.send_frame(&v, t);
    let out = e.tick(t + Duration::from_secs(1));
    let Output::Send(_, b) = &out[0] else {
        panic!()
    };
    assert!(Packet::parse(b).unwrap().is_unkey());
}

#[test]
fn endpoints_never_share_stream_ids() {
    let t = Instant::now();
    let (p1, p2) = (a("127.0.0.1:32001"), a("127.0.0.1:32002"));
    let mut e1 = Endpoint::new(EndpointConfig::new(p1));
    let mut e2 = Endpoint::new(EndpointConfig::new(p2));
    let pcm = vec![0u8; VOICE_LEN];
    let f1 = received(&e1.handle(&Packet::voice(0, 0, &pcm).encode(), p1, t));
    let f2 = received(&e2.handle(&Packet::voice(0, 0, &pcm).encode(), p2, t));
    assert_ne!(f1[0].stream_id, f2[0].stream_id);
}

fn pkt(kind: Kind, seq: u32, keyup: bool, payload: Vec<u8>) -> Vec<u8> {
    Packet {
        kind,
        keyup,
        payload,
        ..Packet::unkey(seq, 0)
    }
    .encode()
}

#[test]
fn ulaw_voice_gain_and_sequence() {
    let t = Instant::now();
    let peer = a("127.0.0.1:32001");
    let mut cfg = EndpointConfig::new(peer);
    cfg.rx_gain_db = -6.0;
    let mut e = Endpoint::new(cfg);
    // µ-law 0x80 is +32124: halved (−6 dB ≈ ×0.501) after decoding.
    let out = e.handle(&pkt(Kind::VoiceUlaw, 5, true, vec![0x80; 160]), peer, t);
    let f = &received(&out)[0];
    assert_eq!(f.pcm.len(), 320);
    assert_eq!(i16::from_le_bytes([f.pcm[0], f.pcm[1]]), 16100);
    // 6, 7 lost; 9 arrives before 8, so 8 is late and dropped.
    let voice = Packet::voice(0, 0, &[0; 320]);
    for seq in [8u32, 10, 9] {
        let out = e.handle(&Packet { seq, ..voice.clone() }.encode(), peer, t);
        assert_eq!(received(&out).len(), usize::from(seq != 9));
    }
    assert_eq!(e.stats(), Stats { lost: 3, late: 1 });
    // A sender that restarts from 0 is followed, not counted as late.
    assert_eq!(received(&e.handle(&voice.encode(), peer, t)).len(), 1);
    assert_eq!(e.stats().late, 1);
}

#[test]
fn dtmf_both_ways() {
    let t = Instant::now();
    let peer = a("127.0.0.1:32001");
    let mut e = Endpoint::new(EndpointConfig::new(peer));
    // Outside a transmission: a digit frame, then the end of its own stream.
    let out = e.handle(&pkt(Kind::Dtmf, 1, false, vec![b'5']), peer, t);
    let fs = received(&out);
    assert_eq!((fs.len(), fs[0].dtmf, fs[1].last, fs[0].stream_id == fs[1].stream_id), (2, Some('5'), true, true));
    assert!(out.contains(&Output::Event(Event::Dtmf { digit: '5' })));
    // Inside a transmission: the digit belongs to it.
    let v = e.handle(&Packet::voice(2, 0, &[0; 320]).encode(), peer, t);
    let id = received(&v)[0].stream_id;
    let out = e.handle(&pkt(Kind::Dtmf, 3, true, vec![b'#']), peer, t);
    let fs = received(&out);
    assert_eq!((fs.len(), fs[0].stream_id, fs[0].dtmf), (1, id, Some('#')));
    // Not a digit: ignored.
    assert!(e.handle(&pkt(Kind::Dtmf, 4, false, vec![b'x']), peer, t).is_empty());
    // Sending.
    let f = AudioFrame { dtmf: Some('7'), ..Default::default() };
    let Output::Send(_, b) = &e.send_frame(&f, t)[0] else { panic!() };
    let p = Packet::parse(b).unwrap();
    assert_eq!((p.kind, p.payload.as_slice()), (Kind::Dtmf, &b"7"[..]));
}

#[test]
fn tx_gain() {
    let t = Instant::now();
    let peer = a("127.0.0.1:32001");
    let mut cfg = EndpointConfig::new(peer);
    cfg.tx_gain_db = 20.0;
    let mut e = Endpoint::new(cfg);
    let pcm: Vec<u8> = [100i16, -100, 30000].iter().cycle().take(160).flat_map(|s| s.to_le_bytes()).collect();
    let Output::Send(_, b) = &e.send_frame(&AudioFrame { pcm, ..Default::default() }, t)[0] else { panic!() };
    let p = Packet::parse(b).unwrap();
    let s: Vec<i16> = p.payload.chunks(2).take(3).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(s, [1000, -1000, 32767], "×10, saturating");
}
