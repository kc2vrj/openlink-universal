//! Built-in reflectors and AllStar nodes managed from the web UI: adding a reflector of any mode
//! (M17, YSF, NXDN, P25, D-STAR in each of its three protocols), changing its settings,
//! removing any system along with its bridge memberships, and an AllStar (IAX2) system's node,
//! outbound links and allowed inbound nodes.

use serde::{Deserialize, Serialize};

/// A reflector kind the UI can add, with what it needs.
#[derive(Debug, Clone, Serialize)]
pub struct Kind {
    pub kind: &'static str,
    pub label: &'static str,
    pub mode: &'static str,
    pub protocol: Option<&'static str>,
    pub port: u16,
    /// Fields it takes: "callsign", "modules", "tg", "reflector_name", "description", "reflector_id".
    pub fields: &'static [&'static str],
    pub default_name: &'static str,
}

pub const KINDS: &[Kind] = &[
    Kind { kind: "m17", label: "M17 reflector", mode: "m17-reflector", protocol: None, port: 17000, fields: &["callsign", "modules"], default_name: "M17-REFLECTOR" },
    Kind { kind: "ysf", label: "YSF (Fusion) reflector", mode: "ysf-reflector", protocol: None, port: 42000, fields: &["reflector_name", "description", "reflector_id"], default_name: "YSF-REFLECTOR" },
    Kind { kind: "nxdn", label: "NXDN reflector", mode: "nxdn-reflector", protocol: None, port: 41400, fields: &["tg"], default_name: "NXDN-REFLECTOR" },
    Kind { kind: "p25", label: "P25 reflector", mode: "p25-reflector", protocol: None, port: 41000, fields: &["tg"], default_name: "P25-REFLECTOR" },
    Kind { kind: "dextra", label: "D-STAR reflector, DExtra (XRF)", mode: "dstar-reflector", protocol: Some("dextra"), port: 30001, fields: &["callsign", "modules"], default_name: "DSTAR-DEXTRA" },
    Kind { kind: "dplus", label: "D-STAR reflector, DPlus (REF)", mode: "dstar-reflector", protocol: Some("dplus"), port: 20001, fields: &["callsign", "modules"], default_name: "DSTAR-DPLUS" },
    Kind { kind: "dcs", label: "D-STAR reflector, DCS", mode: "dstar-reflector", protocol: Some("dcs"), port: 30051, fields: &["callsign", "modules"], default_name: "DSTAR-DCS" },
];

pub fn kind_of_mode(mode: &str, protocol: Option<&str>) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.mode == mode && (k.protocol.is_none() || k.protocol == Some(protocol.unwrap_or("dextra"))))
}

/// A reflector's settings, as the UI sends them (only the kind's fields are used).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub callsign: Option<String>,
    #[serde(default)]
    pub modules: Option<String>,
    #[serde(default)]
    pub tg: Option<u32>,
    #[serde(default)]
    pub reflector_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// YSF status ID as registered in the public list; 0 goes back to the ID from the name.
    #[serde(default)]
    pub reflector_id: Option<u32>,
    #[serde(default)]
    pub max_clients: Option<u32>,
}

pub(crate) fn s<'a>(t: &'a toml_edit::Table, k: &str) -> Option<&'a str> {
    t.get(k).and_then(|v| v.as_str())
}

pub(crate) fn systems_mut(doc: &mut toml_edit::DocumentMut) -> Result<&mut toml_edit::ArrayOfTables, String> {
    doc.entry("system").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())).as_array_of_tables_mut().ok_or_else(|| "system is not a list of tables".into())
}

pub(crate) fn system_mut<'a>(doc: &'a mut toml_edit::DocumentMut, name: &str) -> Result<&'a mut toml_edit::Table, String> {
    systems_mut(doc)?.iter_mut().find(|t| s(t, "name") == Some(name)).ok_or_else(|| format!("no system {name}"))
}

pub(crate) fn port_used(doc: &toml_edit::DocumentMut, port: u16, except: Option<&str>) -> Option<String> {
    doc.get("system")?.as_array_of_tables()?.iter().find(|t| s(t, "name") != except && s(t, "listen").and_then(|l| l.rsplit(':').next()).and_then(|p| p.parse::<u16>().ok()) == Some(port)).and_then(|t| s(t, "name").map(str::to_string))
}

/// Writes the kind's fields from `v` into `t`.
fn apply(t: &mut toml_edit::Table, k: &Kind, v: &Settings) -> Result<(), String> {
    for f in k.fields {
        match *f {
            "callsign" => {
                if let Some(c) = v.callsign.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                    t["callsign"] = toml_edit::value(c.to_ascii_uppercase());
                }
            }
            "modules" => {
                if let Some(m) = v.modules.as_deref() {
                    let mut m: Vec<char> = m.to_ascii_uppercase().chars().filter(char::is_ascii_uppercase).collect();
                    m.sort_unstable();
                    m.dedup();
                    if m.is_empty() {
                        return Err("give at least one module letter".into());
                    }
                    t["modules"] = toml_edit::value(m.into_iter().collect::<String>());
                }
            }
            "tg" => {
                if let Some(tg) = v.tg {
                    t["tg"] = toml_edit::value(i64::from(tg));
                }
            }
            "reflector_name" => {
                if let Some(n) = v.reflector_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    t["reflector_name"] = toml_edit::value(n);
                }
            }
            "description" => {
                if let Some(d) = v.description.as_deref().map(str::trim) {
                    t["description"] = toml_edit::value(d);
                }
            }
            "reflector_id" => match v.reflector_id {
                Some(0) => {
                    t.remove("reflector_id");
                }
                Some(i) => t["reflector_id"] = toml_edit::value(i64::from(i)),
                None => {}
            },
            _ => {}
        }
    }
    if let Some(m) = v.max_clients {
        t["max_clients"] = toml_edit::value(i64::from(m));
    }
    Ok(())
}

/// Adds a reflector; returns its system name. Missing settings take the kind's defaults (the
/// configuration's checks catch what is still missing).
pub fn add(doc: &mut toml_edit::DocumentMut, kind: &str, v: &Settings) -> Result<String, String> {
    let k = KINDS.iter().find(|k| k.kind == kind).ok_or_else(|| format!("kind must be one of {}", KINDS.iter().map(|k| k.kind).collect::<Vec<_>>().join(", ")))?;
    let name = v.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(k.default_name).to_string();
    if systems_mut(doc)?.iter().any(|t| s(t, "name") == Some(&name)) {
        return Err(format!("there is already a system called {name}"));
    }
    let port = v.port.unwrap_or(k.port);
    if let Some(other) = port_used(doc, port, None) {
        return Err(format!("port {port} is used by {other}"));
    }
    let mut t = toml_edit::Table::new();
    t["name"] = toml_edit::value(name.clone());
    t["mode"] = toml_edit::value(k.mode);
    if let Some(p) = k.protocol {
        t["protocol"] = toml_edit::value(p);
    }
    t["listen"] = toml_edit::value(format!("0.0.0.0:{port}"));
    // Defaults a reflector needs.
    let mut v = v.clone();
    if k.fields.contains(&"modules") && v.modules.is_none() {
        v.modules = Some("ABCDE".into());
    }
    if k.fields.contains(&"tg") && v.tg.is_none() {
        return Err("give the talkgroup this reflector serves".into());
    }
    if k.fields.contains(&"callsign") && v.callsign.as_deref().is_none_or(|c| c.trim().is_empty()) {
        return Err("give the reflector's callsign (e.g. XLX020 for D-STAR, M17-OLU for M17)".into());
    }
    if k.fields.contains(&"reflector_name") && v.reflector_name.as_deref().is_none_or(|c| c.trim().is_empty()) {
        return Err("give the reflector's name as YSF radios show it".into());
    }
    apply(&mut t, k, &v)?;
    crate::api::place(&mut t, crate::api::last_position(doc.as_table()) + 1);
    systems_mut(doc)?.push(t);
    Ok(name)
}

/// Changes a reflector's settings (and its port).
pub fn change(doc: &mut toml_edit::DocumentMut, name: &str, v: &Settings) -> Result<(), String> {
    if let Some(p) = v.port {
        if let Some(other) = port_used(doc, p, Some(name)) {
            return Err(format!("port {p} is used by {other}"));
        }
    }
    let t = system_mut(doc, name)?;
    let k = kind_of_mode(s(t, "mode").unwrap_or(""), s(t, "protocol")).ok_or_else(|| format!("{name} is not a built-in reflector"))?;
    apply(t, k, v)?;
    if let Some(p) = v.port {
        let host = s(t, "listen").and_then(|l| l.rsplit_once(':')).map(|(h, _)| h.to_string()).unwrap_or_else(|| "0.0.0.0".into());
        t["listen"] = toml_edit::value(format!("{host}:{p}"));
    }
    Ok(())
}

/// Bridge members that are this system (SYSTEM or SYSTEM:anything).
fn is_member_of(m: &str, system: &str) -> bool {
    m == system || m.strip_prefix(system).is_some_and(|r| r.starts_with(':'))
}

/// Removes any system with its bridge memberships: DMR bridge rules naming it, and members of
/// every other kind of bridge; bridges left too small go too. Returns the bridges removed.
pub fn remove_system(doc: &mut toml_edit::DocumentMut, name: &str) -> Result<Vec<String>, String> {
    let a = systems_mut(doc)?;
    let i = a.iter().position(|t| s(t, "name") == Some(name)).ok_or_else(|| format!("no system {name}"))?;
    a.remove(i);
    let mut gone = vec![];
    if let Some(bs) = doc.get_mut("bridge").and_then(|v| v.as_array_of_tables_mut()) {
        for b in bs.iter_mut() {
            if let Some(r) = b.get_mut("rule").and_then(|v| v.as_array_of_tables_mut()) {
                r.retain(|r| s(r, "system") != Some(name));
            }
        }
        let before: Vec<String> = bs.iter().filter_map(|t| s(t, "name").map(str::to_string)).collect();
        bs.retain(|b| b.get("rule").and_then(|v| v.as_array_of_tables()).is_some_and(|r| !r.is_empty()));
        let after: Vec<String> = bs.iter().filter_map(|t| s(t, "name").map(str::to_string)).collect();
        gone.extend(before.into_iter().filter(|n| !after.contains(n)));
    }
    for kind in ["cross_bridge", "m17_bridge", "ysf_bridge", "dstar_bridge", "nxdn_bridge", "p25_bridge", "analog_bridge"] {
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

/// An outbound AllStar link: the node to link to and where it is.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Link {
    /// The remote node number.
    pub node: String,
    /// host or host:port (4569 if left out).
    pub to: String,
}

/// Nodes allowed to link in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Allstar {
    /// This node's number (as other nodes know it).
    pub node: String,
    /// Local port (IAX2; 4569 is the usual one).
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub links: Vec<Link>,
    /// Remote node numbers allowed to link in ("*" for any).
    #[serde(default)]
    pub allow: Vec<String>,
    /// Hub settings; left out, the system's hub settings stay as they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<AllstarHub>,
}

/// An AllStar system's hub settings, as the AllStar page edits them. The password itself is
/// never sent: only the name of the file that holds it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AllstarHub {
    /// false: not a hub (its hub settings are removed).
    pub enabled: bool,
    #[serde(default = "yes")]
    pub register: bool,
    #[serde(default)]
    pub password_file: Option<String>,
    /// The node password typed on the page: the API keeps it in a private file and sends
    /// `password_file` here instead (never written to the configuration).
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default = "yes")]
    pub verify_ip: bool,
    #[serde(default)]
    pub deny: Vec<String>,
    /// Permanent links: node numbers, or NODE@host:port.
    #[serde(default)]
    pub links: Vec<String>,
}

fn yes() -> bool {
    true
}

fn node_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit())
}

/// Writes an AllStar system's node, links and allowed nodes (creating it when `create`).
/// Other settings (secrets, caller name, registrations) are kept.
fn put_hub(t: &mut toml_edit::Table, h: &AllstarHub) -> Result<(), String> {
    if !h.enabled {
        t.remove("hub");
        return Ok(());
    }
    if let Some(n) = h.deny.iter().find(|n| !node_ok(n)) {
        return Err(format!("denied node must be digits (got \"{n}\")"));
    }
    let link_ok = |l: &str| match l.split_once('@') {
        Some((n, at)) => node_ok(n) && at.rsplit_once(':').is_some_and(|(host, p)| !host.is_empty() && !host.contains(char::is_whitespace) && p.parse::<u16>().is_ok()),
        None => node_ok(l),
    };
    if let Some(l) = h.links.iter().find(|l| !link_ok(l)) {
        return Err(format!("hub link must be a node number or NODE@host:port (got \"{l}\")"));
    }
    let hub = t.entry("hub").or_insert(toml_edit::Item::Table(toml_edit::Table::new())).as_table_mut().ok_or("hub is not a table")?;
    hub["register"] = toml_edit::value(h.register);
    hub["verify_ip"] = toml_edit::value(h.verify_ip);
    let list = |v: &[String]| toml_edit::value(v.iter().map(String::as_str).collect::<toml_edit::Array>());
    if h.deny.is_empty() {
        hub.remove("deny");
    } else {
        hub["deny"] = list(&h.deny);
    }
    if h.links.is_empty() {
        hub.remove("links");
    } else {
        hub["links"] = list(&h.links);
    }
    if let Some(f) = h.password_file.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        hub.remove("passphrase");
        hub.remove("passphrase_env");
        hub["passphrase_file"] = toml_edit::value(f);
    }
    Ok(())
}

/// Keep (or stop keeping) a hub's link to a node: `link` is a node number or NODE@host:port;
/// any permanent link to the same node is replaced.
pub fn set_hub_link(doc: &mut toml_edit::DocumentMut, name: &str, link: &str, keep: bool) -> Result<(), String> {
    let node = link.split('@').next().unwrap_or(link);
    let t = system_mut(doc, name)?;
    let hub = t.get_mut("hub").and_then(|h| h.as_table_mut()).ok_or_else(|| format!("{name} is not an AllStar hub"))?;
    let mut links: Vec<String> = hub.get("links").and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    links.retain(|l| l.split('@').next() != Some(node));
    if keep {
        links.push(link.to_string());
    }
    if links.is_empty() {
        hub.remove("links");
    } else {
        hub["links"] = toml_edit::value(links.iter().map(String::as_str).collect::<toml_edit::Array>());
    }
    Ok(())
}

/// The nodes a hub keeps linked, as written in `cfg`.
pub fn hub_links(cfg: &olu_config::Config, name: &str) -> Vec<String> {
    cfg.systems
        .iter()
        .find(|s| s.name == name)
        .and_then(|s| match &s.mode {
            olu_config::Mode::Iax2 { hub: Some(h), .. } => Some(h.links.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn put_allstar(doc: &mut toml_edit::DocumentMut, name: &str, a: &Allstar, create: bool) -> Result<(), String> {
    if !node_ok(&a.node) {
        return Err(format!("node number must be digits (got \"{}\")", a.node));
    }
    for l in &a.links {
        if !node_ok(&l.node) {
            return Err(format!("link node number must be digits (got \"{}\")", l.node));
        }
        if l.to.trim().is_empty() || l.to.contains(char::is_whitespace) {
            return Err(format!("node {}: give its address, host or host:port", l.node));
        }
    }
    for n in &a.allow {
        if n != "*" && !node_ok(n) {
            return Err(format!("allowed node must be digits or * (got \"{n}\")"));
        }
    }
    if let Some(p) = a.port {
        if let Some(other) = port_used(doc, p, if create { None } else { Some(name) }) {
            return Err(format!("port {p} is used by {other}"));
        }
    }
    if create {
        if systems_mut(doc)?.iter().any(|t| s(t, "name") == Some(name)) {
            return Err(format!("there is already a system called {name}"));
        }
        let mut t = toml_edit::Table::new();
        t["name"] = toml_edit::value(name);
        t["mode"] = toml_edit::value("iax2");
        t["profile"] = toml_edit::value("allstar");
        t["node"] = toml_edit::value(a.node.as_str());
        t["listen"] = toml_edit::value(format!("0.0.0.0:{}", a.port.unwrap_or(4569)));
        crate::api::place(&mut t, crate::api::last_position(doc.as_table()) + 1);
        systems_mut(doc)?.push(t);
    }
    let t = system_mut(doc, name)?;
    if s(t, "mode") != Some("iax2") {
        return Err(format!("{name} is not an AllStar system"));
    }
    let old_node = s(t, "node").unwrap_or("").to_string();
    t["node"] = toml_edit::value(a.node.as_str());
    if let Some(p) = a.port {
        let host = s(t, "listen").and_then(|l| l.rsplit_once(':')).map(|(h, _)| h.to_string()).unwrap_or_else(|| "0.0.0.0".into());
        t["listen"] = toml_edit::value(format!("{host}:{p}"));
    }
    let at = crate::api::last_position(t);
    // Outbound links: kept (with their other settings) where the node stays.
    let calls = t.entry("call").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())).as_array_of_tables_mut().ok_or("call is not a list of tables")?;
    calls.retain(|c| a.links.iter().any(|l| s(c, "exten") == Some(&l.node)));
    for l in &a.links {
        let to = l.to.trim();
        let at_i = calls.iter().position(|c| s(c, "exten") == Some(&l.node));
        match at_i.and_then(|i| calls.get_mut(i)) {
            Some(c) => {
                c["to"] = toml_edit::value(to);
            }
            None => {
                let mut c = toml_edit::Table::new();
                c["to"] = toml_edit::value(to);
                c["exten"] = toml_edit::value(l.node.as_str());
                c.set_position(at);
                calls.push(c);
            }
        }
    }
    if calls.is_empty() {
        t.remove("call");
    }
    if let Some(h) = &a.hub {
        put_hub(t, h)?;
    }
    // Inbound: one accept for this node's number, with the allowed callers.
    let accepts = t.entry("accept").or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())).as_array_of_tables_mut().ok_or("accept is not a list of tables")?;
    let mut from = toml_edit::Array::new();
    for n in &a.allow {
        from.push(n.as_str());
    }
    let found = accepts.iter().position(|c| s(c, "exten") == Some(&old_node) || s(c, "exten") == Some(&a.node));
    match found.and_then(|i| accepts.get_mut(i)) {
        Some(c) => {
            c["exten"] = toml_edit::value(a.node.as_str());
            c["from"] = toml_edit::value(from);
        }
        None if !a.allow.is_empty() => {
            let mut c = toml_edit::Table::new();
            c["exten"] = toml_edit::value(a.node.as_str());
            c["from"] = toml_edit::value(from);
            c.set_position(at);
            accepts.push(c);
        }
        None => {}
    }
    accepts.retain(|c| !(s(c, "exten") == Some(&a.node) && a.allow.is_empty()));
    if accepts.is_empty() {
        t.remove("accept");
    }
    // Bridge members named the old node.
    if old_node != a.node && !old_node.is_empty() {
        let (from, to) = (format!("{name}:{old_node}"), format!("{name}:{}", a.node));
        for kind in ["cross_bridge", "analog_bridge"] {
            let Some(bs) = doc.get_mut(kind).and_then(|v| v.as_array_of_tables_mut()) else { continue };
            for b in bs.iter_mut() {
                let Some(m) = b.get_mut("members").and_then(|v| v.as_array_mut()) else { continue };
                for v in m.iter_mut() {
                    if v.as_str() == Some(from.as_str()) {
                        let d = v.decor().clone();
                        *v = toml_edit::Value::from(to.as_str());
                        *v.decor_mut() = d;
                    }
                }
            }
        }
    }
    Ok(())
}

/// An EchoLink system's settings, as the EchoLink page edits them. The password is never sent
/// back: only whether one is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Echolink {
    pub callsign: String,
    #[serde(default)]
    pub sysop_name: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub email: String,
    #[serde(default = "d_max_stations")]
    pub max_stations: usize,
    /// Callsigns that may connect (empty: any).
    #[serde(default)]
    pub allow: Vec<String>,
    /// Callsigns that may never connect.
    #[serde(default)]
    pub deny: Vec<String>,
    /// Stations (callsigns or node numbers) kept linked.
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub welcome: String,
    /// Directory servers; empty: the built-in list.
    #[serde(default)]
    pub servers: Vec<String>,
    #[serde(default = "d_rtcp_timeout")]
    pub rtcp_timeout: u32,
    /// The password typed on the page: the API keeps it in a private file and sends
    /// `password_file` here instead (never written to the configuration).
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default, skip_serializing)]
    pub password_file: Option<String>,
}

fn d_max_stations() -> usize {
    20
}

fn d_rtcp_timeout() -> u32 {
    10
}

/// Writes the EchoLink system's settings (creating it when `create`). The configuration check
/// that follows refuses what is invalid (callsign form, a missing password, a second system).
pub fn put_echolink(doc: &mut toml_edit::DocumentMut, name: &str, e: &Echolink, create: bool) -> Result<(), String> {
    if create {
        if systems_mut(doc)?.iter().any(|t| s(t, "name") == Some(name)) {
            return Err(format!("there is already a system called {name}"));
        }
        if let Some(other) = systems_mut(doc)?.iter().find(|t| s(t, "mode") == Some("echolink")) {
            return Err(format!("there is already an EchoLink system ({}); only one is allowed", s(other, "name").unwrap_or("?")));
        }
        let mut t = toml_edit::Table::new();
        t["name"] = toml_edit::value(name);
        t["mode"] = toml_edit::value("echolink");
        t["listen"] = toml_edit::value(format!("0.0.0.0:{}", olu_config::ECHOLINK_VOICE_PORT));
        crate::api::place(&mut t, crate::api::last_position(doc.as_table()) + 1);
        systems_mut(doc)?.push(t);
    }
    let t = system_mut(doc, name)?;
    if s(t, "mode") != Some("echolink") {
        return Err(format!("{name} is not an EchoLink system"));
    }
    fn put_list(t: &mut toml_edit::Table, key: &str, v: &[String]) {
        if v.is_empty() {
            t.remove(key);
        } else {
            t[key] = toml_edit::value(v.iter().map(|x| x.trim()).collect::<toml_edit::Array>());
        }
    }
    t["callsign"] = toml_edit::value(e.callsign.trim());
    for (k, v) in [("sysop_name", &e.sysop_name), ("location", &e.location), ("email", &e.email), ("welcome", &e.welcome)] {
        if v.trim().is_empty() {
            t.remove(k);
        } else {
            t[k] = toml_edit::value(v.trim());
        }
    }
    t["max_stations"] = toml_edit::value(i64::try_from(e.max_stations).map_err(|_| "max_stations is too large")?);
    t["rtcp_timeout"] = toml_edit::value(i64::from(e.rtcp_timeout));
    put_list(t, "allow_calls", &e.allow);
    put_list(t, "deny_calls", &e.deny);
    put_list(t, "links", &e.links);
    put_list(t, "servers", &e.servers);
    if let Some(f) = e.password_file.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        t.remove("passphrase");
        t.remove("passphrase_env");
        t["passphrase_file"] = toml_edit::value(f);
    }
    Ok(())
}

/// Keep (or stop keeping) a link to an EchoLink station (a callsign or node number); any entry
/// for the same station is replaced.
pub fn set_echolink_link(doc: &mut toml_edit::DocumentMut, name: &str, link: &str, keep: bool) -> Result<(), String> {
    let t = system_mut(doc, name)?;
    if s(t, "mode") != Some("echolink") {
        return Err(format!("{name} is not an EchoLink system"));
    }
    let mut links: Vec<String> = t.get("links").and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    links.retain(|l| !l.eq_ignore_ascii_case(link));
    if keep {
        links.push(link.to_string());
    }
    if links.is_empty() {
        t.remove("links");
    } else {
        t["links"] = toml_edit::value(links.iter().map(String::as_str).collect::<toml_edit::Array>());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use olu_config::Config;

    const CFG: &str = r#"version = 1
[[system]]
name = "M1"
mode = "master"
listen = "127.0.0.1:62031"
passphrase = "x"

[[system]]
name = "ALLSTAR"
mode = "iax2"
profile = "allstar"
node = "1999"
listen = "192.0.2.155:4570"

[[system.call]]
to = "192.0.2.180:4569"
exten = "41002"

[[system.accept]]
exten = "1999"
from = ["41002"]

[[bridge]]
name = "NET"
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 31340
active = true
timeout_secs = 0
timer_type = "NONE"
"#;

    fn check(doc: &toml_edit::DocumentMut) -> Config {
        Config::from_toml(&doc.to_string()).unwrap_or_else(|e| panic!("{e}\n{doc}"))
    }

    #[test]
    fn every_reflector_kind_makes_a_valid_system() {
        let mut d: toml_edit::DocumentMut = CFG.parse().unwrap();
        add(&mut d, "m17", &Settings { callsign: Some("m17-olu".into()), ..Default::default() }).unwrap();
        add(&mut d, "ysf", &Settings { reflector_name: Some("OLU".into()), description: Some("OpenLink".into()), ..Default::default() }).unwrap();
        add(&mut d, "nxdn", &Settings { tg: Some(31340), ..Default::default() }).unwrap();
        add(&mut d, "p25", &Settings { tg: Some(31340), ..Default::default() }).unwrap();
        for k in ["dextra", "dplus", "dcs"] {
            add(&mut d, k, &Settings { callsign: Some("XLX020".into()), modules: Some("eda".into()), ..Default::default() }).unwrap();
        }
        let c = check(&d);
        assert_eq!(c.systems.len(), 9);
        assert!(d.to_string().contains("modules = \"ADE\""));
        assert!(add(&mut d, "nxdn", &Settings { name: Some("N2".into()), tg: Some(1), ..Default::default() }).unwrap_err().contains("port 41400 is used by NXDN-REFLECTOR"));
        assert!(add(&mut d, "m17", &Settings { name: Some("M2".into()), port: Some(17001), ..Default::default() }).unwrap_err().contains("callsign"));
        change(&mut d, "NXDN-REFLECTOR", &Settings { tg: Some(3100), port: Some(41401), ..Default::default() }).unwrap();
        let c = check(&d);
        assert!(c.systems.iter().any(|s| s.name == "NXDN-REFLECTOR" && s.listen == "0.0.0.0:41401"));
        assert!(change(&mut d, "M1", &Settings::default()).unwrap_err().contains("not a built-in reflector"));
    }

    #[test]
    fn removing_a_system_takes_its_memberships() {
        let mut d: toml_edit::DocumentMut = CFG.parse().unwrap();
        add(&mut d, "m17", &Settings { callsign: Some("M17-OLU".into()), ..Default::default() }).unwrap();
        crate::talkgroups::put(&mut d, "NET", &crate::talkgroups::Talkgroup { tg: 31340, dmr: vec![crate::talkgroups::DmrLeg { system: "M1".into(), ts: 2, tgid: None }], others: vec!["M17-REFLECTOR:A".into(), "ALLSTAR:1999".into()] }, false).unwrap();
        check(&d);
        assert_eq!(remove_system(&mut d, "M17-REFLECTOR").unwrap(), Vec::<String>::new());
        assert_eq!(check(&d).cross_bridges[0].members, ["bridge:NET:31340", "ALLSTAR:1999"]);
        // The last other mode: the cross bridge goes; the DMR side's last system: the bridge too.
        assert_eq!(remove_system(&mut d, "ALLSTAR").unwrap(), vec!["NET-XC".to_string()]);
        assert_eq!(remove_system(&mut d, "M1").unwrap(), vec!["NET".to_string()]);
        assert!(check(&d).bridges.is_empty());
    }

    #[test]
    fn allstar_links_and_allowed_nodes() {
        let mut d: toml_edit::DocumentMut = CFG.parse().unwrap();
        let a = Allstar { node: "1999".into(), port: None, links: vec![Link { node: "41002".into(), to: "192.0.2.180:4569".into() }, Link { node: "2000".into(), to: "node2000.example.net".into() }], allow: vec!["41002".into(), "2000".into()], hub: None };
        put_allstar(&mut d, "ALLSTAR", &a, false).unwrap();
        let c = check(&d);
        let olu_config::Mode::Iax2 { calls, accepts, .. } = &c.systems[1].mode else { panic!() };
        assert_eq!(calls.len(), 2);
        assert_eq!(accepts[0].from, ["41002", "2000"]);
        // A new node number: the accept and bridge members follow.
        crate::talkgroups::put(&mut d, "NET", &crate::talkgroups::Talkgroup { tg: 31340, dmr: vec![crate::talkgroups::DmrLeg { system: "M1".into(), ts: 2, tgid: None }], others: vec!["ALLSTAR:1999".into()] }, false).unwrap();
        put_allstar(&mut d, "ALLSTAR", &Allstar { node: "1998".into(), links: vec![], ..a.clone() }, false).unwrap();
        let c = check(&d);
        assert_eq!(c.cross_bridges[0].members[1], "ALLSTAR:1998");
        let olu_config::Mode::Iax2 { calls, accepts, .. } = &c.systems[1].mode else { panic!() };
        assert!(calls.is_empty() && accepts[0].exten == "1998");
        // A second AllStar system.
        put_allstar(&mut d, "HUB", &Allstar { node: "1997".into(), port: Some(4571), links: vec![], allow: vec!["*".into()], hub: None }, true).unwrap();
        check(&d);
        assert!(put_allstar(&mut d, "HUB2", &Allstar { node: "x".into(), port: None, links: vec![], allow: vec![], hub: None }, true).unwrap_err().contains("digits"));
    }
}
