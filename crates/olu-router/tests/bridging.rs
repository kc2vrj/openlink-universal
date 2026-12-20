//! Router bridging scenarios.

use olu_core::Slot;
use olu_dmr::fec::emb;
use olu_dmr::hbp::Dmrd;
use olu_dmr::lc::{read_full, write_full, Lc, LcKind, LC_OPT_GROUP};
use olu_router::*;
use std::time::{Duration, Instant};

fn sys(name: &str, kind: SystemKind, unit: bool) -> SystemSpec {
    SystemSpec { name: name.into(), kind, group_hangtime: Duration::from_secs(5), unit }
}

fn rule(system: &str, ts: u8, tgid: u32, active: bool, tt: TimerType, on: &[u32], off: &[u32]) -> RuleSpec {
    RuleSpec { system: system.into(), ts, tgid, active, timeout_secs: 120, timer_type: tt, on: on.to_vec(), off: off.to_vec(), reset: vec![] }
}

/// One call as HBP frames: voice header, bursts A-F, terminator.
fn call(src: u32, dst: u32, slot: Slot, stream: u32, private: bool) -> Vec<Dmrd> {
    let slot_bit = if slot == Slot::Two { 0x80 } else { 0 };
    let pv = if private { 0x40 } else { 0 };
    let opts = if private { [0x03, 0, 0] } else { LC_OPT_GROUP };
    let lc = Lc::new(opts, dst, src);
    let mut v = Vec::new();
    let mut hdr = [0u8; 33];
    write_full(&lc, LcKind::Header, &mut hdr);
    v.push(Dmrd { seq: 0, src, dst, peer_id: 1, bits: slot_bit | pv | 0x21, stream_id: stream, payload: hdr, ber: None, rssi: None });
    let frags = emb::encode(&lc.0);
    for n in 0..6u8 {
        let mut p = [0x55u8; 33];
        let bits = if n == 0 { 0x10 } else { n };
        if (1..=4).contains(&n) {
            emb::insert(&mut p, &frags[(n - 1) as usize]);
        }
        v.push(Dmrd { seq: n + 1, src, dst, peer_id: 1, bits: slot_bit | pv | bits, stream_id: stream, payload: p, ber: None, rssi: None });
    }
    let mut term = [0u8; 33];
    write_full(&lc, LcKind::Terminator, &mut term);
    v.push(Dmrd { seq: 7, src, dst, peer_id: 1, bits: slot_bit | pv | 0x22, stream_id: stream, payload: term, ber: None, rssi: None });
    v
}

fn run(r: &mut Router, from: &str, frames: &[Dmrd], t: Instant) -> Vec<Routed> {
    frames.iter().enumerate().flat_map(|(i, f)| r.route(from, f, t + Duration::from_millis(60 * i as u64))).collect()
}

fn two_systems() -> Router {
    Router::new(
        vec![sys("MASTER-1", SystemKind::Hbp, false), sys("CLIENT-1", SystemKind::Hbp, false)],
        vec![BridgeSpec {
            name: "WORLDWIDE".into(),
            rules: vec![
                rule("MASTER-1", 1, 1, true, TimerType::None, &[], &[]),
                rule("CLIENT-1", 2, 3100, true, TimerType::None, &[], &[]),
            ],
        }],
        Instant::now(),
    )
    .unwrap()
}

#[test]
fn bridges_with_tg_and_slot_rewrite_including_link_control() {
    let mut r = two_systems();
    let t = Instant::now();
    let out = run(&mut r, "MASTER-1", &call(3_120_101, 1, Slot::One, 10, false), t);
    assert_eq!(out.len(), 8, "every frame of the call is bridged");
    for o in &out {
        assert_eq!(o.system, "CLIENT-1");
        assert_eq!((o.frame.dst, o.frame.slot(), o.frame.src), (3100, Slot::Two, 3_120_101));
    }
    // Header and terminator carry a full LC for the new TG; bursts B-E an embedded LC.
    let hdr = read_full(&out[0].frame.payload, LcKind::Header).expect("valid header LC");
    assert_eq!((hdr.dst(), hdr.src()), (3100, 3_120_101));
    let term = read_full(&out[7].frame.payload, LcKind::Terminator).expect("valid terminator LC");
    assert_eq!(term.dst(), 3100);
    let frags = [1, 2, 3, 4].map(|i| emb::extract(&out[1 + i].frame.payload));
    assert_eq!(emb::decode(&frags).map(|b| Lc(b).dst()), Some(3100));
    // Burst A (sync) and F are untouched.
    assert_eq!(out[1].frame.payload, [0x55; 33]);
    let ev = r.take_events();
    assert!(matches!(ev.first(), Some(RouterEvent::CallStart { dst: 1, .. })));
    assert!(ev.iter().any(|e| matches!(e, RouterEvent::CallEnd { duration_ms: 420, .. })));
}

#[test]
fn unmatched_tg_or_slot_is_not_bridged() {
    let mut r = two_systems();
    let t = Instant::now();
    assert!(run(&mut r, "MASTER-1", &call(1, 2, Slot::One, 11, false), t).is_empty());
    assert!(run(&mut r, "MASTER-1", &call(1, 1, Slot::Two, 12, false), t + Duration::from_secs(10)).is_empty());
}

#[test]
fn collision_on_source_slot_is_dropped() {
    let mut r = two_systems();
    let t = Instant::now();
    let a = call(100, 1, Slot::One, 20, false);
    let b = call(200, 1, Slot::One, 21, false);
    r.route("MASTER-1", &a[0], t);
    assert!(r.route("MASTER-1", &b[0], t + Duration::from_millis(100)).is_empty());
    assert!(r.take_events().iter().any(|e| matches!(e, RouterEvent::Collision { src: 200, .. })));
    // After the stream timeout the second talker gets through.
    assert!(!r.route("MASTER-1", &b[0], t + Duration::from_millis(500)).is_empty());
}

#[test]
fn target_busy_on_other_tg_within_hangtime_blocks() {
    let mut r = Router::new(
        vec![sys("A", SystemKind::Hbp, false), sys("B", SystemKind::Hbp, false)],
        vec![
            BridgeSpec { name: "X".into(), rules: vec![rule("A", 1, 9, true, TimerType::None, &[], &[]), rule("B", 1, 9, true, TimerType::None, &[], &[])] },
            BridgeSpec { name: "Y".into(), rules: vec![rule("A", 2, 8, true, TimerType::None, &[], &[]), rule("B", 1, 8, true, TimerType::None, &[], &[])] },
        ],
        Instant::now(),
    )
    .unwrap();
    let t = Instant::now();
    run(&mut r, "A", &call(1, 9, Slot::One, 30, false), t); // B TS1 now has TX TG 9
    // TG 8 to B TS1 within B's 5 s group hangtime is held off.
    assert!(run(&mut r, "A", &call(2, 8, Slot::Two, 31, false), t + Duration::from_secs(2)).is_empty());
    // After hangtime it goes through.
    assert!(!run(&mut r, "A", &call(2, 8, Slot::Two, 32, false), t + Duration::from_secs(8)).is_empty());
}

#[test]
fn on_off_triggers_and_on_timer() {
    let t = Instant::now();
    let mut r = Router::new(
        vec![sys("A", SystemKind::Hbp, false), sys("B", SystemKind::Hbp, false)],
        vec![BridgeSpec {
            name: "DYN".into(),
            rules: vec![rule("A", 1, 3100, false, TimerType::On, &[3100], &[4000]), rule("B", 1, 3100, true, TimerType::None, &[], &[])],
        }],
        t,
    )
    .unwrap();
    // Inactive: first call is not bridged, but its terminator activates the rule (ON list).
    assert!(run(&mut r, "A", &call(1, 3100, Slot::One, 40, false), t).is_empty());
    assert!(r.bridges()[0].rules[0].active);
    assert!(r.take_events().iter().any(|e| matches!(e, RouterEvent::RuleChanged { active: true, .. })));
    assert_eq!(run(&mut r, "A", &call(1, 3100, Slot::One, 41, false), t + Duration::from_secs(10)).len(), 8);
    // ON timer: 120 s without matching traffic → deactivated by tick.
    r.tick(t + Duration::from_secs(200));
    assert!(!r.bridges()[0].rules[0].active);
    // Re-activate, then the OFF list (TG 4000) turns it off.
    run(&mut r, "A", &call(1, 3100, Slot::One, 42, false), t + Duration::from_secs(300));
    assert!(r.bridges()[0].rules[0].active);
    run(&mut r, "A", &call(1, 4000, Slot::One, 43, false), t + Duration::from_secs(310));
    assert!(!r.bridges()[0].rules[0].active);
}

#[test]
fn openbridge_target_gets_slot_one_and_per_stream_state() {
    let t = Instant::now();
    let mut r = Router::new(
        vec![sys("MASTER-1", SystemKind::Hbp, false), sys("OBP-1", SystemKind::OpenBridge, false)],
        vec![BridgeSpec { name: "B".into(), rules: vec![rule("MASTER-1", 2, 3100, true, TimerType::None, &[], &[]), rule("OBP-1", 1, 3100, true, TimerType::None, &[], &[])] }],
        t,
    )
    .unwrap();
    let out = run(&mut r, "MASTER-1", &call(5, 3100, Slot::Two, 50, false), t);
    assert_eq!(out.len(), 8);
    assert!(out.iter().all(|o| o.frame.slot() == Slot::One && o.system == "OBP-1"));
    // Two simultaneous OpenBridge streams in the other direction are both accepted.
    let x = call(6, 3100, Slot::One, 51, false);
    let y = call(7, 3100, Slot::One, 52, false);
    let t2 = t + Duration::from_secs(20);
    let ox = r.route("OBP-1", &x[0], t2);
    let oy = r.route("OBP-1", &y[0], t2 + Duration::from_millis(10));
    assert_eq!(ox.len(), 1);
    assert_eq!(oy.len(), 0, "the HBP target slot is already carrying stream 51 (contention rule 4)");
}

#[test]
fn looped_stream_is_dropped() {
    let t = Instant::now();
    let mut r = Router::new(
        vec![sys("OB-A", SystemKind::OpenBridge, false), sys("OB-B", SystemKind::OpenBridge, false)],
        vec![BridgeSpec { name: "L".into(), rules: vec![rule("OB-A", 1, 9, true, TimerType::None, &[], &[]), rule("OB-B", 1, 9, true, TimerType::None, &[], &[])] }],
        t,
    )
    .unwrap();
    let c = call(1, 9, Slot::One, 60, false);
    assert_eq!(r.route("OB-A", &c[0], t).len(), 1);
    // The same stream comes back through the other network.
    assert!(r.route("OB-B", &c[0], t + Duration::from_millis(80)).is_empty());
    assert!(r.take_events().iter().any(|e| matches!(e, RouterEvent::DuplicateDropped { first_seen_on, .. } if first_seen_on == "OB-A")));
    // Once the window has passed the stream ID may be reused.
    r.tick(t + Duration::from_secs(30));
    assert_eq!(r.route("OB-B", &c[0], t + Duration::from_secs(30)).len(), 1);
}

#[test]
fn private_calls_follow_unit_map() {
    let t = Instant::now();
    let mut r = Router::new(
        vec![sys("A", SystemKind::Hbp, true), sys("B", SystemKind::Hbp, true), sys("C", SystemKind::Hbp, true), sys("D", SystemKind::Hbp, false)],
        vec![],
        t,
    )
    .unwrap();
    // Unknown destination: flooded to all other UNIT systems (not D).
    let out = run(&mut r, "A", &call(1001, 2002, Slot::One, 70, true), t);
    let mut targets: Vec<_> = out.iter().map(|o| o.system.as_str()).collect();
    assert_eq!(out.len(), 16, "8 frames x 2 targets");
    targets.sort();
    targets.dedup();
    assert_eq!(targets, ["B", "C"]);
    // 2002 is heard on C; a call to it then goes only to C.
    run(&mut r, "C", &call(2002, 1001, Slot::One, 71, true), t + Duration::from_secs(2));
    let out = run(&mut r, "B", &call(3003, 2002, Slot::One, 72, true), t + Duration::from_secs(4));
    assert!(out.iter().all(|o| o.system == "C") && !out.is_empty());
    // Systems outside UNIT never originate unit routing.
    assert!(run(&mut r, "D", &call(4004, 2002, Slot::One, 73, true), t + Duration::from_secs(6)).is_empty());
}

#[test]
fn unknown_system_in_rules_is_an_error() {
    let e = Router::new(vec![], vec![BridgeSpec { name: "X".into(), rules: vec![rule("NOPE", 1, 1, true, TimerType::None, &[], &[])] }], Instant::now());
    assert!(matches!(e, Err(BuildError::UnknownSystem { .. })));
}

/// A built-in system's call into a bridge it is not a member of reaches every active member on
/// its own talkgroup and slot; a member busy on that talkgroup is skipped; only built-in systems
/// may do it; and the bridge reads as busy while a member talks.
#[test]
fn route_into_a_bridge() {
    let mut r = Router::new(
        vec![sys("M1", SystemKind::Hbp, false), sys("M2", SystemKind::Hbp, false), sys("OB", SystemKind::OpenBridge, false), sys("ANN", SystemKind::Internal, false), sys("OFF", SystemKind::Hbp, false)],
        vec![BridgeSpec {
            name: "NET".into(),
            rules: vec![
                rule("M1", 2, 31340, true, TimerType::None, &[], &[]),
                rule("M2", 1, 31340, true, TimerType::None, &[], &[]),
                rule("OB", 1, 3134, true, TimerType::None, &[], &[]),
                rule("OFF", 1, 31340, false, TimerType::None, &[], &[]),
            ],
        }],
        Instant::now(),
    )
    .unwrap();
    let t = Instant::now();
    assert!(r.bridge_idle("NET", Duration::from_secs(2), t));
    assert!(!r.bridge_idle("NOPE", Duration::from_secs(2), t));
    let c = call(9991, 9, Slot::One, 0xA1, false);
    let out: Vec<Routed> = c.iter().enumerate().flat_map(|(i, f)| r.route_into("ANN", "NET", f, t + Duration::from_millis(60 * i as u64))).collect();
    let to = |s: &str| out.iter().filter(|x| x.system == s).collect::<Vec<_>>();
    assert_eq!(to("M1").len(), c.len());
    assert!(to("M1").iter().all(|x| x.frame.dst == 31340 && x.frame.slot() == Slot::Two));
    assert!(to("M2").iter().all(|x| x.frame.dst == 31340 && x.frame.slot() == Slot::One));
    assert_eq!(to("OB").len(), c.len());
    assert!(to("OB").iter().all(|x| x.frame.dst == 3134));
    assert!(to("OFF").is_empty() && to("ANN").is_empty());
    // The embedded LC carries the member's talkgroup.
    let hdr = to("M1")[0];
    assert_eq!(read_full(&hdr.frame.payload, LcKind::Header).unwrap().dst(), 31340);
    // Just sent: busy for the quiet time, then idle.
    let end = t + Duration::from_millis(60 * c.len() as u64);
    assert!(!r.bridge_idle("NET", Duration::from_secs(2), end));
    assert!(r.bridge_idle("NET", Duration::from_secs(2), end + Duration::from_secs(6)));

    // A member talking: busy, and an announcement then skips that member.
    let t2 = end + Duration::from_secs(10);
    let talk = call(3100001, 31340, Slot::Two, 0xB1, false);
    for (i, f) in talk[..4].iter().enumerate() {
        r.route("M1", f, t2 + Duration::from_millis(60 * i as u64));
    }
    let t3 = t2 + Duration::from_millis(300);
    assert!(!r.bridge_idle("NET", Duration::from_secs(2), t3));
    let ann = call(9991, 9, Slot::One, 0xA2, false);
    let out = r.route_into("ANN", "NET", &ann[0], t3);
    assert!(out.iter().all(|x| x.system != "M1"), "M1 is busy with its own call");

    // Not a built-in system: refused.
    assert!(r.route_into("M2", "NET", &call(1, 9, Slot::One, 0xC1, false)[0], t3).is_empty());
}

#[test]
fn reconfigure_keeps_what_did_not_change() {
    let t = Instant::now();
    let dyn_rules = || vec![rule("A", 1, 3100, false, TimerType::On, &[3100], &[4000]), rule("B", 1, 3100, true, TimerType::None, &[], &[])];
    let mut r = Router::new(vec![sys("A", SystemKind::Hbp, false), sys("B", SystemKind::Hbp, false)], vec![BridgeSpec { name: "DYN".into(), rules: dyn_rules() }], t).unwrap();
    // Switched on by a call (runtime state, not configuration).
    run(&mut r, "A", &call(1, 3100, Slot::One, 40, false), t);
    assert!(r.bridges()[0].rules[0].active);
    // A call from B is in progress (header and first bursts sent to A).
    let c = call(2, 3100, Slot::One, 50, false);
    assert_eq!(run(&mut r, "B", &c[..3], t + Duration::from_secs(1)).len(), 3);
    r.take_events();

    // Add a system C and a second bridge; DYN is unchanged.
    let systems = vec![sys("C", SystemKind::Hbp, false), sys("A", SystemKind::Hbp, false), sys("B", SystemKind::Hbp, false)];
    let more = BridgeSpec { name: "MORE".into(), rules: vec![rule("C", 2, 9, true, TimerType::None, &[], &[]), rule("A", 2, 9, true, TimerType::None, &[], &[])] };
    r.reconfigure(systems.clone(), vec![BridgeSpec { name: "DYN".into(), rules: dyn_rules() }, more.clone()], t + Duration::from_secs(1)).unwrap();
    assert!(r.bridges()[0].rules[0].active, "the switched-on rule stays on");
    // The call in progress carries on to its end, under the same stream.
    let rest = run(&mut r, "B", &c[3..], t + Duration::from_secs(1));
    assert_eq!(rest.len(), 5);
    assert!(rest.iter().all(|o| o.system == "A" && o.frame.stream_id == 50));
    assert!(r.take_events().iter().any(|e| matches!(e, RouterEvent::CallEnd { stream_id: 50, .. })), "the call ends as one call");
    // The new bridge works.
    let out = run(&mut r, "C", &call(3, 9, Slot::Two, 60, false), t + Duration::from_secs(20));
    assert!(out.len() == 8 && out.iter().all(|o| o.system == "A"));

    // A rule whose settings change starts as configured.
    let mut changed = dyn_rules();
    changed[0].timeout_secs = 60;
    r.reconfigure(systems, vec![BridgeSpec { name: "DYN".into(), rules: changed }, more], t + Duration::from_secs(30)).unwrap();
    assert!(!r.bridges()[0].rules[0].active);
    // An unknown system is refused and the router keeps its configuration.
    assert!(r.reconfigure(vec![sys("A", SystemKind::Hbp, false)], vec![BridgeSpec { name: "X".into(), rules: vec![rule("GONE", 1, 1, true, TimerType::None, &[], &[])] }], t).is_err());
    assert_eq!(r.bridges().len(), 2);
}

#[test]
fn silent_streams_emit_one_call_end_using_the_last_frame_time() {
    for kind in [SystemKind::Hbp, SystemKind::OpenBridge] {
        let t = Instant::now();
        let mut r = Router::new(vec![sys("A", kind, false)], vec![], t).unwrap();
        let frames = call(5, 3100, Slot::Two, 90, false);
        let ended = call(6, 3100, Slot::One, 91, false);
        r.route("A", &frames[0], t);
        let last = t + Duration::from_millis(180);
        r.route("A", &frames[1], last);
        run(&mut r, "A", &ended, last);
        r.take_events();

        r.tick(last + olu_router::STALE_STREAM);
        assert!(r.take_events().is_empty());
        let expired = last + olu_router::STALE_STREAM + Duration::from_millis(1);
        r.tick(expired);
        assert_eq!(
            r.take_events(),
            [RouterEvent::CallEnd { system: "A".into(), stream_id: 90, src: 5, dst: 3100, slot: 2, duration_ms: 180 }]
        );
        r.tick(expired + Duration::from_secs(1));
        assert!(r.take_events().is_empty());
    }
}

#[test]
fn new_stream_closes_the_call_it_replaces() {
    let t = Instant::now();
    let mut r = two_systems();
    let a = call(100, 1, Slot::One, 20, false);
    let b = call(200, 1, Slot::One, 21, false);
    r.route("MASTER-1", &a[0], t);
    r.route("MASTER-1", &a[1], t + Duration::from_millis(60));
    r.take_events();
    r.route("MASTER-1", &b[0], t + Duration::from_secs(1));
    let events = r.take_events();
    assert!(matches!(events.first(), Some(RouterEvent::CallEnd { stream_id: 20, duration_ms: 60, .. })));
    assert!(matches!(events.get(1), Some(RouterEvent::CallStart { stream_id: 21, .. })));
}

/// A group data call (a radio's position or text message) goes by its own talkgroup: the data
/// talkgroup's bridge takes it, unchanged, and the voice talkgroup's does not.
#[test]
fn group_data_follows_its_own_talkgroup() {
    let bridge = |name: &str, tg: u32| BridgeSpec {
        name: name.into(),
        rules: vec![rule("MASTER-1", 1, tg, true, TimerType::None, &[], &[]), rule("CLIENT-1", 1, tg, true, TimerType::None, &[], &[])],
    };
    let systems = || vec![sys("MASTER-1", SystemKind::Hbp, false), sys("CLIENT-1", SystemKind::Hbp, false)];
    // Data header, then rate 1/2 and rate 3/4 blocks.
    let data: Vec<Dmrd> = [0x26u8, 0x27, 0x28, 0x28]
        .iter()
        .enumerate()
        .map(|(i, bits)| Dmrd { seq: i as u8, src: 3_120_101, dst: 5057, peer_id: 1, bits: *bits, stream_id: 77, payload: [0xA0 | i as u8; 33], ber: None, rssi: None })
        .collect();
    let mut both = Router::new(systems(), vec![bridge("VOICE", 3100), bridge("DATA", 5057)], Instant::now()).unwrap();
    let out = run(&mut both, "MASTER-1", &data, Instant::now());
    assert_eq!(out.len(), 4);
    for (o, d) in out.iter().zip(&data) {
        assert_eq!((o.system.as_str(), o.frame.dst, o.frame.bits, o.frame.payload), ("CLIENT-1", 5057, d.bits, d.payload));
    }
    let mut voice_only = Router::new(systems(), vec![bridge("VOICE", 3100)], Instant::now()).unwrap();
    assert!(run(&mut voice_only, "MASTER-1", &data, Instant::now()).is_empty());
}

/// A talkgroup one link accepts but no bridge carries from there must not keep the same call,
/// arriving a little later on another link, from being bridged.
#[test]
fn unlinked_copy_does_not_claim_the_call() {
    let rules = |standby: bool| {
        vec![
            BridgeSpec { name: "MAIN".into(), rules: vec![rule("MASTER-1", 2, 31340, true, TimerType::None, &[], &[]), rule("LINK", 1, 2, true, TimerType::None, &[], &[])] },
            BridgeSpec { name: "STANDBY".into(), rules: vec![rule("MASTER-1", 2, 31340, standby, TimerType::None, &[], &[]), rule("OTHER", 1, 31340, standby, TimerType::None, &[], &[])] },
        ]
    };
    let systems = || vec![sys("MASTER-1", SystemKind::Hbp, false), sys("LINK", SystemKind::OpenBridge, false), sys("OTHER", SystemKind::OpenBridge, false)];
    let (other, link) = (call(3_112_728, 31340, Slot::One, 99, false), call(3_112_728, 2, Slot::One, 99, false));
    let both = |r: &mut Router| {
        let t = Instant::now();
        let (mut a, mut b) = (0, 0);
        for (i, (x, y)) in other.iter().zip(&link).enumerate() {
            let at = t + Duration::from_millis(60 * i as u64);
            a += r.route("OTHER", x, at).len();
            b += r.route("LINK", y, at + Duration::from_millis(9)).len();
        }
        (a, b)
    };
    let mut r = Router::new(systems(), rules(false), Instant::now()).unwrap();
    assert_eq!(both(&mut r), (0, 8), "the linked copy is carried");
    // With both linked, only the first copy is.
    let mut r = Router::new(systems(), rules(true), Instant::now()).unwrap();
    let (a, b) = both(&mut r);
    assert!(a > 0 && b == 0, "{a} {b}");
}
