//! IPSC systems as the web page edits them: the role, this end's peer ID, the master (peer role),
//! the local port, the slots, and the key (kept in a file, see the API).

use serde::Deserialize;

use crate::reflectors::{port_used, s, system_mut, systems_mut};

#[derive(Debug, Clone, Deserialize)]
pub struct Ipsc {
    /// "peer" or "master". Fixed once made.
    pub role: String,
    /// Local UDP port (new: 50001 for a peer, 50000 for a master, unless given).
    #[serde(default)]
    pub port: Option<u16>,
    /// The IPSC master, host:port (peer role).
    #[serde(default)]
    pub master: Option<String>,
    pub peer_id: u32,
    /// "1", "2" or "both" (unset: unchanged, "both" when new).
    #[serde(default)]
    pub slots: Option<String>,
    /// Master role.
    #[serde(default)]
    pub max_peers: Option<usize>,
    #[serde(default)]
    pub allowed_peers: Option<Vec<u32>>,
    /// Typed on the page; the API keeps it in a file and passes `key_file` instead.
    #[serde(default)]
    pub key: Option<String>,
    /// Stop using a key: the network is not authenticated.
    #[serde(default)]
    pub no_key: bool,
    #[serde(skip)]
    pub key_file: Option<String>,
}

fn host_port_ok(t: &str) -> bool {
    t.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.contains(char::is_whitespace) && p.parse::<u16>().is_ok_and(|p| p > 0))
}

impl Ipsc {
    pub fn mode(&self) -> Result<&'static str, String> {
        match self.role.as_str() {
            "peer" => Ok("ipsc-peer"),
            "master" => Ok("ipsc-master"),
            _ => Err("the role is \"peer\" (join a c-Bridge or repeater) or \"master\" (others join here)".into()),
        }
    }

    /// Settings that can be checked before anything is stored.
    pub fn check(&self) -> Result<(), String> {
        let mode = self.mode()?;
        if self.peer_id == 0 {
            return Err("give this end's IPSC peer ID".into());
        }
        if mode == "ipsc-peer" && !self.master.as_deref().map(str::trim).is_some_and(host_port_ok) {
            return Err("give the IPSC master as host:port".into());
        }
        if let Some(sl) = &self.slots {
            if !matches!(sl.as_str(), "1" | "2" | "both") {
                return Err("slots are \"1\", \"2\" or \"both\"".into());
            }
        }
        if self.max_peers == Some(0) {
            return Err("max peers must be at least 1".into());
        }
        if let Some(k) = self.key.as_deref().filter(|k| !k.is_empty()) {
            if !olu_config::ipsc_key_ok(k) {
                return Err("the key is 1-40 hex digits, as programmed in the other equipment".into());
            }
        }
        Ok(())
    }
}

/// Write IPSC system `name` (creating it when `create`). Other settings are kept.
pub fn put(doc: &mut toml_edit::DocumentMut, name: &str, o: &Ipsc, create: bool) -> Result<(), String> {
    o.check()?;
    let mode = o.mode()?;
    if let Some(p) = o.port {
        if p == 0 {
            return Err("the UDP port must be 1-65535".into());
        }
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
        t["mode"] = toml_edit::value(mode);
        let default_port = if mode == "ipsc-peer" { 50001 } else { 50000 };
        t["listen"] = toml_edit::value(format!("0.0.0.0:{}", o.port.unwrap_or(default_port)));
        crate::api::place(&mut t, crate::api::last_position(doc.as_table()) + 1);
        systems_mut(doc)?.push(t);
    }
    let t = system_mut(doc, name)?;
    if s(t, "mode") != Some(mode) {
        return Err(format!("{name} is not an IPSC {} (the role does not change; remove it and add a new one)", o.role));
    }
    if let Some(p) = o.port {
        let host = s(t, "listen").and_then(|l| l.rsplit_once(':')).map(|(h, _)| h.to_string()).unwrap_or_else(|| "0.0.0.0".into());
        t["listen"] = toml_edit::value(format!("{host}:{p}"));
    }
    if let Some(m) = &o.master {
        t["master"] = toml_edit::value(m.trim());
    }
    t["peer_id"] = toml_edit::value(i64::from(o.peer_id));
    if let Some(sl) = &o.slots {
        t["slots"] = toml_edit::value(sl.as_str());
    }
    if mode == "ipsc-master" {
        if let Some(n) = o.max_peers {
            t["max_peers"] = toml_edit::value(n as i64);
        }
        if let Some(a) = &o.allowed_peers {
            if a.is_empty() {
                t.remove("allowed_peers");
            } else {
                t["allowed_peers"] = toml_edit::value(a.iter().map(|&v| i64::from(v)).collect::<toml_edit::Array>());
            }
        }
    }
    if o.no_key {
        t.remove("passphrase");
        t.remove("passphrase_env");
        t.remove("passphrase_file");
    } else if let Some(f) = &o.key_file {
        t.remove("passphrase");
        t.remove("passphrase_env");
        t["passphrase_file"] = toml_edit::value(f.as_str());
    }
    Ok(())
}
