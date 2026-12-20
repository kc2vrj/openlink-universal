//! OpenBridge systems as the web page edits them: the far end, network ID, local port and the
//! passphrase (kept in a file, see the API).

use serde::Deserialize;

use crate::reflectors::{port_used, s, system_mut, systems_mut};

#[derive(Debug, Clone, Deserialize)]
pub struct Openbridge {
    /// Local UDP port (new: 62040 unless given).
    #[serde(default)]
    pub port: Option<u16>,
    /// The other side, host:port.
    pub target: String,
    pub network_id: u32,
    #[serde(default)]
    pub both_slots: bool,
    /// Typed on the page; the API keeps it in a file and passes `passphrase_file` instead.
    #[serde(default)]
    pub passphrase: Option<String>,
    /// Talkgroups accepted from the other side on each slot, as ACL text ("PERMIT:3100,91-93",
    /// "DENY:9"). Empty: any. Left out: not changed.
    #[serde(default)]
    pub tg_ts1: Option<String>,
    #[serde(default)]
    pub tg_ts2: Option<String>,
    #[serde(skip)]
    pub passphrase_file: Option<String>,
}

fn target_ok(t: &str) -> bool {
    t.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.contains(char::is_whitespace) && p.parse::<u16>().is_ok_and(|p| p > 0))
}

/// The ACL as it is written to the file; `None` when it lets everything through.
fn talkgroups(text: &str) -> Result<Option<String>, String> {
    let acl = olu_core::Acl::parse(text, olu_core::DMR_ID_MAX).map_err(|e| format!("talkgroups: {e}"))?;
    if acl == olu_core::Acl::permit_all(olu_core::DMR_ID_MAX) {
        return Ok(None);
    }
    match acl.to_string() {
        s if s == "PERMIT:" => Err("list at least one talkgroup to accept".into()),
        s if s == "DENY:" => Ok(None),
        s => Ok(Some(s)),
    }
}

/// Write OpenBridge `name` (creating it when `create`). Other settings are kept.
pub fn put(doc: &mut toml_edit::DocumentMut, name: &str, o: &Openbridge, create: bool) -> Result<(), String> {
    let target = o.target.trim();
    if !target_ok(target) {
        return Err(format!("give the other side as host:port (got \"{target}\")"));
    }
    if o.network_id == 0 {
        return Err("give the network ID (the other side's OpenBridge network ID for us)".into());
    }
    if let Some(p) = o.port {
        if p == 0 {
            return Err("the UDP port must be 1-65535".into());
        }
        if let Some(other) = port_used(doc, p, if create { None } else { Some(name) }) {
            return Err(format!("port {p} is used by {other}"));
        }
    }
    if create {
        if o.passphrase_file.is_none() {
            return Err("give the passphrase agreed with the other side".into());
        }
        if systems_mut(doc)?.iter().any(|t| s(t, "name") == Some(name)) {
            return Err(format!("there is already a system called {name}"));
        }
        let mut t = toml_edit::Table::new();
        t["name"] = toml_edit::value(name);
        t["mode"] = toml_edit::value("openbridge");
        t["listen"] = toml_edit::value(format!("0.0.0.0:{}", o.port.unwrap_or(62040)));
        crate::api::place(&mut t, crate::api::last_position(doc.as_table()) + 1);
        systems_mut(doc)?.push(t);
    }
    let t = system_mut(doc, name)?;
    if s(t, "mode") != Some("openbridge") {
        return Err(format!("{name} is not an OpenBridge system"));
    }
    if let Some(p) = o.port {
        let host = s(t, "listen").and_then(|l| l.rsplit_once(':')).map(|(h, _)| h.to_string()).unwrap_or_else(|| "0.0.0.0".into());
        t["listen"] = toml_edit::value(format!("{host}:{p}"));
    }
    t["target"] = toml_edit::value(target);
    t["network_id"] = toml_edit::value(o.network_id as i64);
    if o.both_slots {
        t["both_slots"] = toml_edit::value(true);
    } else {
        t.remove("both_slots");
    }
    for (key, text) in [("tg_ts1", &o.tg_ts1), ("tg_ts2", &o.tg_ts2)] {
        let Some(text) = text else { continue };
        match talkgroups(text)? {
            Some(acl) => {
                let table = t.entry("acl").or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
                table.as_table_like_mut().ok_or("acl is not a table")?.insert(key, toml_edit::value(acl));
            }
            None => {
                if let Some(table) = t.get_mut("acl").and_then(|a| a.as_table_like_mut()) {
                    table.remove(key);
                    if table.is_empty() {
                        t.remove("acl");
                    }
                }
            }
        }
    }
    if let Some(f) = &o.passphrase_file {
        t.remove("passphrase");
        t.remove("passphrase_env");
        t["passphrase_file"] = toml_edit::value(f.as_str());
    }
    Ok(())
}
