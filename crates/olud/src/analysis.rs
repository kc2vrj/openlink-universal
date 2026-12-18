//! Configuration checks for the API and UI: warnings (bridge loops, missing codecs, members that
//! cannot carry traffic, an exposed API) and route tests (where a call would go).
//!
//! Route tests do not send anything. DMR uses the live bridge rules (so timers and talkgroup
//! activations count); the other modes use their bridge membership. A destination can still
//! refuse a call at that moment (a slot busy, a hangtime, a stream already on a bridge); those
//! conditions are noted, not predicted.

use olu_config::{Config, System};
use olu_codec::Registry;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Warning {
    /// "loop", "codec", "member", "security", "state", "restart".
    pub kind: &'static str,
    pub message: String,
}

fn w(kind: &'static str, message: String) -> Warning {
    Warning { kind, message }
}

/// The traffic family a system belongs to, for bridges: "dmr", "m17", "ysf", "dstar", "nxdn",
/// "p25" or "analog".
pub fn family(s: &System) -> &'static str {
    let m = &s.mode;
    if m.is_m17() {
        "m17"
    } else if m.is_ysf() {
        "ysf"
    } else if m.is_dstar() {
        "dstar"
    } else if m.is_nxdn() {
        "nxdn"
    } else if m.is_p25() {
        "p25"
    } else if m.is_usrp() || m.is_iax2() || m.is_echolink() {
        "analog"
    } else {
        "dmr"
    }
}

/// Every bridge as (kind, name, member endpoints). DMR endpoints are "SYSTEM:TS:TG"; others
/// "SYSTEM:ROOM" or "SYSTEM". Cross bridges list their members as written.
pub fn bridge_graph(c: &Config) -> Vec<(&'static str, String, Vec<String>)> {
    let mut v = Vec::new();
    for b in &c.bridges {
        v.push(("bridge", b.name.clone(), b.rules.iter().map(|r| format!("{}:{}:{}", r.system, r.ts, r.tgid)).collect()));
    }
    for (kind, bs) in [("m17_bridge", &c.m17_bridges), ("ysf_bridge", &c.ysf_bridges), ("dstar_bridge", &c.dstar_bridges), ("nxdn_bridge", &c.nxdn_bridges), ("p25_bridge", &c.p25_bridges), ("analog_bridge", &c.analog_bridges)] {
        for b in bs {
            v.push((kind, b.name.clone(), b.members.iter().map(|m| m.trim().to_string()).collect()));
        }
    }
    for b in &c.cross_bridges {
        v.push(("cross_bridge", b.name.clone(), b.members.iter().map(|m| m.trim().to_string()).collect()));
    }
    v
}

/// Cycles through bridges: endpoints and bridges form a graph; any cycle means a call can come
/// back to where it started by another path (each component with as many edges as nodes has
/// one). Reported per component, naming its bridges.
pub fn loops(c: &Config) -> Vec<Warning> {
    let g = bridge_graph(c);
    // Union-find over node ids: bridges are "b:kind:name", endpoints "e:..".
    let mut id: HashMap<String, usize> = HashMap::new();
    let mut parent: Vec<usize> = Vec::new();
    fn find(p: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while p[r] != r {
            r = p[r];
        }
        let mut y = x;
        while p[y] != r {
            let n = p[y];
            p[y] = r;
            y = n;
        }
        r
    }
    let mut node = |k: String, parent: &mut Vec<usize>| -> usize {
        *id.entry(k).or_insert_with(|| {
            parent.push(parent.len());
            parent.len() - 1
        })
    };
    let mut edges: Vec<(usize, usize, String)> = Vec::new();
    for (kind, name, members) in &g {
        let b = node(format!("b:{kind}:{name}"), &mut parent);
        let uniq: BTreeSet<&String> = members.iter().collect();
        for m in uniq {
            let e = node(format!("e:{m}"), &mut parent);
            edges.push((b, e, format!("{kind} {name}")));
        }
    }
    let mut comp_edges: BTreeMap<usize, (usize, BTreeSet<String>)> = BTreeMap::new();
    for (a, b, _) in &edges {
        let (ra, rb) = (find(&mut parent, *a), find(&mut parent, *b));
        if ra != rb {
            parent[ra] = rb;
        }
    }
    for (a, _, label) in &edges {
        let r = find(&mut parent, *a);
        let e = comp_edges.entry(r).or_default();
        e.0 += 1;
        e.1.insert(label.clone());
    }
    let mut nodes_in: BTreeMap<usize, usize> = BTreeMap::new();
    for i in 0..parent.len() {
        *nodes_in.entry(find(&mut parent, i)).or_default() += 1;
    }
    comp_edges
        .into_iter()
        .filter(|(r, (n_edges, _))| *n_edges >= nodes_in[r])
        .map(|(_, (_, bridges))| {
            w("loop", format!("bridges {} form a loop: the same members are joined by more than one path, so a call can return to its source (repeats are dropped within a few seconds, but the far ends may hear echoes)", bridges.into_iter().collect::<Vec<_>>().join(", ")))
        })
        .collect()
}

/// Static and live warnings.
pub fn warnings(c: &Config, registry: &Registry, status: &crate::status::Status, restart_required: &[String]) -> Vec<Warning> {
    let mut out = loops(c);
    for b in &c.cross_bridges {
        if let Err(e) = crate::cross_bridge_ready(c, registry, b) {
            out.push(w("codec", format!("cross_bridge {}: missing codec: {e}", b.name)));
        }
    }
    for s in c.systems.iter().filter(|s| s.enabled) {
        if matches!(&s.mode, olu_config::Mode::Iax2 { hub: Some(_), .. }) && c.hub_bridges(&s.name).is_empty() {
            out.push(w("hub", format!("AllStar hub {} is in no bridge: its nodes hear each other, but nothing else", s.name)));
        }
        if let olu_config::Mode::Announce { tts, .. } = &s.mode {
            if !registry.can_encode(olu_codec::Profile::Ambe2) {
                out.push(w("codec", format!("announce system {}: no AMBE+2 encoder, so announcements cannot be spoken on DMR (set codecs.tcd_library or add a DVSI device)", s.name)));
            }
            let exe = std::path::Path::new(&tts[0]);
            let found = if exe.is_absolute() { exe.exists() } else { std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).exists())) };
            if !found {
                out.push(w("codec", format!("announce system {}: text-to-speech command {:?} not found", s.name, tts[0])));
            }
        }
        if let olu_config::Mode::Weather { tts, areas, .. } = &s.mode {
            if !registry.can_encode(olu_codec::Profile::Ambe2) {
                out.push(w("codec", format!("weather system {}: no AMBE+2 encoder, so alerts cannot be spoken on DMR (set codecs.tcd_library or add a DVSI device)", s.name)));
            }
            let exe = std::path::Path::new(&tts[0]);
            let found = if exe.is_absolute() { exe.exists() } else { std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).exists())) };
            if !found {
                out.push(w("codec", format!("weather system {}: text-to-speech command {:?} not found", s.name, tts[0])));
            }
            let routed: Vec<u32> = c.bridges.iter().flat_map(|b| b.rules.iter()).filter(|r| r.system == s.name).map(|r| r.tgid).collect();
            for a in areas.iter().filter(|a| !routed.contains(&a.tg)) {
                out.push(w("member", format!("weather system {}: area {} is read on TG {}, but no bridge rule carries TG {} for {}", s.name, a.name, a.tg, a.tg, s.name)));
            }
        }
    }
    let systems: HashMap<&str, &System> = c.systems.iter().map(|s| (s.name.as_str(), s)).collect();
    for (kind, name, members) in bridge_graph(c) {
        for m in &members {
            let sys = m.split(':').next().unwrap_or("");
            if let Some(s) = systems.get(sys) {
                if !s.enabled {
                    out.push(w("member", format!("{kind} {name}: member {m} is a disabled system")));
                }
            }
        }
        if members.len() < 2 {
            out.push(w("member", format!("{kind} {name} has fewer than two members: it carries nothing")));
        }
    }
    let loopback = c.api.listen.starts_with("127.") || c.api.listen.starts_with("[::1]") || c.api.listen.starts_with("localhost");
    if c.api.enabled && !loopback {
        if c.api.users_file.is_none() {
            out.push(w("security", format!("the API listens on {} without users: anyone who can reach it sees status, addresses and logs", c.api.listen)));
        }
        if c.api.tls_cert.is_none() {
            out.push(w("security", format!("the API listens on {} without TLS: passwords and tokens cross the network in clear; set api.tls_cert/tls_key or put it behind a TLS proxy", c.api.listen)));
        }
    }
    for (name, s) in &status.systems {
        let st = s.state.to_ascii_lowercase();
        if st.starts_with("unavailable") || st.contains("error") || st.contains("refused") {
            out.push(w("state", format!("{name}: {}", s.state)));
        }
    }
    for p in registry.providers() {
        if let Some(d) = p.device_status() {
            if !d.open && !d.last_error.is_empty() {
                out.push(w("codec", format!("codec device {}: not open: {}", p.name(), d.last_error)));
            }
        }
    }
    for r in restart_required {
        out.push(w("restart", format!("{r} changed: restart olud to use it")));
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteQuery {
    pub system: String,
    /// DMR talkgroup.
    #[serde(default)]
    pub tg: Option<u32>,
    /// DMR slot (1 or 2; default 1).
    #[serde(default)]
    pub slot: Option<u8>,
    /// Module or room (M17, D-STAR; a node for IAX2/USRP). Empty for single-room systems.
    #[serde(default)]
    pub room: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Destination {
    pub system: String,
    /// "TS2 TG 91", "module C", or empty.
    pub target: String,
    pub bridge: String,
    /// "same-mode", "transcoded", "repeat".
    pub how: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteResult {
    pub source: String,
    pub family: &'static str,
    pub destinations: Vec<Destination>,
    pub notes: Vec<String>,
}

fn dest(system: &str, target: String, bridge: &str, how: &'static str) -> Destination {
    Destination { system: system.into(), target, bridge: bridge.into(), how }
}

/// The other members of a cross bridge, as transcoded destinations.
fn cross_dests(c: &Config, bridge: &str, except: &str, out: &mut Vec<Destination>) {
    if let Some(b) = c.cross_bridges.iter().find(|b| b.name == bridge) {
        for m in &b.members {
            if m.trim() == except {
                continue;
            }
            let mut it = m.trim().splitn(2, ':');
            let sys = it.next().unwrap_or("");
            out.push(dest(sys, it.next().unwrap_or("").replace(':', " / "), &b.name, "transcoded"));
        }
    }
}

pub fn route(c: &Config, status: &crate::status::Status, q: &RouteQuery) -> Result<RouteResult, String> {
    let s = c.systems.iter().find(|s| s.name == q.system).ok_or_else(|| format!("no system {}", q.system))?;
    let fam = family(s);
    let mut r = RouteResult { source: String::new(), family: fam, destinations: vec![], notes: vec![] };
    if !s.enabled {
        r.notes.push(format!("{} is disabled", s.name));
    }
    if fam == "dmr" {
        let tg = q.tg.ok_or("a DMR route test needs tg")?;
        let slot = q.slot.unwrap_or(1);
        if slot != 1 && slot != 2 {
            return Err("slot is 1 or 2".into());
        }
        r.source = format!("{} TS{slot} TG {tg}", s.name);
        let bridges = status.bridges.as_array().cloned().unwrap_or_default();
        if bridges.is_empty() && !c.bridges.is_empty() {
            r.notes.push("the router has not published its bridges (is the daemon running?)".into());
        }
        // Slots serialise as "1" and "2".
        let rule_matches = |rl: &serde_json::Value, sys: &str, ts: u8, tgid: u32| rl["system"] == sys && rl["ts"].as_str() == Some(ts.to_string().as_str()) && rl["tgid"] == tgid;
        let mut seen = BTreeSet::new();
        for b in &bridges {
            let name = b["name"].as_str().unwrap_or("");
            let rules = b["rules"].as_array().cloned().unwrap_or_default();
            let src = rules.iter().find(|rl| rule_matches(rl, &s.name, slot, tg));
            match src {
                None => continue,
                Some(rl) if rl["active"] != true => {
                    r.notes.push(format!("bridge {name}: the rule for {} is inactive now (talkgroup activation or timer)", r.source));
                    continue;
                }
                _ => {}
            }
            for t in &rules {
                let (sys, ts, tgid) = (t["system"].as_str().unwrap_or(""), t["ts"].as_str().unwrap_or(""), t["tgid"].as_u64().unwrap_or(0));
                if sys == s.name && ts == slot.to_string() {
                    continue;
                }
                if t["active"] != true {
                    r.notes.push(format!("bridge {name}: {sys} TS{ts} TG {tgid} is inactive now"));
                    continue;
                }
                if !seen.insert((sys.to_string(), ts.to_string(), tgid)) {
                    continue;
                }
                if let Some(xb) = sys.strip_prefix("xc:") {
                    cross_dests(c, xb, &format!("{}:{slot}:{tg}", s.name), &mut r.destinations);
                } else {
                    r.destinations.push(dest(sys, format!("TS{ts} TG {tgid}"), name, "same-mode"));
                }
            }
        }
        if matches!(s.mode, olu_config::Mode::Master { repeat: true, .. }) {
            r.destinations.push(dest(&s.name, format!("TS{slot} TG {tg}"), "", "repeat"));
        }
        r.notes.push("a target slot that is busy or in its hangtime with another talkgroup does not take the call".into());
    } else {
        let room = q.room.clone().unwrap_or_default().trim().to_ascii_uppercase();
        let member = if room.is_empty() { s.name.clone() } else { format!("{}:{room}", s.name) };
        r.source = member.clone();
        let specs = match fam {
            "m17" => c.m17_bridge_specs(),
            "ysf" => c.ysf_bridge_specs(),
            "dstar" => c.dstar_bridge_specs(),
            "nxdn" => c.nxdn_bridge_specs(),
            "p25" => c.p25_bridge_specs(),
            _ => c.analog_bridge_specs(),
        };
        let mut seen = BTreeSet::new();
        for b in specs.iter().filter(|b| b.members.iter().any(|m| m.to_string() == member)) {
            for m in b.members.iter().filter(|m| m.to_string() != member) {
                if !seen.insert(m.to_string()) {
                    continue;
                }
                if let Some(xb) = m.system.strip_prefix("xc:") {
                    cross_dests(c, xb, &member, &mut r.destinations);
                } else {
                    r.destinations.push(dest(&m.system, m.room.clone(), &b.name, "same-mode"));
                }
            }
        }
        r.notes.push("a bridge already carrying another stream does not take a second one until it ends".into());
    }
    r.destinations.sort_by(|a, b| (&a.system, &a.target).cmp(&(&b.system, &b.target)));
    r.destinations.dedup();
    if r.destinations.is_empty() {
        r.notes.insert(0, format!("{} reaches no other system", r.source));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
version = 1
[api]
enabled = false
[[system]]
name = "M1"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "ABC"
[[system]]
name = "M2"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-TWO"
modules = "ABC"
[[system]]
name = "Y"
mode = "ysf-reflector"
listen = "127.0.0.1:0"
reflector_name = "Y"
poll_name = "Y"
"#;

    #[test]
    fn weather_without_a_voice_or_a_route_is_flagged() {
        let c = Config::from_toml("version = 1\n[[system]]\nname = \"M\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n[[system]]\nname = \"WX\"\nmode = \"weather\"\nradio_id = 9990\ntts = [\"/nonexistent/tts\"]\n[[system.area]]\nname = \"Here\"\nzones = [\"WAC045\"]\ntg = 10\n").unwrap();
        c.validate().unwrap();
        let mut reg = Registry::new();
        reg.add(std::sync::Arc::new(olu_codec::Builtin));
        let ws: Vec<String> = warnings(&c, &reg, &crate::status::Status::default(), &[]).into_iter().map(|w| w.message).collect();
        assert!(ws.iter().any(|m| m.contains("no AMBE+2 encoder")), "{ws:?}");
        assert!(ws.iter().any(|m| m.contains("\"/nonexistent/tts\" not found")), "{ws:?}");
        assert!(ws.iter().any(|m| m.contains("no bridge rule carries TG 10")), "{ws:?}");
    }

    #[test]
    fn loops_found_and_routes_followed() {
        let c = Config::from_toml(&format!("{BASE}[[m17_bridge]]\nname = \"A\"\nmembers = [\"M1:A\", \"M2:B\"]\n[[m17_bridge]]\nname = \"B\"\nmembers = [\"M2:B\", \"M1:C\"]\n")).unwrap();
        assert!(loops(&c).is_empty(), "a chain is not a loop");
        let st = crate::status::Status::default();
        let r = route(&c, &st, &RouteQuery { system: "M1".into(), tg: None, slot: None, room: Some("a".into()) }).unwrap();
        assert_eq!(r.destinations, vec![dest("M2", "B".into(), "A", "same-mode")]);

        let c = Config::from_toml(&format!("{BASE}[[m17_bridge]]\nname = \"A\"\nmembers = [\"M1:A\", \"M2:B\"]\n[[m17_bridge]]\nname = \"B\"\nmembers = [\"M2:B\", \"M1:A\"]\n")).unwrap();
        let l = loops(&c);
        assert_eq!(l.len(), 1);
        assert!(l[0].message.contains("m17_bridge A") && l[0].message.contains("m17_bridge B"), "{l:?}");
    }

    #[test]
    fn dmr_routes_follow_live_rules() {
        let c = Config::from_toml(
            r#"
version = 1
[api]
enabled = false
[[system]]
name = "A"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "a"
repeat = false
[[system]]
name = "B"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "b"
[[bridge]]
name = "SW"
[[bridge.rule]]
system = "A"
ts = 1
tgid = 3100
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "B"
ts = 2
tgid = 91
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        )
        .unwrap();
        // As the router publishes it.
        let bridges = serde_json::json!([{ "name": "SW", "rules": [
            { "system": "A", "ts": "1", "tgid": 3100, "active": true, "timer_type": "none" },
            { "system": "B", "ts": "2", "tgid": 91, "active": true, "timer_type": "none" } ] }]);
        let mut st = crate::status::Status { bridges, ..Default::default() };
        let q = |sys: &str, tg, slot| RouteQuery { system: sys.into(), tg: Some(tg), slot: Some(slot), room: None };
        let r = route(&c, &st, &q("A", 3100, 1)).unwrap();
        assert_eq!(r.destinations, vec![dest("B", "TS2 TG 91".into(), "SW", "same-mode")]);
        // Wrong slot: nowhere. B repeats to its own peers.
        assert!(route(&c, &st, &q("A", 3100, 2)).unwrap().destinations.is_empty());
        let r = route(&c, &st, &q("B", 91, 2)).unwrap();
        assert_eq!(r.destinations, vec![dest("A", "TS1 TG 3100".into(), "SW", "same-mode"), dest("B", "TS2 TG 91".into(), "", "repeat")]);
        // An inactive target is reported, not listed.
        st.bridges[0]["rules"][1]["active"] = serde_json::json!(false);
        let r = route(&c, &st, &q("A", 3100, 1)).unwrap();
        assert!(r.destinations.is_empty() && r.notes.iter().any(|n| n.contains("inactive")), "{r:?}");
    }
}
