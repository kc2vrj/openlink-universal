//! A cross bridge that joins a DMR conference bridge ("bridge:NAME:TG"): the transcoder becomes
//! one more member of the conference, so every system on it is bridged to the other mode, and
//! the conference's own triggers still apply to its members.

use olu_dmr::burst::CallBuilder;
use olu_dmr::lc::{Lc, LC_OPT_GROUP};
use olu_router::{Router, SystemKind, SystemSpec};
use std::time::{Duration, Instant};

const CFG: &str = r#"version = 1
[api]
enabled = false
[[system]]
name = "M1"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "x"
[[system]]
name = "M2"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "x"
[[system]]
name = "XRF"
mode = "dstar-client"
protocol = "dextra"
listen = "127.0.0.1:0"
reflector = "127.0.0.1:30001"
callsign = "N0CALL"
module = "D"
[[bridge]]
name = "CONF"
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 31340
active = false
on = [31340]
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "M2"
ts = 1
tgid = 31340
active = true
timeout_secs = 0
timer_type = "NONE"
[[cross_bridge]]
name = "CONF-XRF"
members = ["bridge:CONF:31340", "XRF:D"]
callsign = "N0CALL"
radio_id = 3100001
"#;

fn call(src: u32, tg: u32, slot2: bool, stream: u32) -> Vec<olu_dmr::hbp::Dmrd> {
    let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, tg, src), 1, slot2, stream);
    let mut v = vec![b.header()];
    for _ in 0..3 {
        v.push(b.voice(&[[0; 9]; 3]));
    }
    v.push(b.terminator());
    v
}

fn route(r: &mut Router, from: &str, frames: &[olu_dmr::hbp::Dmrd], t: Instant) -> Vec<(String, u32, bool)> {
    let mut out = vec![];
    for (i, f) in frames.iter().enumerate() {
        for o in r.route(from, f, t + Duration::from_millis(60 * i as u64)) {
            out.push((o.system, o.frame.dst, o.frame.slot() == olu_core::Slot::Two));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn the_transcoder_joins_the_conference() {
    let c = olu_config::Config::from_toml(CFG).unwrap();
    assert_eq!(c.cross_families(&c.cross_bridges[0]), ["dmr", "dstar"]);
    assert_eq!(c.cross_dmr_tg(&c.cross_bridges[0]), 31340);
    let xc = olu_config::cross_system("CONF-XRF");
    let specs = vec![
        SystemSpec { name: "M1".into(), kind: SystemKind::Hbp, group_hangtime: Duration::from_secs(5), unit: false },
        SystemSpec { name: "M2".into(), kind: SystemKind::Hbp, group_hangtime: Duration::from_secs(5), unit: false },
        SystemSpec { name: xc.clone(), kind: SystemKind::OpenBridge, group_hangtime: Duration::ZERO, unit: false },
    ];
    let t0 = Instant::now();
    let mut r = Router::new(specs, c.bridge_specs(), t0).unwrap();
    // A call on M2 (always on) reaches the transcoder; M1 has not switched the TG on.
    assert_eq!(route(&mut r, "M2", &call(1, 31340, false, 1), t0), [(xc.clone(), 31340, false)]);
    // From D-STAR (the transcoder): to M2 only, while M1's rule is off.
    let t1 = t0 + Duration::from_secs(10);
    assert_eq!(route(&mut r, &xc, &call(3100001, 31340, false, 2), t1), [("M2".to_string(), 31340, false)]);
    // Someone on M1 keys TG 31340: as in HBLink3, the trigger acts on that call's terminator,
    // so this call switches M1's rule on, and the next ones are carried.
    let t2 = t1 + Duration::from_secs(10);
    assert_eq!(route(&mut r, "M1", &call(2, 31340, true, 3), t2), []);
    // Now D-STAR reaches both masters, each on its own slot.
    let t3 = t2 + Duration::from_secs(10);
    assert_eq!(route(&mut r, &xc, &call(3100001, 31340, false, 4), t3), [("M1".to_string(), 31340, true), ("M2".to_string(), 31340, false)]);
    // And a call on M1 reaches M2 and the transcoder.
    let t4 = t3 + Duration::from_secs(10);
    assert_eq!(route(&mut r, "M1", &call(2, 31340, true, 5), t4), [("M2".to_string(), 31340, false), (xc.clone(), 31340, false)]);
}

#[test]
fn conference_members_are_checked() {
    let bad = |from: &str, to: &str| olu_config::Config::from_toml(&CFG.replace(from, to)).and_then(|c| c.validate()).unwrap_err().to_string();
    assert!(bad("bridge:CONF:31340", "bridge:NOPE:31340").contains("no [[bridge]] named"));
    assert!(bad("bridge:CONF:31340", "bridge:CONF:0").contains("talkgroup"));
    assert!(bad(r#"["bridge:CONF:31340", "XRF:D"]"#, r#"["bridge:CONF:31340", "M1:1:9", "XRF:D"]"#).contains("not both"));
}
