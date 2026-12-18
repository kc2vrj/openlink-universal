use olu_core::PcmFrame;
use olu_iax2::frame::{cmd, ftype, Frame};
use olu_iax2::frame::format;
use olu_iax2::{Accept, CallState, Dial, Endpoint, EndpointConfig, Event, Output, Peer, Profile, Register, Target};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const A: &str = "127.0.0.1:4570";
const B: &str = "127.0.0.1:4569";

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// Two endpoints wired back to back. `drop` decides which datagrams are lost.
struct Net {
    caller: Endpoint,
    callee: Endpoint,
    t: Instant,
    events: Vec<(char, Event)>,
    audio: Vec<(char, PcmFrame)>,
    sent: Vec<(char, Vec<u8>)>,
    verifies: Vec<(char, SocketAddr, u16, String)>,
}

impl Net {
    fn new(caller: EndpointConfig, callee: EndpointConfig) -> Net {
        let t = Instant::now();
        Net { caller: Endpoint::new(caller, t), callee: Endpoint::new(callee, t), t, events: vec![], audio: vec![], sent: vec![], verifies: vec![] }
    }

    fn deliver(&mut self, mut q: Vec<(char, Output)>, drop: &mut dyn FnMut(char, &[u8]) -> bool) {
        let mut guard = 0;
        while let Some((who, o)) = (!q.is_empty()).then(|| q.remove(0)) {
            guard += 1;
            assert!(guard < 10_000, "delivery loop: last {who} {o:?}");
            match o {
                Output::Send(to, b) => {
                    self.sent.push((who, b.clone()));
                    if drop(who, &b) {
                        continue;
                    }
                    let (next, from) = if who == 'a' { ('b', a(A)) } else { ('a', a(B)) };
                    assert_eq!(to, if who == 'a' { a(B) } else { a(A) });
                    let ep = if next == 'a' { &mut self.caller } else { &mut self.callee };
                    q.extend(ep.handle(&b, from, self.t).into_iter().map(|o| (next, o)));
                }
                Output::Event(e) => self.events.push((who, e)),
                Output::Received(f) => self.audio.push((who, f)),
                Output::Verify { from, src_call, node } => self.verifies.push((who, from, src_call, node)),
            }
        }
    }

    fn step(&mut self, ms: u64, drop: &mut dyn FnMut(char, &[u8]) -> bool) {
        self.t += Duration::from_millis(ms);
        let mut q: Vec<(char, Output)> = self.caller.tick(self.t).into_iter().map(|o| ('a', o)).collect();
        q.extend(self.callee.tick(self.t).into_iter().map(|o| ('b', o)));
        self.deliver(q, drop);
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / 20 {
            self.step(20, &mut |_, _| false);
        }
    }

    fn talk(&mut self, from: char, frames: usize, id: u32) {
        for i in 0..frames {
            let pcm: Vec<u8> = (0..160).flat_map(|n| ((((n + i * 160) as f64 * 0.785).sin() * 8000.0) as i16).to_le_bytes()).collect();
            let f = PcmFrame { stream_id: id, pcm, last: false, src: String::new(), dst: String::new(), dtmf: None };
            let ep = if from == 'a' { &mut self.caller } else { &mut self.callee };
            let q = ep.send_frame(&f, self.t).into_iter().map(|o| (from, o)).collect();
            self.deliver(q, &mut |_, _| false);
            self.step(20, &mut |_, _| false);
        }
        let f = PcmFrame { stream_id: id, pcm: vec![], last: true, src: String::new(), dst: String::new(), dtmf: None };
        let ep = if from == 'a' { &mut self.caller } else { &mut self.callee };
        let q = ep.send_frame(&f, self.t).into_iter().map(|o| (from, o)).collect();
        self.deliver(q, &mut |_, _| false);
        self.run(400);
    }

    fn ups(&self) -> usize {
        self.events.iter().filter(|(_, e)| matches!(e, Event::CallUp { .. })).count()
    }
}

fn allstar(node: &str) -> EndpointConfig {
    EndpointConfig::new(Profile::Allstar, node)
}

fn dial(exten: &str, secret: Option<&str>) -> Dial {
    Dial { peer: Target::Addr(a(B)), user: "radio".into(), secret: secret.map(String::from), exten: exten.into(), context: None, caller: None }
}

fn accept(exten: &str, secret: Option<&str>, from: &[&str]) -> Accept {
    Accept { user: "radio".into(), secret: secret.map(String::from), exten: exten.into(), from: from.iter().map(|s| s.to_string()).collect() }
}

fn texts(net: &Net, who: char) -> Vec<Vec<u8>> {
    net.sent
        .iter()
        .filter(|(w, _)| *w == who)
        .filter_map(|(_, b)| match Frame::parse(b) {
            Some(Frame::Full(f)) if f.ftype == ftype::TEXT => Some(f.payload),
            _ => None,
        })
        .collect()
}

#[test]
fn allstar_link_with_token_and_md5_carries_audio_both_ways() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", Some("s3cret")));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", Some("s3cret"), &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 2, "{:?}", net.events);
    let up = net.caller.calls();
    assert_eq!((up.len(), up[0].state, up[0].remote.as_str(), up[0].format.as_str()), (1, CallState::Up, "1999", "ulaw"));
    assert_eq!(net.callee.calls()[0].remote, "1998");
    // Both sides told the other that voice means keyed.
    assert!(texts(&net, 'a').contains(&b"!NEWKEY1!\0".to_vec()) && texts(&net, 'b').contains(&b"!NEWKEY1!\0".to_vec()));
    // The call token exchange happened: two NEWs, the second with a token.
    let news = net.sent.iter().filter(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.is_iax(cmd::NEW))).count();
    assert_eq!(news, 2);

    net.talk('a', 50, 77);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, _)| *w == 'b').map(|(_, f)| f).collect();
    assert_eq!(got.iter().filter(|f| !f.last).count(), 50);
    assert!(got.last().unwrap().last && got.iter().all(|f| f.src == "1998"));
    // Voice after the first full frame goes as mini frames.
    assert!(net.sent.iter().filter(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Mini(_)))).count() >= 48);

    net.audio.clear();
    net.talk('b', 20, 78);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, _)| *w == 'a').map(|(_, f)| f).collect();
    assert_eq!((got.iter().filter(|f| !f.last).count(), got.last().unwrap().last), (20, true));
}

#[test]
fn audio_survives_g711_within_quantisation() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["*"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let sent: Vec<i16> = (0..160).map(|n| ((n as f64 * 0.785).sin() * 8000.0) as i16).collect();
    net.talk('a', 1, 5);
    let f = &net.audio.iter().find(|(w, f)| *w == 'b' && !f.last).unwrap().1;
    let got: Vec<i16> = f.pcm.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    for (x, y) in sent.iter().zip(&got) {
        assert!((i32::from(*x) - i32::from(*y)).abs() <= 260, "{x} vs {y}");
    }
}

#[test]
fn lost_frames_are_retransmitted() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    // Lose the callee's first ACCEPT and ANSWER.
    let mut lost = 0;
    let mut drop = |who: char, b: &[u8]| {
        let hit = who == 'b' && matches!(Frame::parse(b), Some(Frame::Full(f)) if !f.retransmit && (f.is_iax(cmd::ACCEPT) || f.ftype == ftype::CONTROL));
        if hit {
            lost += 1;
        }
        hit
    };
    for _ in 0..100 {
        net.step(20, &mut drop);
    }
    assert_eq!(lost, 2);
    assert_eq!(net.ups(), 2, "{:?}", net.events);
    assert!(net.sent.iter().any(|(_, b)| matches!(Frame::parse(b), Some(Frame::Full(f)) if f.retransmit)));
}

#[test]
fn rejections() {
    // Wrong secret.
    let mut c = allstar("1998");
    c.dial.push(dial("1999", Some("wrong")));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", Some("right"), &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 0);
    assert!(net.events.iter().any(|(w, e)| *w == 'b' && matches!(e, Event::Rejected { reason, .. } if reason == "authentication failed")));
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallDown { reason, .. } if reason.contains("authentication failed"))));

    // A node that is not on the allow list, and a number we do not answer.
    for (exten, from) in [("1999", "2000"), ("1234", "1998")] {
        let mut c = allstar("1998");
        c.dial.push(dial(exten, None));
        let mut s = allstar("1999");
        s.accept.push(accept("1999", None, &[from]));
        let mut net = Net::new(c, s);
        net.run(200);
        assert_eq!(net.ups(), 0, "{exten} {from}");
        assert!(net.callee.calls().is_empty());
    }

    // AllStar with an empty allow list accepts nobody; plain accepts anyone.
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &[]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 0);
    let mut c = EndpointConfig::new(Profile::Plain, "100");
    c.dial.push(dial("1999", None));
    let mut s = EndpointConfig::new(Profile::Plain, "200");
    s.accept.push(accept("1999", None, &[]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 2);
    assert!(texts(&net, 'a').is_empty(), "the plain profile sends no AllStar text");
}

#[test]
fn hangup_and_redial() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    c.redial = Duration::from_secs(2);
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 2);
    let t = net.t;
    let q = net.callee.shutdown(t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(800);
    assert!(net.callee.is_idle());
    assert!(net.caller.calls().is_empty() && net.callee.calls().is_empty());
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallDown { reason, .. } if reason == "far end asked to disconnect")));
    // Told to disconnect, the caller gave the callee 500 ms to hang up, then hung up itself; the
    // callee, still waiting, never sent a HANGUP of its own.
    assert_eq!((goodbyes(&net, 'a'), goodbyes(&net, 'b')), (vec!["hangup"], vec!["disconnect"]));
    // The callee announced the deliberate drop before hanging up; the caller did not echo it.
    assert!(texts(&net, 'b').contains(&b"!!DISCONNECT!!\0".to_vec()));
    assert!(!texts(&net, 'a').contains(&b"!!DISCONNECT!!\0".to_vec()));
    // The caller dials again after `redial`; the callee no longer dials anyone but still answers.
    net.run(2500);
    assert_eq!(net.ups(), 4);
}

#[test]
fn explicit_keying_when_peer_asks_for_it() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    // The callee behaves like an old node: it sends !NEWKEY! and radio key/unkey.
    let peer_text: Vec<u8> = {
        let call = net.callee.calls()[0].call;
        let caller_call = net.caller.calls()[0].call;
        let f = olu_iax2::frame::FullFrame {
            src_call: call,
            dst_call: caller_call,
            retransmit: false,
            ts: 5000,
            oseq: 0,
            iseq: 0,
            ftype: ftype::TEXT,
            subclass: 0,
            payload: b"!NEWKEY!\0".to_vec(),
        };
        f.encode()
    };
    // Inject with the right sequence numbers by sending it through the callee's own state: easier
    // to check the caller's reply to a well-formed frame built from a fresh parse.
    let Some(Frame::Full(mut f)) = Frame::parse(&peer_text) else { panic!() };
    let last_b = net.sent.iter().rev().find_map(|(w, b)| match Frame::parse(b) {
        Some(Frame::Full(x)) if *w == 'b' && !x.is_unsequenced() => Some(x),
        _ => None,
    });
    let lb = last_b.unwrap();
    f.oseq = lb.oseq.wrapping_add(1);
    f.iseq = lb.iseq;
    let t = net.t;
    let out = net.caller.handle(&f.encode(), a(B), t);
    let replies: Vec<FrameKind> = out.iter().filter_map(kind).collect();
    assert!(replies.contains(&FrameKind::Text(b"!NEWKEY!\0".to_vec())), "{replies:?}");
    // From now on the caller keys and unkeys explicitly.
    let frame = PcmFrame { stream_id: 9, pcm: vec![0; 320], last: false, src: String::new(), dst: String::new(), dtmf: None };
    let out = net.caller.send_frame(&frame, t);
    assert_eq!(out.iter().filter_map(kind).next(), Some(FrameKind::Control(12)));
    let out = net.caller.send_frame(&PcmFrame { pcm: vec![], last: true, ..frame }, t);
    assert_eq!(out.iter().filter_map(kind).next(), Some(FrameKind::Control(13)));
}

#[derive(Debug, PartialEq)]
enum FrameKind {
    Text(Vec<u8>),
    Control(u64),
    Other,
}

fn kind(o: &Output) -> Option<FrameKind> {
    let Output::Send(_, b) = o else { return None };
    match Frame::parse(b)? {
        Frame::Full(f) if f.ftype == ftype::TEXT => Some(FrameKind::Text(f.payload)),
        Frame::Full(f) if f.ftype == ftype::CONTROL => Some(FrameKind::Control(f.subclass)),
        Frame::Full(f) if f.is_iax(cmd::ACK) => None,
        _ => Some(FrameKind::Other),
    }
}

fn goodbyes(net: &Net, who: char) -> Vec<&'static str> {
    net.sent
        .iter()
        .filter(|(w, _)| *w == who)
        .filter_map(|(_, b)| match Frame::parse(b) {
            Some(Frame::Full(f)) if f.ftype == ftype::TEXT && f.payload.starts_with(b"!!DISC") && !f.retransmit => Some("disconnect"),
            Some(Frame::Full(f)) if f.is_iax(cmd::HANGUP) && !f.retransmit => Some("hangup"),
            _ => None,
        })
        .collect()
}

#[test]
fn allstar_shutdown_announces_then_hangs_up_after_a_pause() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let t = net.t;
    let mut deaf = |who: char, b: &[u8]| who == 'b' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.ftype == ftype::TEXT);
    let q = net.callee.shutdown(t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut deaf);
    assert!(!net.callee.is_idle());
    // The caller never gets to read the text (every copy is lost), so it cannot hang up first.
    let mut deaf = |who: char, b: &[u8]| who == 'b' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.ftype == ftype::TEXT);
    for _ in 0..90 {
        net.step(20, &mut deaf);
    }
    assert_eq!(goodbyes(&net, 'b'), ["disconnect"], "no HANGUP within 1.8 s");
    for _ in 0..15 {
        net.step(20, &mut deaf);
    }
    assert_eq!(goodbyes(&net, 'b'), ["disconnect", "hangup"]);
    for _ in 0..600 {
        net.step(20, &mut deaf);
    }
    assert!(net.callee.is_idle(), "the callee gives up on the unacknowledged text");
    assert!(net.callee.calls().is_empty(), "a leaving call is not listed");
}

#[test]
fn plain_profile_hangs_up_at_once() {
    let mut c = EndpointConfig::new(Profile::Plain, "100");
    c.dial.push(dial("1999", None));
    let mut s = EndpointConfig::new(Profile::Plain, "200");
    s.accept.push(accept("1999", None, &[]));
    let mut net = Net::new(c, s);
    net.run(200);
    let t = net.t;
    let q = net.callee.shutdown(t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    assert_eq!(goodbyes(&net, 'b'), ["hangup"]);
    net.run(100);
    assert!(net.callee.is_idle());
}

#[test]
fn vnak_storm_is_damped() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    // Every text from the callee is lost, retransmissions too; the callee then sends more.
    let t = net.t;
    let mut lossy = |who: char, b: &[u8]| who == 'b' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.ftype == ftype::TEXT);
    let q = net.callee.shutdown(t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut lossy);
    let before = net.sent.len();
    for _ in 0..750 {
        net.step(20, &mut lossy);
    }
    // Fifteen seconds of this cost a bounded number of datagrams, not a storm, and the callee
    // gives up after its retries (sent at 0.5, 1.5, 3.5 and 7.5 s; abandoned at 11.5 s).
    assert!(net.sent.len() - before < 120, "{} datagrams", net.sent.len() - before);
    assert!(net.callee.is_idle(), "the callee gives up after its retries");
}

#[test]
fn allstar_peer_that_reads_disconnect_hangs_up_first() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let t = net.t;
    let q = net.callee.shutdown(t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(800);
    // The caller read the text and hung up; the callee never needed its own HANGUP, and reports
    // the call down once.
    assert_eq!(goodbyes(&net, 'b'), ["disconnect"]);
    assert_eq!(net.events.iter().filter(|(w, e)| *w == 'b' && matches!(e, Event::CallDown { .. })).count(), 1);
    assert!(net.callee.is_idle() && net.caller.calls().is_empty());
}

/// Talk from the caller with adjacent voice packets swapped on the wire; return the level of
/// each frame the callee passed on (each sent frame is a distinct, rising DC level).
fn talk_swapped(jitter: Duration) -> Vec<i16> {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    s.jitter = jitter;
    let mut net = Net::new(c, s);
    net.run(200);
    let mut held: Option<(char, Output)> = None;
    for i in 0..40i16 {
        let pcm: Vec<u8> = (0..160).flat_map(|_| (i * 300 - 6000).to_le_bytes()).collect();
        let f = PcmFrame { stream_id: 5, pcm, last: false, src: String::new(), dst: String::new(), dtmf: None };
        let mut q: Vec<(char, Output)> = net.caller.send_frame(&f, net.t).into_iter().map(|o| ('a', o)).collect();
        // From the third frame on (all mini frames), hold every even frame back one slot.
        if i >= 2 && i % 2 == 0 {
            held = q.pop();
        } else if let Some(h) = held.take() {
            q.push(h);
        }
        net.deliver(q, &mut |_, _| false);
        net.step(20, &mut |_, _| false);
    }
    net.run(400);
    net.audio
        .iter()
        .filter(|(w, f)| *w == 'b' && !f.last)
        .map(|(_, f)| i16::from_le_bytes([f.pcm[160], f.pcm[161]]))
        .collect()
}

#[test]
fn jitter_buffer_restores_order() {
    let levels = talk_swapped(Duration::from_millis(60));
    assert_eq!(levels.len(), 40, "{levels:?}");
    assert!(levels.windows(2).all(|w| w[0] < w[1]), "in order: {levels:?}");
    let raw = talk_swapped(Duration::ZERO);
    assert_eq!(raw.len(), 40);
    assert!(raw.windows(2).any(|w| w[0] > w[1]), "without the buffer, arrival order: {raw:?}");
}

/// 'a' (at A) registers as "alice" with 'b' (at B); 'b' calls whoever registered as alice.
fn registering(secret: &str, user: &str) -> Net {
    let mut c = EndpointConfig::new(Profile::Plain, "100");
    c.register.push(Register { server: a(B), user: user.into(), secret: secret.into(), refresh: 60 });
    c.accept.push(Accept { user: "olu".into(), secret: None, exten: "700".into(), from: vec![] });
    let mut s = EndpointConfig::new(Profile::Plain, "200");
    s.peers.push(Peer { user: "alice".into(), secret: "pw".into() });
    s.dial.push(Dial { peer: Target::Registered("alice".into()), user: "olu".into(), secret: None, exten: "700".into(), context: None, caller: None });
    Net::new(c, s)
}

fn count(net: &Net, who: char, f: impl Fn(&Event) -> bool) -> usize {
    net.events.iter().filter(|(w, e)| *w == who && f(e)).count()
}

#[test]
fn registration_lets_the_registrar_call_the_peer() {
    let mut net = registering("pw", "alice");
    net.run(200);
    assert!(net.events.contains(&('b', Event::PeerRegistered { user: "alice".into(), peer: A.into(), refresh: 60 })), "{:?}", net.events);
    assert!(net.events.contains(&('a', Event::Registered { server: B.into(), user: "alice".into(), refresh: 60, apparent: Some(A.into()) })), "{:?}", net.events);
    // Token, challenge and answer: REGREQ, REGREQ + token, REGREQ + MD5.
    let reqs = net.sent.iter().filter(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.is_iax(cmd::REGREQ))).count();
    assert_eq!(reqs, 3);
    let r = net.caller.registrations();
    assert!(r[0].registered && r[0].refresh == 60);
    assert_eq!(net.callee.registered_peers(net.t)[0].peer, A);
    // The registrar's dial to alice goes to the address she registered from.
    net.run(1500);
    assert_eq!(net.ups(), 2, "{:?}", net.events);
    assert_eq!(net.caller.calls()[0].remote, "200");
    net.talk('b', 10, 9);
    assert_eq!(net.audio.iter().filter(|(w, f)| *w == 'a' && !f.last).count(), 10);
    // Registration transactions are not calls.
    assert_eq!((net.caller.calls().len(), net.callee.calls().len()), (1, 1));
}

#[test]
fn registration_refused() {
    let mut net = registering("wrong", "alice");
    net.run(400);
    assert_eq!(count(&net, 'a', |e| matches!(e, Event::RegistrationFailed { reason, .. } if reason.contains("authentication failed"))), 1, "{:?}", net.events);
    assert!(net.callee.registered_peers(net.t).is_empty() && net.caller.is_idle() && net.callee.is_idle());
    // Tried again after the redial interval.
    net.run(10_000);
    assert_eq!(count(&net, 'a', |e| matches!(e, Event::RegistrationFailed { .. })), 2);
    assert_eq!(net.ups(), 0);

    let mut net = registering("pw", "mallory");
    net.run(400);
    assert_eq!(count(&net, 'a', |e| matches!(e, Event::RegistrationFailed { reason, .. } if reason.contains("no such peer"))), 1, "{:?}", net.events);
}

#[test]
fn registration_refreshes_and_expires() {
    let mut net = registering("pw", "alice");
    net.run(200);
    // Refreshed at 5/6 of the 60 s granted.
    net.run(49_000);
    assert_eq!(count(&net, 'b', |e| matches!(e, Event::PeerRegistered { .. })), 1);
    net.run(2_000);
    assert_eq!(count(&net, 'b', |e| matches!(e, Event::PeerRegistered { .. })), 2);
    // Alice falls silent (from 51.2 s): the refresh at ~50.2 s lapses 10 s after its 60 s period.
    let mut silent = |who: char, _: &[u8]| who == 'a';
    for _ in 0..(68_000 / 20) {
        net.step(20, &mut silent);
    }
    assert_eq!(count(&net, 'b', |e| matches!(e, Event::PeerUnregistered { .. })), 0);
    for _ in 0..(2_000 / 20) {
        net.step(20, &mut silent);
    }
    assert!(net.events.contains(&('b', Event::PeerUnregistered { user: "alice".into(), reason: "expired".into() })));
    assert!(net.callee.registered_peers(net.t).is_empty());
}

#[test]
fn shutdown_releases_registration() {
    let mut net = registering("pw", "alice");
    net.run(1500);
    assert_eq!(net.ups(), 2);
    let t = net.t;
    let q = net.caller.shutdown(t).into_iter().map(|o| ('a', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(1000);
    assert!(net.events.contains(&('b', Event::PeerUnregistered { user: "alice".into(), reason: "released".into() })), "{:?}", net.events);
    assert!(net.caller.is_idle());
    assert!(net.sent.iter().any(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.is_iax(cmd::REGREL))));
}

#[test]
fn gsm_call_negotiated_and_carries_audio() {
    // The caller prefers GSM; the callee takes µ-law or GSM.
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    c.formats = vec![format::GSM, format::ULAW];
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["*"]));
    s.formats = vec![format::ULAW, format::GSM];
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!((net.caller.calls()[0].format.as_str(), net.callee.calls()[0].format.as_str()), ("gsm", "gsm"));
    net.talk('a', 50, 6);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, f)| *w == 'b' && !f.last).map(|(_, f)| f).collect();
    assert_eq!(got.len(), 50);
    // Each GSM voice frame is one 33-byte frame.
    assert!(net.sent.iter().any(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Mini(m)) if m.payload.len() == 33)));
    // The decoded tone has the sender's level (the talk() tone is a 1 kHz sine at 8000 peak).
    let tail: Vec<f64> = got[25..].iter().flat_map(|f| f.pcm.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f64)).collect();
    let rms = (tail.iter().map(|x| x * x).sum::<f64>() / tail.len() as f64).sqrt();
    assert!((4000.0..8000.0).contains(&rms), "rms {rms}");
}

#[test]
fn no_common_codec_is_refused() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    c.formats = vec![format::GSM];
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["*"]));
    s.formats = vec![format::ULAW];
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 0);
    assert!(net.events.iter().any(|(w, e)| *w == 'b' && matches!(e, Event::Rejected { reason, .. } if reason == "no common codec")), "{:?}", net.events);
}

#[test]
fn slow_source_timestamps_follow_the_clock() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["*"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let before = net.sent.len();
    // 40 frames, one every 30 ms instead of 20.
    for _ in 0..40 {
        let f = PcmFrame { stream_id: 3, pcm: vec![0x10; 320], last: false, src: String::new(), dst: String::new(), dtmf: None };
        let q = net.caller.send_frame(&f, net.t).into_iter().map(|o| ('a', o)).collect();
        net.deliver(q, &mut |_, _| false);
        net.step(30, &mut |_, _| false);
    }
    let ts: Vec<u32> = net.sent[before..]
        .iter()
        .filter(|(w, _)| *w == 'a')
        .filter_map(|(_, b)| match Frame::parse(b) {
            Some(Frame::Full(f)) if f.ftype == ftype::VOICE && !f.retransmit => Some(f.ts),
            Some(Frame::Mini(m)) => Some(u32::from(m.ts)),
            _ => None,
        })
        .collect();
    assert_eq!(ts.len(), 40);
    // Never backwards, and the span follows the 1170 ms that passed, not 39 × 20 ms: at most
    // 40 ms + 10 frames behind (each 10 ms late) before catching up.
    assert!(ts.windows(2).all(|w| (w[1] & 0xFFFF) > (w[0] & 0xFFFF) || w[1] > w[0]), "{ts:?}");
    let span = (ts[39].wrapping_sub(ts[0])) & 0xFFFF;
    assert!((1020..=1170).contains(&span), "span {span}: {ts:?}");
    // The far end gets every frame. Catch-up gaps longer than its fill limit rebase its
    // timeline rather than being played as silence.
    net.run(400);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, f)| *w == 'b' && !f.last).map(|(_, f)| f).collect();
    let voiced = got.iter().flat_map(|f| f.pcm.chunks(2)).filter(|s| s != &[0, 0]).count();
    assert_eq!(voiced, 40 * 160);
    assert!((40..=60).contains(&got.len()), "{} frames of 20 ms for 1.17 s", got.len());
}

#[test]
fn a_late_frame_is_not_a_slow_source() {
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["*"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let before = net.sent.len();
    // 20 ms frames, but frame 10 comes 80 ms late and the three after it at once.
    let f = PcmFrame { stream_id: 4, pcm: vec![0x10; 320], last: false, src: String::new(), dst: String::new(), dtmf: None };
    for k in 0..30 {
        let q = net.caller.send_frame(&f, net.t).into_iter().map(|o| ('a', o)).collect();
        net.deliver(q, &mut |_, _| false);
        let wait = match k {
            9 => 80,
            10..=12 => 0,
            _ => 20,
        };
        net.step(wait, &mut |_, _| false);
    }
    let ts: Vec<u32> = net.sent[before..]
        .iter()
        .filter(|(w, _)| *w == 'a')
        .filter_map(|(_, b)| match Frame::parse(b) {
            Some(Frame::Full(f)) if f.ftype == ftype::VOICE && !f.retransmit => Some(f.ts),
            Some(Frame::Mini(m)) => Some(u32::from(m.ts)),
            _ => None,
        })
        .collect();
    assert_eq!(ts.len(), 30);
    // Every step 20 ms: no jump the far end would fill with a made-up frame.
    assert!(ts.windows(2).all(|w| (w[1].wrapping_sub(w[0]) & 0xFFFF) == 20), "{ts:?}");
}

fn digits(net: &Net, who: char) -> Vec<(u32, char, bool)> {
    net.audio.iter().filter(|(w, _)| *w == who).filter_map(|(_, f)| f.dtmf.map(|d| (f.stream_id, d, false)).or(f.last.then_some((f.stream_id, ' ', true)))).collect()
}

#[test]
fn dtmf_plain_and_allstar() {
    // Plain: DTMF frames.
    let mut c = EndpointConfig::new(Profile::Plain, "100");
    c.dial.push(Dial { peer: Target::Addr(a(B)), user: "u".into(), secret: None, exten: "5".into(), context: None, caller: None });
    let mut s = EndpointConfig::new(Profile::Plain, "200");
    s.accept.push(Accept { user: "u".into(), secret: None, exten: "5".into(), from: vec![] });
    let mut net = Net::new(c, s);
    net.run(200);
    for d in ['1', '#', 'x'] {
        let q = net.caller.send_frame(&PcmFrame { dtmf: Some(d), ..Default::default() }, net.t).into_iter().map(|o| ('a', o)).collect();
        net.deliver(q, &mut |_, _| false);
    }
    assert!(net.sent.iter().any(|(w, b)| *w == 'a' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.ftype == ftype::DTMF && f.subclass == u64::from(b'#'))));
    // Each digit outside a transmission arrives as its own short stream; 'x' is not a digit.
    let got = digits(&net, 'b');
    assert_eq!(got.iter().map(|g| g.1).collect::<String>(), "1 # ");
    assert!(got[0].0 == got[1].0 && got[1].2 && got[0].0 != got[2].0);
    assert!(net.events.contains(&('b', Event::Dtmf { remote: "100".into(), digit: '#' })));

    // AllStar: `D <to> <from> <n> <digit>` texts, addressed to the far node.
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    let mut net = Net::new(c, s);
    net.run(200);
    for d in ['*', '9'] {
        let q = net.caller.send_frame(&PcmFrame { dtmf: Some(d), ..Default::default() }, net.t).into_iter().map(|o| ('a', o)).collect();
        net.deliver(q, &mut |_, _| false);
    }
    assert!(texts(&net, 'a').contains(&b"D 1999 1998 2 9\0".to_vec()), "{:?}", texts(&net, 'a').iter().map(|t| String::from_utf8_lossy(t).to_string()).collect::<Vec<_>>());
    assert_eq!(digits(&net, 'b').iter().filter(|g| !g.2).map(|g| g.1).collect::<String>(), "*9");
    // During a transmission, a digit joins it; a digit for another node is not ours.
    let pcm = PcmFrame { stream_id: 4, pcm: vec![0; 320], ..Default::default() };
    let q = net.callee.send_frame(&pcm, net.t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(100);
    let id = net.audio.iter().find(|(w, f)| *w == 'a' && !f.pcm.is_empty()).unwrap().1.stream_id;
    let q = net.callee.send_frame(&PcmFrame { dtmf: Some('5'), ..Default::default() }, net.t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    assert!(net.audio.iter().any(|(w, f)| *w == 'a' && f.dtmf == Some('5') && f.stream_id == id));
}

#[test]
fn virtual_nodes() {
    // 'a' is nodes 1998 and 1997, each linked to a different node of 'b' (1999, 1996).
    let mut c = allstar("1998");
    c.dial.push(dial("1999", None));
    c.dial.push(Dial { caller: Some("1997".into()), ..dial("1996", None) });
    let mut s = allstar("1999");
    s.accept.push(accept("1999", None, &["1998"]));
    s.accept.push(accept("1996", None, &["1997"]));
    let mut net = Net::new(c, s);
    net.run(200);
    let mut links: Vec<(String, String)> = net.callee.calls().into_iter().map(|c| (c.local_node, c.remote)).collect();
    links.sort();
    assert_eq!(links, [("1996".to_string(), "1997".to_string()), ("1999".into(), "1998".into())]);
    // Audio for node 1997 goes only on 1997's link, and arrives tagged with the far node.
    let f = PcmFrame { stream_id: 8, pcm: vec![0; 320], ..Default::default() };
    let q = net.caller.send_frame_to(Some("1997"), &f, net.t).into_iter().map(|o| ('a', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(200);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, f)| *w == 'b' && !f.last).map(|(_, f)| f).collect();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].dst.as_str(), got[0].src.as_str()), ("1996", "1997"));
    // The same node may not link twice to one far node, but node 1997 linking to 1999 is
    // refused only by 1999's allow list.
    let mut c2 = allstar("1997");
    c2.dial.push(dial("1999", None));
    let mut s2 = allstar("1999");
    s2.accept.push(accept("1999", None, &["1998"]));
    let mut n2 = Net::new(c2, s2);
    n2.run(200);
    assert!(n2.events.iter().any(|(w, e)| *w == 'b' && matches!(e, Event::Rejected { reason, .. } if reason == "caller not allowed")));
}

#[test]
fn repeated_bad_secrets_lock_the_address_out() {
    let mut net = registering("wrong", "alice");
    // Retries every redial interval; the registrar stops answering after MAX_AUTH_FAILURES.
    net.run(150_000);
    let refused = count(&net, 'a', |e| matches!(e, Event::RegistrationFailed { reason, .. } if reason.contains("authentication failed")));
    assert_eq!(refused, olu_iax2::endpoint::MAX_AUTH_FAILURES as usize, "{:?}", net.events);
    assert_eq!(count(&net, 'b', |e| matches!(e, Event::Rejected { reason, .. } if reason.contains("locked out"))), 1, "{:?}", net.events);
    // Later attempts get no answer at all (they time out at the client).
    assert!(count(&net, 'a', |e| matches!(e, Event::RegistrationFailed { .. })) > refused);
    assert!(net.callee.registered_peers(net.t).is_empty());
}

/// An AllStarLink 3 node that sends a transmission as mini frames only (no full voice frame
/// first), with timestamps far from where the call's full frames left them.
#[test]
fn transmission_of_mini_frames_only() {
    let mut c = allstar("1999");
    c.dial.push(dial("41002", None));
    let mut s = allstar("41002");
    s.accept.push(accept("41002", None, &["1999"]));
    let mut net = Net::new(c, s);
    net.run(200);
    assert_eq!(net.ups(), 2, "{:?}", net.events);
    let node_call = net.callee.calls()[0].call;
    net.run(60_000);
    net.audio.clear();
    for i in 0..100u16 {
        let pcm: Vec<u8> = (0..160).map(|n| (n as u8).wrapping_mul(3)).collect();
        let m = olu_iax2::frame::MiniFrame { src_call: node_call, ts: 3640 + i * 20, payload: pcm };
        let out: Vec<(char, Output)> = net.caller.handle(&m.encode(), a(B), net.t).into_iter().map(|o| ('a', o)).collect();
        net.deliver(out, &mut |_, _| false);
        net.step(20, &mut |_, _| false);
    }
    net.run(2000);
    let got: Vec<&PcmFrame> = net.audio.iter().filter(|(w, _)| *w == 'a').map(|(_, f)| f).collect();
    eprintln!("jitter {:?}", net.caller.calls()[0].jitter);
    assert!(got.iter().filter(|f| !f.last).count() >= 95, "{} frames", got.len());
    assert!(got.last().unwrap().last);
}

// ----- Hub support -----

fn hub_pair() -> Net {
    let mut c = allstar("41002");
    c.dial.push(dial("41001", None));
    let mut s = allstar("41001");
    s.accept.push(accept("41001", None, &["*"]));
    s.verify_callers = true;
    Net::new(c, s)
}

fn answer(net: &mut Net, result: Result<(), String>) {
    let (_, from, src, _) = net.verifies.last().cloned().expect("a verify request");
    let t = net.t;
    let q = net.callee.verified(from, src, result, t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
}

fn rejected(net: &Net, who: char, why: &str) -> bool {
    net.events.iter().any(|(w, e)| *w == who && matches!(e, Event::Rejected { reason, .. } if reason == why))
}

#[test]
fn verify_parks_then_accepts() {
    let mut net = hub_pair();
    net.run(200);
    assert_eq!(net.ups(), 0);
    assert_eq!(net.verifies.len(), 1);
    assert_eq!((net.verifies[0].0, net.verifies[0].1, net.verifies[0].3.as_str()), ('b', a(A), "41002"));
    answer(&mut net, Ok(()));
    net.run(200);
    assert_eq!(net.ups(), 2, "{:?}", net.events);
}

#[test]
fn verify_failure_rejects_with_reason() {
    let mut net = hub_pair();
    net.run(200);
    answer(&mut net, Err("address does not match node 41002".into()));
    net.run(200);
    assert_eq!(net.ups(), 0);
    assert!(rejected(&net, 'b', "address does not match node 41002"), "{:?}", net.events);
}

#[test]
fn verify_times_out_after_3s() {
    let mut net = hub_pair();
    net.run(2800);
    assert!(!rejected(&net, 'b', "node lookup timed out"));
    net.run(400);
    assert!(rejected(&net, 'b', "node lookup timed out"), "{:?}", net.events);
    assert_eq!(net.ups(), 0);
}

#[test]
fn retransmitted_new_while_verifying_is_ignored() {
    let mut net = hub_pair();
    net.run(2000);
    assert_eq!(net.verifies.len(), 1, "{:?}", net.verifies);
    assert!(net.callee.calls().is_empty());
}

#[test]
fn without_verification_callers_are_answered_at_once() {
    let mut net = hub_pair();
    net.callee = Endpoint::new({ let mut s = allstar("41001"); s.accept.push(accept("41001", None, &["*"])); s }, net.t);
    net.run(200);
    assert!(net.verifies.is_empty());
    assert_eq!(net.ups(), 2);
}

#[test]
fn send_to_remote_reaches_only_that_node() {
    let mut net = hub_pair();
    net.run(200);
    answer(&mut net, Ok(()));
    net.run(200);
    let pcm: Vec<u8> = (0..320).map(|i| (i % 7) as u8).collect();
    let f = PcmFrame { stream_id: 9, pcm, last: false, src: String::new(), dst: String::new(), dtmf: None };
    let t = net.t;
    let none = net.callee.send_frame_to_remote("4444", &f, t);
    assert!(none.is_empty());
    let some: Vec<(char, Output)> = net.callee.send_frame_to_remote("41002", &f, t).into_iter().map(|o| ('b', o)).collect();
    assert_eq!(some.len(), 1);
    net.deliver(some, &mut |_, _| false);
    net.run(200);
    assert!(net.audio.iter().any(|(w, f)| *w == 'a' && !f.last && f.src == "41001"));
}

#[test]
fn link_and_unlink_at_runtime() {
    let mut s = allstar("41001");
    s.accept.push(accept("41001", None, &["*"]));
    let mut net = Net::new(allstar("41002"), s);
    net.run(200);
    assert_eq!(net.ups(), 0);
    let t = net.t;
    net.caller.link(dial("41001", None), t);
    net.caller.link(dial("41001", None), t);
    net.run(300);
    assert_eq!(net.ups(), 2);
    assert_eq!(net.caller.calls().len(), 1);
    let q = net.caller.unlink("41001", t).into_iter().map(|o| ('a', o)).collect();
    net.deliver(q, &mut |_, _| false);
    net.run(25_000);
    assert!(net.caller.calls().is_empty() && net.callee.calls().is_empty());
    assert_eq!(net.ups(), 2, "redialled after unlink: {:?}", net.events);
}

#[test]
fn text_reaches_far_end_as_event() {
    let mut net = hub_pair();
    net.run(200);
    answer(&mut net, Ok(()));
    net.run(200);
    let t = net.t;
    let q = net.callee.send_text(None, "L T1999,T2000", t).into_iter().map(|o| ('b', o)).collect();
    net.deliver(q, &mut |_, _| false);
    let q = net.caller.send_text(Some("41001"), "K? * 41002 0 0", t).into_iter().map(|o| ('a', o)).collect();
    net.deliver(q, &mut |_, _| false);
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::Text { remote, text } if remote == "41001" && text == "L T1999,T2000")), "{:?}", net.events);
    assert!(net.events.iter().any(|(w, e)| *w == 'b' && matches!(e, Event::Text { text, .. } if text == "K? * 41002 0 0")));
    assert!(net.callee.send_text(Some("7"), "x", t).is_empty());
}

#[test]
fn relink_updates_address() {
    let mut s = allstar("41001");
    s.accept.push(accept("41001", None, &["*"]));
    let mut net = Net::new(allstar("41002"), s);
    let t = net.t;
    let mut old = dial("41001", None);
    old.peer = Target::Addr(a("127.0.0.1:9"));
    net.caller.link(old, t);
    // Looked up again: the node moved (here, to where the callee is).
    net.caller.link(dial("41001", None), t);
    net.run(300);
    assert_eq!(net.ups(), 2);
}

fn raw_new(src_call: u16, caller: &str) -> Vec<u8> {
    use olu_iax2::frame::{ie, FullFrame, Ies};
    let payload = Ies::default().u16(ie::VERSION, 2).str(ie::USERNAME, "radio").str(ie::CALLED_NUMBER, "41001").str(ie::CALLING_NUMBER, caller).u32(ie::FORMAT, format::ULAW as u32).u32(ie::CAPABILITY, format::ULAW as u32).encode();
    FullFrame { src_call, dst_call: 0, retransmit: false, ts: 0, oseq: 0, iseq: 0, ftype: ftype::IAX, subclass: u64::from(cmd::NEW), payload }.encode()
}

#[test]
fn verify_parks_are_capped_per_address() {
    let mut s = allstar("41001");
    s.accept.push(accept("41001", None, &["*"]));
    s.verify_callers = true;
    s.require_calltoken = false;
    let t = Instant::now();
    let mut ep = Endpoint::new(s, t);
    let mut parked = 0;
    for i in 1..=40u16 {
        parked += ep.handle(&raw_new(i, &format!("{}", 4000 + i)), a(A), t).iter().filter(|o| matches!(o, Output::Verify { .. })).count();
    }
    assert_eq!(parked, olu_iax2::endpoint::MAX_CALLS_PER_ADDRESS);
    // Another address still gets in.
    assert!(ep.handle(&raw_new(1, "5001"), a("127.0.0.2:4569"), t).iter().any(|o| matches!(o, Output::Verify { .. })));
}

#[test]
fn parked_calls_are_listed_for_a_new_owner() {
    let mut net = hub_pair();
    net.run(200);
    let p = net.callee.pending_verifications();
    assert_eq!(p.len(), 1);
    assert_eq!((p[0].0, p[0].2.as_str()), (a(A), "41002"));
    answer(&mut net, Ok(()));
    assert!(net.callee.pending_verifications().is_empty());
}

#[test]
fn a_kept_link_is_not_redialled_while_the_node_is_linked_in() {
    // 'a' keeps 1999 linked, but cannot reach it (NAT); 1999 links in from its side instead.
    let mut ca = allstar("1998");
    ca.dial.push(dial("1999", None));
    ca.accept.push(accept("1998", None, &["1999"]));
    let mut cb = allstar("1999");
    cb.dial.push(Dial { peer: Target::Addr(a(A)), user: "radio".into(), secret: None, exten: "1998".into(), context: None, caller: None });
    let mut net = Net::new(ca, cb);
    let mut unreachable = |who: char, b: &[u8]| who == 'a' && matches!(Frame::parse(b), Some(Frame::Full(f)) if f.is_iax(cmd::NEW));
    for _ in 0..100 {
        net.step(20, &mut unreachable);
    }
    assert!(net.caller.calls().iter().any(|c| c.remote == "1999" && c.state == CallState::Up && c.inbound), "1999 did not link in");
    // Calls 'a' started (a NEW's source call number), not retransmissions of one.
    let started = |net: &Net| {
        let mut v: Vec<u16> = net.sent.iter().filter(|(w, _)| *w == 'a').filter_map(|(_, b)| match Frame::parse(b) {
            Some(Frame::Full(f)) if f.is_iax(cmd::NEW) => Some(f.src_call),
            _ => None,
        }).collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    };
    let before = started(&net);
    for _ in 0..3000 {
        net.step(20, &mut unreachable);
    }
    assert_eq!(started(&net), before, "redialled 1999 while it was linked in");
    assert!(net.caller.calls().iter().any(|c| c.remote == "1999" && c.state == CallState::Up));
}

fn plain_pair() -> Net {
    let c = EndpointConfig::new(Profile::Plain, "100");
    let mut s = EndpointConfig::new(Profile::Plain, "200");
    s.accept.push(accept("8000", Some("pagesecret"), &[]));
    Net::new(c, s)
}

fn is_answer(b: &[u8]) -> bool {
    matches!(Frame::parse(b), Some(Frame::Full(f)) if f.ftype == ftype::CONTROL && f.subclass == u64::from(olu_iax2::frame::control::ANSWER))
}

/// Calls the caller placed: distinct call numbers in its NEWs (the call-token exchange sends a
/// NEW twice for one call).
fn news(net: &Net) -> usize {
    let mut calls: Vec<u16> = net.sent.iter().filter(|(w, _)| *w == 'a').filter_map(|(_, b)| match Frame::parse(b) {
        Some(Frame::Full(f)) if f.is_iax(cmd::NEW) => Some(f.src_call),
        _ => None,
    }).collect();
    calls.sort_unstable();
    calls.dedup();
    calls.len()
}

#[test]
fn one_shot_call_is_answered_and_hung_up() {
    let mut net = plain_pair();
    let t = net.t;
    let (call, out) = net.caller.place_call(dial("8000", Some("pagesecret")), Duration::from_secs(45), t).expect("placed");
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(200);
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallUp { call: c, .. } if *c == call)));
    let f = PcmFrame { stream_id: 1, pcm: vec![0; 320], ..Default::default() };
    let before = net.audio.len();
    let t = net.t;
    let out = net.caller.send_frame_on(call, &f, t);
    assert_eq!(out.len(), 1);
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(200);
    assert!(net.audio.len() > before, "the far end heard it");
    let t = net.t;
    let out = net.caller.hangup(call, "done", t);
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(30_000);
    assert!(net.caller.calls().is_empty() && net.callee.calls().is_empty());
    assert_eq!(news(&net), 1, "never redialled");
}

#[test]
fn one_shot_call_gives_up_after_ring() {
    let mut net = plain_pair();
    let t = net.t;
    let (call, out) = net.caller.place_call(dial("8000", Some("pagesecret")), Duration::from_secs(5), t).expect("placed");
    // The far end accepts but nobody answers.
    let mut ring = |w: char, b: &[u8]| w == 'b' && is_answer(b);
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut ring);
    for _ in 0..(4_800 / 20) {
        net.step(20, &mut ring);
    }
    assert!(!net.events.iter().any(|(_, e)| matches!(e, Event::CallDown { .. })), "still ringing at 4.8 s");
    assert_eq!(net.caller.calls()[0].state, CallState::Accepted);
    for _ in 0..(400 / 20) {
        net.step(20, &mut ring);
    }
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallDown { call: c, reason, .. } if *c == call && reason == "no answer")));
    net.run(30_000);
    assert!(net.caller.calls().is_empty());
    assert_eq!(news(&net), 1, "never redialled");
}

#[test]
fn one_shot_rejected_is_reported_and_not_redialled() {
    let mut net = plain_pair();
    let t = net.t;
    let (call, out) = net.caller.place_call(dial("8000", Some("wrong")), Duration::from_secs(45), t).expect("placed");
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(30_000);
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallDown { call: c, reason, .. } if *c == call && reason.starts_with("rejected"))));
    assert_eq!(news(&net), 1, "never redialled");
    assert!(net.caller.calls().is_empty());
}

#[test]
fn send_frame_on_a_ringing_call_sends_nothing() {
    let mut net = plain_pair();
    let t = net.t;
    let (call, out) = net.caller.place_call(dial("8000", Some("pagesecret")), Duration::from_secs(45), t).expect("placed");
    let mut ring = |w: char, b: &[u8]| w == 'b' && is_answer(b);
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut ring);
    net.step(20, &mut ring);
    let f = PcmFrame { stream_id: 1, pcm: vec![0; 320], ..Default::default() };
    let t = net.t;
    assert!(net.caller.send_frame_on(call, &f, t).is_empty());
}

#[test]
fn placed_calls_are_hung_up_on_request() {
    let mut net = plain_pair();
    let t = net.t;
    let (call, out) = net.caller.place_call(dial("8000", Some("pagesecret")), Duration::from_secs(45), t).expect("placed");
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(200);
    assert_eq!(net.caller.calls()[0].state, CallState::Up);
    let t = net.t;
    let out = net.caller.hangup_placed("restarted", t);
    net.deliver(out.into_iter().map(|o| ('a', o)).collect(), &mut |_, _| false);
    net.run(2000);
    assert!(net.events.iter().any(|(w, e)| *w == 'a' && matches!(e, Event::CallDown { call: c, reason, .. } if *c == call && reason == "restarted")));
    assert!(net.caller.calls().is_empty() && net.callee.calls().is_empty());
}

#[test]
fn one_shot_to_an_unregistered_peer_is_an_error() {
    let mut net = plain_pair();
    let mut d = dial("8000", None);
    d.peer = Target::Registered("nobody".into());
    let t = net.t;
    assert!(net.caller.place_call(d, Duration::from_secs(45), t).is_err());
}
