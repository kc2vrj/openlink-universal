//! Talkgroups as one thing: a DMR `[[bridge]]` (which DMR systems carry the talkgroup, on which
//! slot) and the `[[cross_bridge]]` that joins it to other modes (D-STAR modules, AllStar nodes,
//! YSF, M17, NXDN, P25, USRP). The web UI edits both through these functions; the configuration's
//! own checks then decide whether the result is valid.

use olu_config::{Config, Mode};
use serde::{Deserialize, Serialize};

/// One DMR system carrying the talkgroup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DmrLeg {
    pub system: String,
    pub ts: u8,
    /// The talkgroup on this system (usually the talkgroup itself).
    #[serde(default)]
    pub tgid: Option<u32>,
}

/// A talkgroup as asked for.
#[derive(Debug, Clone, Deserialize)]
pub struct Talkgroup {
    pub tg: u32,
    #[serde(default)]
    pub dmr: Vec<DmrLeg>,
    /// Other modes: cross bridge members (XRF020:E, ALLSTAR:1999, YSFROOM, M17REF:C ...).
    #[serde(default)]
    pub others: Vec<String>,
}

/// A member another mode can offer, for the UI's choices.
#[derive(Debug, Clone, Serialize)]
pub struct Choice {
    pub member: String,
    pub system: String,
    /// "dstar", "analog", "ysf", "m17", "nxdn", "p25".
    pub family: &'static str,
    pub label: String,
    /// The bridge it is in now, if any (a member joins one bridge).
    pub used_by: Option<String>,
}

fn family(m: &Mode) -> Option<&'static str> {
    Some(match m {
        Mode::DstarReflector { .. } | Mode::DstarClient { .. } => "dstar",
        Mode::Iax2 { .. } | Mode::Usrp { .. } => "analog",
        Mode::YsfReflector { .. } | Mode::YsfClient { .. } => "ysf",
        Mode::M17Reflector { .. } | Mode::M17Client { .. } => "m17",
        Mode::NxdnReflector { .. } | Mode::NxdnClient { .. } => "nxdn",
        Mode::P25Reflector { .. } | Mode::P25Client { .. } => "p25",
        _ => return None,
    })
}

/// DMR systems that can carry a talkgroup in a `[[bridge]]`.
pub fn dmr_systems(c: &Config) -> Vec<String> {
    c.systems.iter().filter(|s| s.mode.is_dmr() && !matches!(s.mode, Mode::Announce { .. })).map(|s| s.name.clone()).collect()
}

/// Every member other modes can offer, with the bridge each is in now.
pub fn choices(c: &Config) -> Vec<Choice> {
    let mut used: Vec<(String, String)> = vec![];
    for b in &c.cross_bridges {
        used.extend(b.members.iter().map(|m| (m.clone(), b.name.clone())));
    }
    for (kind, list) in [("dstar", &c.dstar_bridges), ("analog", &c.analog_bridges), ("ysf", &c.ysf_bridges), ("m17", &c.m17_bridges), ("nxdn", &c.nxdn_bridges), ("p25", &c.p25_bridges)] {
        let _ = kind;
        for b in list {
            used.extend(b.members.iter().map(|m| (m.clone(), b.name.clone())));
        }
    }
    let mut out = vec![];
    for s in &c.systems {
        let Some(fam) = family(&s.mode) else { continue };
        let rooms: Vec<(String, String)> = match &s.mode {
            Mode::DstarClient { module, .. } => vec![(format!("{}:{module}", s.name), format!("{} module {module}", s.name))],
            Mode::DstarReflector { modules, .. } | Mode::M17Reflector { modules, .. } => modules.chars().map(|m| (format!("{}:{m}", s.name), format!("{} module {m}", s.name))).collect(),
            Mode::M17Client { module, .. } => vec![(format!("{}:{module}", s.name), format!("{} module {module}", s.name))],
            Mode::Iax2 { .. } => {
                let nodes = s.mode.iax2_nodes();
                if nodes.is_empty() {
                    vec![(s.name.clone(), s.name.clone())]
                } else {
                    nodes.iter().map(|n| (format!("{}:{n}", s.name), format!("{} node {n}", s.name))).collect()
                }
            }
            _ => vec![(s.name.clone(), s.name.clone())],
        };
        for (member, label) in rooms {
            let used_by = used.iter().find(|(m, _)| *m == member || (m == &s.name && member.starts_with(&format!("{}:", s.name)))).map(|(_, b)| b.clone());
            out.push(Choice { member, system: s.name.clone(), family: fam, label, used_by });
        }
    }
    out
}

fn s<'a>(t: &'a toml_edit::Table, k: &str) -> Option<&'a str> {
    t.get(k).and_then(|v| v.as_str())
}

fn table_mut<'a>(doc: &'a mut toml_edit::DocumentMut, kind: &str, name: &str) -> Option<&'a mut toml_edit::Table> {
    doc.get_mut(kind)?.as_array_of_tables_mut()?.iter_mut().find(|t| s(t, "name") == Some(name))
}

/// The cross bridge joined to `bridge` (as bridge:NAME:TG), by index.
fn cross_of(doc: &toml_edit::DocumentMut, bridge: &str) -> Option<usize> {
    let pre = format!("bridge:{bridge}:");
    doc.get("cross_bridge")?.as_array_of_tables()?.iter().position(|t| t.get("members").and_then(|v| v.as_array()).is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|m| m.starts_with(&pre)))))
}

fn rule(system: &str, ts: u8, tgid: u32) -> toml_edit::Table {
    let mut r = toml_edit::Table::new();
    r["system"] = toml_edit::value(system);
    r["ts"] = toml_edit::value(i64::from(ts));
    r["tgid"] = toml_edit::value(i64::from(tgid));
    r["active"] = toml_edit::value(true);
    r["timeout_secs"] = toml_edit::value(0);
    r["timer_type"] = toml_edit::value("NONE");
    r
}

/// A cross bridge name from a talkgroup's name.
pub(crate) fn cross_name(bridge: &str) -> String {
    let n: String = bridge.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    format!("{n}-XC")
}

/// Creates (`create`) or changes the talkgroup `name`: its DMR legs (rules kept where the
/// system and slot stay, so their timers and on/off triggers survive) and its other modes.
pub fn put(doc: &mut toml_edit::DocumentMut, name: &str, t: &Talkgroup, create: bool) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err("a talkgroup needs a name (up to 64 characters)".into());
    }
    if !(1..=16_777_215).contains(&t.tg) {
        return Err(format!("talkgroup {} must be 1 to 16777215", t.tg));
    }
    let mut seen = vec![];
    for l in &t.dmr {
        if !(1..=2).contains(&l.ts) {
            return Err(format!("{}: the slot must be 1 or 2", l.system));
        }
        if seen.contains(&(l.system.as_str(), l.ts)) {
            return Err(format!("{} TS{} is listed twice", l.system, l.ts));
        }
        seen.push((l.system.as_str(), l.ts));
    }
    if t.dmr.is_empty() {
        return Err("a talkgroup needs at least one DMR system to carry it".into());
    }
    let exists = table_mut(doc, "bridge", name).is_some();
    match (create, exists) {
        (true, true) => return Err(format!("there is already a talkgroup bridge called {name}")),
        (false, false) => return Err(format!("no talkgroup bridge called {name}")),
        _ => {}
    }
    if create {
        let mut b = toml_edit::Table::new();
        b["name"] = toml_edit::value(name);
        b["rule"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
        crate::api::place(&mut b, crate::api::last_position(doc.as_table()) + 1);
        let arr = doc.entry("bridge").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
        arr.as_array_of_tables_mut().ok_or("bridge is not a list of tables")?.push(b);
    }
    // DMR legs.
    let b = table_mut(doc, "bridge", name).ok_or("vanished")?;
    let after = crate::api::last_position(b);
    let rules = b.entry("rule").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())).as_array_of_tables_mut().ok_or("rule is not a list of tables")?;
    rules.retain(|r| t.dmr.iter().any(|l| s(r, "system") == Some(&l.system) && r.get("ts").and_then(|v| v.as_integer()) == Some(i64::from(l.ts))));
    for l in &t.dmr {
        let tgid = l.tgid.unwrap_or(t.tg);
        let at = rules.iter().position(|r| s(r, "system") == Some(&l.system) && r.get("ts").and_then(|v| v.as_integer()) == Some(i64::from(l.ts)));
        match at.and_then(|i| rules.get_mut(i)) {
            Some(r) => {
                if r.get("tgid").and_then(|v| v.as_integer()) != Some(i64::from(tgid)) {
                    r["tgid"] = toml_edit::value(i64::from(tgid));
                    // Triggers named the old talkgroup.
                    if let Some(a) = r.get_mut("on").and_then(|v| v.as_array_mut()) {
                        a.clear();
                        a.push(i64::from(tgid));
                    }
                }
            }
            None => {
                let mut r = rule(&l.system, l.ts, tgid);
                r.set_position(after);
                rules.push(r);
            }
        }
    }
    // Other modes, through the cross bridge joined to this bridge.
    let conf = format!("bridge:{name}:{}", t.tg);
    let mut others: Vec<String> = vec![];
    for o in &t.others {
        let o = o.trim().to_string();
        if !o.is_empty() && !others.contains(&o) {
            others.push(o);
        }
    }
    match (cross_of(doc, name), others.is_empty()) {
        (Some(i), true) => {
            doc["cross_bridge"].as_array_of_tables_mut().ok_or("cross_bridge")?.remove(i);
        }
        (Some(i), false) => {
            let x = doc["cross_bridge"].as_array_of_tables_mut().ok_or("cross_bridge")?.get_mut(i).ok_or("cross_bridge")?;
            let mut a = toml_edit::Array::new();
            a.push(conf.as_str());
            for o in &others {
                a.push(o.as_str());
            }
            x["members"] = toml_edit::value(a);
        }
        (None, false) => {
            // Identity for calls from other modes: as the other cross bridges have it.
            let (callsign, radio_id) = doc
                .get("cross_bridge")
                .and_then(|v| v.as_array_of_tables())
                .and_then(|a| a.iter().find_map(|x| Some((s(x, "callsign")?.to_string(), x.get("radio_id")?.as_integer()?))))
                .map_or((None, None), |(c, r)| (Some(c), Some(r)));
            let mut xname = cross_name(name);
            while table_mut(doc, "cross_bridge", &xname).is_some() {
                xname.push('2');
            }
            let mut x = toml_edit::Table::new();
            x["name"] = toml_edit::value(xname);
            let mut a = toml_edit::Array::new();
            a.push(conf.as_str());
            for o in &others {
                a.push(o.as_str());
            }
            x["members"] = toml_edit::value(a);
            if let Some(c) = callsign {
                x["callsign"] = toml_edit::value(c);
            }
            if let Some(r) = radio_id {
                x["radio_id"] = toml_edit::value(r);
            }
            crate::api::place(&mut x, crate::api::last_position(doc.as_table()) + 1);
            let arr = doc.entry("cross_bridge").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
            arr.as_array_of_tables_mut().ok_or("cross_bridge is not a list of tables")?.push(x);
        }
        (None, true) => {}
    }
    Ok(())
}

/// Removes a talkgroup: its bridge and the cross bridge joined to it.
pub fn remove(doc: &mut toml_edit::DocumentMut, name: &str) -> Result<(), String> {
    if let Some(i) = cross_of(doc, name) {
        doc["cross_bridge"].as_array_of_tables_mut().ok_or("cross_bridge")?.remove(i);
    }
    let a = doc.get_mut("bridge").and_then(|v| v.as_array_of_tables_mut()).ok_or("no bridges")?;
    let i = a.iter().position(|t| s(t, "name") == Some(name)).ok_or_else(|| format!("no talkgroup bridge called {name}"))?;
    a.remove(i);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"version = 1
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
listen = "127.0.0.1:0"
reflector = "127.0.0.1:30001"
callsign = "N0CALL"
module = "E"

[[system]]
name = "NODE"
mode = "iax2"
profile = "allstar"
node = "1999"
listen = "127.0.0.1:0"
[[system.accept]]
exten = "1999"
from = ["41002"]

[[bridge]]
name = "NET"
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 31340
active = false
timeout_secs = 900
timer_type = "ON"
on = [31340]

[[bridge]]
name = "LOCAL"
[[bridge.rule]]
system = "M2"
ts = 1
tgid = 9
active = true
timeout_secs = 0
timer_type = "NONE"
"#;

    fn check(doc: &toml_edit::DocumentMut) -> Config {
        Config::from_toml(&doc.to_string()).unwrap_or_else(|e| panic!("{e}\n{doc}"))
    }

    #[test]
    fn any_mode_joins_a_talkgroup_and_leaves_it() {
        let mut d: toml_edit::DocumentMut = CFG.parse().unwrap();
        let c = check(&d);
        assert_eq!(dmr_systems(&c), ["M1", "M2"]);
        let ch: Vec<_> = choices(&c).into_iter().map(|c| c.member).collect();
        assert_eq!(ch, ["XRF:E", "NODE:1999"]);
        // NET: keep M1 TS2 (its timer stays), add M2 TS1, and D-STAR and AllStar.
        let t = Talkgroup { tg: 31340, dmr: vec![DmrLeg { system: "M1".into(), ts: 2, tgid: None }, DmrLeg { system: "M2".into(), ts: 1, tgid: None }], others: vec!["XRF:E".into(), "NODE:1999".into()] };
        put(&mut d, "NET", &t, false).unwrap();
        let c = check(&d);
        let net = c.bridges.iter().find(|b| b.name == "NET").unwrap();
        assert_eq!(net.rules.len(), 2);
        assert_eq!(net.rules[0].timeout_secs, 900, "kept");
        assert_eq!(c.cross_bridges.len(), 1);
        assert_eq!(c.cross_bridges[0].name, "NET-XC");
        assert_eq!(c.cross_bridges[0].members, ["bridge:NET:31340", "XRF:E", "NODE:1999"]);
        assert!(choices(&c).iter().all(|x| x.used_by.as_deref() == Some("NET-XC")));
        // The rules of each bridge stay under it in the file.
        let text = d.to_string();
        let (net_at, local_at) = (text.find("name = \"NET\"").unwrap(), text.find("name = \"LOCAL\"").unwrap());
        assert_eq!(text[net_at..local_at].matches("[[bridge.rule]]").count(), 2, "{text}");
        // Drop AllStar; then every other mode: the cross bridge goes.
        put(&mut d, "NET", &Talkgroup { others: vec!["XRF:E".into()], ..t.clone() }, false).unwrap();
        assert_eq!(check(&d).cross_bridges[0].members, ["bridge:NET:31340", "XRF:E"]);
        put(&mut d, "NET", &Talkgroup { others: vec![], ..t.clone() }, false).unwrap();
        assert!(check(&d).cross_bridges.is_empty());
        // A new talkgroup, with AllStar on it.
        put(&mut d, "CLUB", &Talkgroup { tg: 3100, dmr: vec![DmrLeg { system: "M2".into(), ts: 2, tgid: None }], others: vec!["NODE:1999".into()] }, true).unwrap();
        let c = check(&d);
        assert!(c.bridges.iter().any(|b| b.name == "CLUB" && b.rules[0].tgid == 3100 && b.rules[0].active));
        assert_eq!(c.cross_bridges[0].members, ["bridge:CLUB:3100", "NODE:1999"]);
        assert!(put(&mut d, "CLUB", &t, true).unwrap_err().contains("already"));
        assert!(put(&mut d, "X", &Talkgroup { dmr: vec![], ..t.clone() }, true).unwrap_err().contains("at least one DMR"));
        // Removing it takes its cross bridge too.
        remove(&mut d, "CLUB").unwrap();
        let c = check(&d);
        assert!(c.cross_bridges.is_empty() && c.bridges.len() == 2);
    }

    #[test]
    fn a_new_talkgroup_number_moves_its_triggers() {
        let mut d: toml_edit::DocumentMut = CFG.parse().unwrap();
        put(&mut d, "NET", &Talkgroup { tg: 31341, dmr: vec![DmrLeg { system: "M1".into(), ts: 2, tgid: None }], others: vec![] }, false).unwrap();
        let c = check(&d);
        let r = &c.bridges[0].rules[0];
        assert_eq!((r.tgid, r.on.clone()), (31341, vec![31341]));
    }
}
