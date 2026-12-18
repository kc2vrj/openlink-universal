//! D-STAR reflector links managed from the web UI: a directory of public reflectors (the host
//! lists hotspots use, fetched on demand and kept a day), and the configuration changes that add
//! a link (one `dstar-client` system per reflector module), change its module, or remove it.
//! Several modules of one reflector are several links, each with its own port and own module
//! letter.

use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (D-STAR reflector list)");
/// Where the host lists are published (one file per protocol).
pub const HOSTS_BASE: &str = "https://www.pistar.uk/downloads/";
/// Kept this long before fetching again.
const KEEP: Duration = Duration::from_secs(24 * 3600);
/// Local ports new links listen on (the first free one).
const PORTS: std::ops::RangeInclusive<u16> = 30010..=30099;

/// A reflector from the host lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Host {
    /// e.g. XRF020, REF001, DCS001.
    pub name: String,
    /// "dextra", "dplus" or "dcs".
    pub protocol: &'static str,
    /// host:port to link to.
    pub address: String,
}

/// The protocol a reflector name implies, and its usual port.
pub fn protocol_of(name: &str) -> Option<(&'static str, u16)> {
    match name.get(..3)?.to_ascii_uppercase().as_str() {
        "XRF" | "XLX" => Some(("dextra", 30001)),
        "REF" => Some(("dplus", 20001)),
        "DCS" => Some(("dcs", 30051)),
        _ => None,
    }
}

pub fn default_port(protocol: &str) -> Option<u16> {
    match protocol {
        "dextra" => Some(30001),
        "dplus" => Some(20001),
        "dcs" => Some(30051),
        _ => None,
    }
}

/// One host list: `NAME<tab>ADDRESS[<tab>...]` lines; `#` comments.
pub fn parse_hosts(text: &str, protocol: &'static str, port: u16) -> Vec<Host> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split('\t').map(str::trim);
            let (name, addr) = (f.next()?, f.next()?);
            if name.is_empty() || addr.is_empty() {
                return None;
            }
            let ok = name.len() <= 8 && name.bytes().all(|b| b.is_ascii_alphanumeric()) && addr.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b));
            ok.then(|| Host { name: name.to_ascii_uppercase(), protocol, address: if addr.contains(':') { addr.to_string() } else { format!("{addr}:{port}") } })
        })
        .collect()
}

/// The lists and when they were fetched. Held only to copy or replace (never across a fetch).
static HOSTS: Mutex<Option<(Instant, Arc<Vec<Host>>)>> = Mutex::new(None);
/// Held while fetching, so one fetch runs at a time; readers of HOSTS never wait on it.
static FETCHING: Mutex<()> = Mutex::new(());

fn cached() -> Option<(Instant, Arc<Vec<Host>>)> {
    HOSTS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The lists as last fetched (empty before the first fetch), without waiting on a fetch.
pub fn snapshot() -> Arc<Vec<Host>> {
    cached().map(|(_, l)| l).unwrap_or_default()
}

/// The fresh lists: the cache when under a day old, else fetched (a stale list beats none).
fn lists(base: &str, fetch: impl Fn(&str) -> anyhow::Result<Vec<Host>>) -> anyhow::Result<Arc<Vec<Host>>> {
    if let Some((at, l)) = cached() {
        if at.elapsed() < KEEP {
            return Ok(l);
        }
    }
    let _one = FETCHING.lock().unwrap_or_else(|p| p.into_inner());
    // Another caller may have fetched while this one waited.
    let old = cached();
    if let Some((at, l)) = &old {
        if at.elapsed() < KEEP {
            return Ok(l.clone());
        }
    }
    match fetch(base) {
        Ok(l) => {
            let l = Arc::new(l);
            *HOSTS.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), l.clone()));
            Ok(l)
        }
        Err(e) => old.map(|(_, l)| l).ok_or(e),
    }
}

fn fetch_all(base: &str) -> anyhow::Result<Vec<Host>> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).user_agent(USER_AGENT).build();
    let mut all = vec![];
    for (file, proto, port) in [("DExtra_Hosts.txt", "dextra", 30001), ("DPlus_Hosts.txt", "dplus", 20001), ("DCS_Hosts.txt", "dcs", 30051)] {
        let text = agent.get(&format!("{base}{file}")).call()?.into_string()?;
        all.extend(parse_hosts(&text, proto, port));
    }
    if all.is_empty() {
        anyhow::bail!("the reflector lists were empty");
    }
    Ok(all)
}

/// Reflectors whose name starts with (or contains) `q`, best first; fetches the lists when they
/// are older than a day. Blocking: call from a blocking task.
pub fn search(q: &str) -> anyhow::Result<Vec<Host>> {
    let q = q.trim().to_ascii_uppercase().replace(' ', "");
    let list = lists(HOSTS_BASE, fetch_all)?;
    let mut hits: Vec<Host> = list.iter().filter(|h| h.name.starts_with(&q)).cloned().collect();
    hits.extend(list.iter().filter(|h| !h.name.starts_with(&q) && h.name.contains(&q)).cloned());
    hits.truncate(30);
    Ok(hits)
}

/// The reflector name for an address, if the lists (once fetched) know it.
pub fn name_of(address: &str, protocol: &str) -> Option<String> {
    name_in(&snapshot(), address, protocol)
}

/// As `name_of`, in lists already copied.
pub fn name_in(hosts: &[Host], address: &str, protocol: &str) -> Option<String> {
    hosts.iter().find(|h| h.address == address && h.protocol == protocol).map(|h| h.name.clone())
}

/// A new link, as asked for.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct NewLink {
    /// A reflector name from the lists (XRF020), or host:port with `protocol`.
    pub reflector: String,
    /// "dextra", "dplus" or "dcs"; taken from the name when it is one.
    #[serde(default)]
    pub protocol: Option<String>,
    /// host:port when the name is not in the lists (filled in by the API from them otherwise).
    #[serde(default)]
    pub address: Option<String>,
    pub module: String,
    /// Station callsign; the one other links use when absent.
    #[serde(default)]
    pub callsign: Option<String>,
    /// System name; REFLECTOR-MODULE when absent.
    #[serde(default)]
    pub name: Option<String>,
    /// A cross bridge to join, as NAME:MODULE.
    #[serde(default)]
    pub cross_bridge: Option<String>,
}

fn s<'a>(t: &'a toml_edit::Table, k: &str) -> Option<&'a str> {
    t.get(k).and_then(|v| v.as_str())
}

fn systems(doc: &toml_edit::DocumentMut) -> Vec<&toml_edit::Table> {
    doc.get("system").and_then(|v| v.as_array_of_tables()).map(|a| a.iter().collect()).unwrap_or_default()
}

fn links(doc: &toml_edit::DocumentMut) -> Vec<&toml_edit::Table> {
    systems(doc).into_iter().filter(|t| s(t, "mode") == Some("dstar-client")).collect()
}

fn module_letter(m: &str) -> Result<char, String> {
    let m = m.trim().to_ascii_uppercase();
    match m.chars().collect::<Vec<_>>()[..] {
        [c] if c.is_ascii_uppercase() => Ok(c),
        _ => Err(format!("module must be one letter, A to Z (got \"{m}\")")),
    }
}

fn port_of(listen: &str) -> Option<u16> {
    listen.rsplit(':').next()?.parse().ok()
}

/// Adds the link's system (and joins a cross bridge); returns the system's name. `address` and
/// `protocol` are resolved by the caller. `free` says whether a local UDP port can be used.
pub fn add(doc: &mut toml_edit::DocumentMut, l: &NewLink, protocol: &str, address: &str, free: impl Fn(u16) -> bool) -> Result<String, String> {
    let module = module_letter(&l.module)?;
    default_port(protocol).ok_or_else(|| format!("protocol must be dextra, dplus or dcs (got \"{protocol}\")"))?;
    if let Some(t) = links(doc).into_iter().find(|t| s(t, "reflector") == Some(address) && s(t, "module").is_some_and(|m| m.eq_ignore_ascii_case(&module.to_string()))) {
        return Err(format!("module {module} of {} is already linked, as {}", l.reflector.trim(), s(t, "name").unwrap_or("?")));
    }
    let callsign = match l.callsign.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => c.to_ascii_uppercase(),
        None => links(doc)
            .iter()
            .find_map(|t| s(t, "callsign"))
            .or_else(|| doc.get("cross_bridge").and_then(|v| v.as_array_of_tables()).and_then(|a| a.iter().find_map(|t| s(t, "callsign"))))
            .map(str::to_string)
            .ok_or("give the station callsign (no other link has one to copy)")?,
    };
    // Each link to one reflector needs its own module letter on this side.
    let used: Vec<char> = links(doc).iter().filter(|t| s(t, "reflector") == Some(address)).filter_map(|t| s(t, "own_module").and_then(|m| m.chars().next())).collect();
    let used: Vec<char> = if links(doc).iter().any(|t| s(t, "reflector") == Some(address) && s(t, "own_module").is_none()) { [used, vec!['B']].concat() } else { used };
    let own = ('B'..='Z').find(|c| !used.contains(c)).ok_or("no module letter left on this side for another link to that reflector")?;
    let taken: Vec<u16> = systems(doc).iter().filter_map(|t| s(t, "listen").and_then(port_of)).collect();
    let port = PORTS.clone().find(|p| !taken.contains(p) && free(*p)).ok_or("no free local port for another link (30010-30099)")?;
    let base = l.reflector.trim().to_ascii_uppercase();
    let base = if base.contains(':') || base.contains('.') { "DSTAR".to_string() } else { base };
    let name = match l.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => format!("{base}-{module}"),
    };
    if systems(doc).iter().any(|t| s(t, "name") == Some(&name)) {
        return Err(format!("there is already a system called {name}"));
    }
    let mut t = toml_edit::Table::new();
    t["name"] = toml_edit::value(name.clone());
    t["mode"] = toml_edit::value("dstar-client");
    t["protocol"] = toml_edit::value(protocol);
    t["listen"] = toml_edit::value(format!("0.0.0.0:{port}"));
    t["reflector"] = toml_edit::value(address);
    t["callsign"] = toml_edit::value(callsign);
    t["own_module"] = toml_edit::value(own.to_string());
    t["module"] = toml_edit::value(module.to_string());
    let arr = doc.entry("system").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    arr.as_array_of_tables_mut().ok_or("system is not a list of tables")?.push(t);
    if let Some(xb) = l.cross_bridge.as_deref().filter(|x| !x.is_empty()) {
        add_member(doc, xb, &format!("{name}:{module}"))?;
    }
    Ok(name)
}


fn add_member(doc: &mut toml_edit::DocumentMut, bridge: &str, member: &str) -> Result<(), String> {
    let t = doc
        .get_mut("cross_bridge")
        .and_then(|v| v.as_array_of_tables_mut())
        .and_then(|a| a.iter_mut().find(|t| s(t, "name") == Some(bridge)))
        .ok_or_else(|| format!("no cross bridge {bridge}"))?;
    let m = t.entry("members").or_insert(toml_edit::value(toml_edit::Array::new()));
    let a = m.as_array_mut().ok_or("members is not a list")?;
    if !a.iter().any(|v| v.as_str() == Some(member)) {
        a.push(member);
    }
    Ok(())
}

/// Bridge members that are this system (SYSTEM or SYSTEM:anything).
fn is_member_of(m: &str, system: &str) -> bool {
    m == system || m.strip_prefix(system).is_some_and(|r| r.starts_with(':'))
}

/// Moves a link to another module of its reflector; bridge members follow.
pub fn change_module(doc: &mut toml_edit::DocumentMut, name: &str, module: &str) -> Result<(), String> {
    let module = module_letter(module)?;
    let address = {
        let t = links(doc).into_iter().find(|t| s(t, "name") == Some(name)).ok_or_else(|| format!("no D-STAR link {name}"))?;
        s(t, "reflector").unwrap_or("").to_string()
    };
    if let Some(t) = links(doc).into_iter().find(|t| s(t, "name") != Some(name) && s(t, "reflector") == Some(&address) && s(t, "module").is_some_and(|m| m.eq_ignore_ascii_case(&module.to_string()))) {
        return Err(format!("module {module} is already linked, as {}", s(t, "name").unwrap_or("?")));
    }
    let t = doc["system"].as_array_of_tables_mut().and_then(|a| a.iter_mut().find(|t| s(t, "name") == Some(name))).ok_or("vanished")?;
    t["module"] = toml_edit::value(module.to_string());
    for kind in ["cross_bridge", "dstar_bridge"] {
        let Some(bs) = doc.get_mut(kind).and_then(|v| v.as_array_of_tables_mut()) else { continue };
        for b in bs.iter_mut() {
            let Some(a) = b.get_mut("members").and_then(|v| v.as_array_mut()) else { continue };
            for v in a.iter_mut() {
                if v.as_str().is_some_and(|m| is_member_of(m, name) && m.contains(':')) {
                    let d = v.decor().clone();
                    *v = toml_edit::Value::from(format!("{name}:{module}"));
                    *v.decor_mut() = d;
                }
            }
        }
    }
    Ok(())
}

/// Removes a link and its bridge memberships; bridges left with fewer than two members go too.
/// Returns the bridges removed.
pub fn remove(doc: &mut toml_edit::DocumentMut, name: &str) -> Result<Vec<String>, String> {
    let a = doc.get_mut("system").and_then(|v| v.as_array_of_tables_mut()).ok_or("no systems")?;
    let i = a.iter().position(|t| s(t, "name") == Some(name) && s(t, "mode") == Some("dstar-client")).ok_or_else(|| format!("no D-STAR link {name}"))?;
    a.remove(i);
    let mut gone = vec![];
    for kind in ["cross_bridge", "dstar_bridge"] {
        let Some(a) = doc.get_mut(kind).and_then(|v| v.as_array_of_tables_mut()) else { continue };
        for t in a.iter_mut() {
            if let Some(m) = t.get_mut("members").and_then(|v| v.as_array_mut()) {
                m.retain(|v| !v.as_str().is_some_and(|x| is_member_of(x, name)));
            }
        }
        let before: Vec<String> = a.iter().filter_map(|t| s(t, "name").map(str::to_string)).collect();
        a.retain(|t| t.get("members").and_then(|v| v.as_array()).is_some_and(|m| m.len() >= 2));
        let after: Vec<String> = a.iter().filter_map(|t| s(t, "name").map(str::to_string)).collect();
        gone.extend(before.into_iter().filter(|n| !after.contains(n)));
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"version = 1
[[system]]
name = "XRF020"
mode = "dstar-client"
listen = "0.0.0.0:30012"
reflector = "66.175.215.217:30001"
callsign = "N0CALL"
own_module = "B"
module = "E"

[[system]]
name = "NODE"
mode = "iax2"
listen = "127.0.0.1:4570"

[[cross_bridge]]
name = "NET"
callsign = "N0CALL"
members = ["NODE:1999", "XRF020:E"]   # keep this comment
"#;

    fn doc() -> toml_edit::DocumentMut {
        CFG.parse().unwrap()
    }

    fn link(module: &str) -> NewLink {
        NewLink { reflector: "XRF020".into(), protocol: None, address: None, module: module.into(), callsign: None, name: None, cross_bridge: Some("NET".into()) }
    }

    #[test]
    fn host_lists_parse() {
        let h = parse_hosts("# comment\nXRF020\t66.175.215.217\nREF001\tref001.dstargateway.org\textra\nbad line with spaces\nXRF999\t\n", "dextra", 30001);
        assert_eq!(h[0], Host { name: "XRF020".into(), protocol: "dextra", address: "66.175.215.217:30001".into() });
        assert_eq!(h[1].address, "ref001.dstargateway.org:30001");
        assert_eq!(h.len(), 2);
        assert_eq!(protocol_of("ref001"), Some(("dplus", 20001)));
        assert_eq!(protocol_of("DCS001"), Some(("dcs", 30051)));
        assert_eq!(protocol_of("N0CALL"), None);
    }

    #[test]
    fn a_second_module_of_one_reflector_is_a_second_link() {
        let mut d = doc();
        let n = add(&mut d, &link("d"), "dextra", "66.175.215.217:30001", |_| true).unwrap();
        assert_eq!(n, "XRF020-D");
        let c = olu_config::Config::from_toml(&d.to_string());
        let text = d.to_string();
        assert!(text.contains("own_module = \"C\""), "{text}");
        assert!(text.contains("listen = \"0.0.0.0:30010\""));
        assert!(text.contains("callsign = \"N0CALL\""));
        assert!(text.contains("\"XRF020-D:D\""));
        assert!(text.contains("# keep this comment"));
        // The config the new link makes is valid (apart from what this partial file lacks).
        if let Err(e) = c {
            assert!(!e.to_string().contains("XRF020-D"), "{e}");
        }
        // The same module again is refused; so is a taken port.
        assert!(add(&mut d, &link("D"), "dextra", "66.175.215.217:30001", |_| true).unwrap_err().contains("already linked, as XRF020-D"));
        let n = add(&mut d, &NewLink { name: Some("XRF020-A".into()), ..link("A") }, "dextra", "66.175.215.217:30001", |p| p != 30011).unwrap();
        let text = d.to_string();
        assert!(text.contains("listen = \"0.0.0.0:30012\"") && text.contains(&n));
        assert!(add(&mut d, &link("9"), "dextra", "x:1", |_| true).unwrap_err().contains("one letter"));
    }

    #[test]
    fn moving_and_removing_a_link_keeps_the_bridges_right() {
        let mut d = doc();
        change_module(&mut d, "XRF020", "c").unwrap();
        assert!(d.to_string().contains("\"XRF020:C\"") && d.to_string().contains("module = \"C\""));
        add(&mut d, &link("D"), "dextra", "66.175.215.217:30001", |_| true).unwrap();
        assert!(change_module(&mut d, "XRF020", "D").unwrap_err().contains("already linked"));
        assert_eq!(remove(&mut d, "XRF020").unwrap(), Vec::<String>::new());
        let text = d.to_string();
        assert!(!text.contains("\"XRF020:C\"") && text.contains("\"XRF020-D:D\""), "{text}");
        // The last D-STAR member gone: the bridge has one member left, and goes.
        assert_eq!(remove(&mut d, "XRF020-D").unwrap(), vec!["NET".to_string()]);
        assert!(!d.to_string().contains("[[cross_bridge]]"));
        assert!(remove(&mut d, "NODE").is_err());
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    #[test]
    fn a_slow_fetch_does_not_block_lookups() {
        // Make the cache stale so `lists` fetches.
        *HOSTS.lock().unwrap() = Some((Instant::now() - KEEP - Duration::from_secs(1), Arc::new(vec![Host { name: "XRF999".into(), protocol: "dextra", address: "192.0.2.9:30001".into() }])));
        let t = std::thread::spawn(|| {
            lists("http://unused/", |_| {
                std::thread::sleep(Duration::from_millis(800));
                Ok(vec![Host { name: "XRF998".into(), protocol: "dextra", address: "192.0.2.8:30001".into() }])
            })
        });
        std::thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        // The old list answers at once while the fetch runs.
        assert_eq!(name_of("192.0.2.9:30001", "dextra").as_deref(), Some("XRF999"));
        assert!(t0.elapsed() < Duration::from_millis(200), "lookup waited {:?} on the fetch", t0.elapsed());
        let l = t.join().unwrap().unwrap();
        assert_eq!(l[0].name, "XRF998");
        assert_eq!(name_of("192.0.2.8:30001", "dextra").as_deref(), Some("XRF998"));
    }
}

