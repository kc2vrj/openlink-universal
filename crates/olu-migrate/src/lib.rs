//! HBLink3 → OpenLink Universal migration.
//!
//! `hblink.cfg` is read as INI (`KEY: value` or `KEY = value`; `#`/`;` comments). `rules.py` is
//! read with [`pylit`], which accepts literals only and never runs Python. The result is an
//! `olu_config::Config` plus human-readable notes about anything not carried over.

pub mod pylit;

use olu_config::{AclConfig, Api, Bridge, Config, Global, Mode, PeerInfo, Secret, System, SCHEMA_VERSION};
use olu_router::{RuleSpec, TimerType};
use pylit::Py;
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("hblink.cfg line {line}: {msg}")]
    Ini { line: usize, msg: String },
    #[error("[{section}] {msg}")]
    Field { section: String, msg: String },
    #[error(transparent)]
    Rules(#[from] pylit::PyError),
    #[error("rules.py: {0}")]
    RulesShape(String),
    #[error("resulting configuration is invalid: {0}")]
    Invalid(#[from] olu_config::ConfigError),
}

#[derive(Debug)]
pub struct Migration {
    pub config: Config,
    /// Things that were dropped, changed or need attention.
    pub notes: Vec<String>,
}

type Section = BTreeMap<String, String>;

/// Parse INI into ordered sections with upper-cased keys.
pub fn parse_ini(src: &str) -> Result<Vec<(String, Section)>, MigrateError> {
    let mut out: Vec<(String, Section)> = Vec::new();
    for (n, raw) in src.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((name.trim().to_string(), Section::new()));
            continue;
        }
        let Some(pos) = line.find([':', '=']) else {
            return Err(MigrateError::Ini { line: n + 1, msg: format!("expected KEY: value, got {line:?}") });
        };
        let Some((_, sec)) = out.last_mut() else {
            return Err(MigrateError::Ini { line: n + 1, msg: "key outside any [section]".into() });
        };
        sec.insert(line[..pos].trim().to_ascii_uppercase(), line[pos + 1..].trim().to_string());
    }
    Ok(out)
}

struct S<'a> {
    name: &'a str,
    s: &'a Section,
}

impl S<'_> {
    fn opt(&self, k: &str) -> Option<&str> {
        self.s.get(k).map(String::as_str)
    }
    fn get(&self, k: &str) -> Result<&str, MigrateError> {
        self.opt(k).ok_or_else(|| MigrateError::Field { section: self.name.into(), msg: format!("missing {k}") })
    }
    fn bool(&self, k: &str, default: bool) -> Result<bool, MigrateError> {
        match self.opt(k).map(str::to_ascii_lowercase).as_deref() {
            None | Some("") => Ok(default),
            Some("true" | "yes" | "on" | "1") => Ok(true),
            Some("false" | "no" | "off" | "0") => Ok(false),
            Some(v) => Err(MigrateError::Field { section: self.name.into(), msg: format!("{k}: not a boolean: {v:?}") }),
        }
    }
    fn num<T: std::str::FromStr>(&self, k: &str) -> Result<T, MigrateError> {
        let v = self.get(k)?;
        v.parse().map_err(|_| MigrateError::Field { section: self.name.into(), msg: format!("{k}: not a number: {v:?}") })
    }
    fn listen(&self) -> Result<String, MigrateError> {
        let ip = self.opt("IP").filter(|s| !s.is_empty()).unwrap_or("0.0.0.0");
        Ok(format!("{}:{}", ip, self.num::<u16>("PORT")?))
    }
    fn acl(&self, openbridge: bool) -> Result<Option<AclConfig>, MigrateError> {
        if !self.bool("USE_ACL", false)? {
            return Ok(None);
        }
        let s = |k: &str| self.opt(k).filter(|v| !v.is_empty()).map(String::from);
        Ok(Some(if openbridge {
            // HBLink3 OpenBridge has one TGID_ACL, applied regardless of slot.
            AclConfig { registration: None, subscriber: s("SUB_ACL"), tg_ts1: s("TGID_ACL"), tg_ts2: s("TGID_ACL") }
        } else {
            AclConfig { registration: s("REG_ACL"), subscriber: s("SUB_ACL"), tg_ts1: s("TGID_TS1_ACL"), tg_ts2: s("TGID_TS2_ACL") }
        }))
    }
}

/// Moves inline passphrases into files in `dir` (created 0700; files 0600, named after the
/// system), replacing them with `passphrase_file`. Returns how many were written.
pub fn externalise_secrets(m: &mut Migration, dir: &std::path::Path) -> std::io::Result<usize> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(0o700);
    b.create(dir)?;
    let mut n = 0;
    for s in &mut m.config.systems {
        let Some(p) = s.secret.passphrase.take().filter(|p| !p.is_empty()) else { continue };
        let slug: String = s.name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
        let path = dir.join(format!("{}.pass", slug.trim_matches('-')));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        o.mode(0o600);
        o.open(&path)?.write_all(p.as_bytes())?;
        s.secret.passphrase_file = Some(path.display().to_string());
        n += 1;
    }
    Ok(n)
}

/// Convert `hblink.cfg` (and optionally `rules.py`) to an OLU configuration.
pub fn migrate(hblink_cfg: &str, rules_py: Option<&str>) -> Result<Migration, MigrateError> {
    let ini = parse_ini(hblink_cfg)?;
    let mut notes = Vec::new();
    let mut global = Global::default();
    let mut systems = Vec::new();

    for (name, sec) in &ini {
        let s = S { name, s: sec };
        match name.to_ascii_uppercase().as_str() {
            "GLOBAL" => {
                if let Some(v) = s.opt("PING_TIME") {
                    global.ping_time_secs = v.parse().map_err(|_| MigrateError::Field { section: name.clone(), msg: "PING_TIME".into() })?;
                }
                if let Some(v) = s.opt("MAX_MISSED") {
                    global.max_missed = v.parse().map_err(|_| MigrateError::Field { section: name.clone(), msg: "MAX_MISSED".into() })?;
                }
                global.acl = s.acl(false)?;
                if s.opt("PATH").is_some() {
                    notes.push("[GLOBAL] PATH is not used by OLU.".into());
                }
            }
            "REPORTS" | "LOGGER" | "ALIASES" => {
                notes.push(format!("[{name}] is not imported: OLU uses its own API/metrics, logging (RUST_LOG) and RadioID handling."));
            }
            _ => {
                let mode = s.get("MODE")?.to_ascii_uppercase();
                let enabled = s.bool("ENABLED", true)?;
                let secret = Secret { passphrase: Some(s.opt("PASSPHRASE").unwrap_or_default().to_string()), ..Default::default() };
                let hang = s.opt("GROUP_HANGTIME").and_then(|v| v.parse().ok()).unwrap_or(5);
                if s.bool("EXPORT_AMBE", false)? {
                    notes.push(format!("[{name}] EXPORT_AMBE is not supported and was dropped."));
                }
                let m = match mode.as_str() {
                    "MASTER" => Mode::Master { repeat: s.bool("REPEAT", true)?, max_peers: s.num("MAX_PEERS")? },
                    "PEER" | "XLXPEER" => {
                        if mode == "XLXPEER" {
                            notes.push(format!(
                                "[{name}] XLXPEER imported as a plain peer; XLX module selection (XLXMODULE={}) is not implemented yet.",
                                s.opt("XLXMODULE").unwrap_or("?")
                            ));
                        }
                        let o = |k: &str| s.opt(k).unwrap_or_default().to_string();
                        Mode::Peer {
                            master: format!("{}:{}", s.get("MASTER_IP")?, s.num::<u16>("MASTER_PORT")?),
                            radio_id: s.num("RADIO_ID")?,
                            loose: s.bool("LOOSE", false)?,
                            options: s.opt("OPTIONS").filter(|v| !v.is_empty()).map(String::from),
                            info: PeerInfo {
                                callsign: o("CALLSIGN"),
                                rx_freq: o("RX_FREQ"),
                                tx_freq: o("TX_FREQ"),
                                tx_power: o("TX_POWER"),
                                color_code: o("COLORCODE"),
                                latitude: o("LATITUDE"),
                                longitude: o("LONGITUDE"),
                                height: o("HEIGHT"),
                                location: o("LOCATION"),
                                description: o("DESCRIPTION"),
                                slots: o("SLOTS"),
                                url: o("URL"),
                                software_id: o("SOFTWARE_ID"),
                                package_id: o("PACKAGE_ID"),
                            },
                        }
                    }
                    "OPENBRIDGE" => Mode::Openbridge {
                        network_id: s.num("NETWORK_ID")?,
                        target: format!("{}:{}", s.get("TARGET_IP")?, s.num::<u16>("TARGET_PORT")?),
                        both_slots: s.bool("BOTH_SLOTS", false)?,
                    },
                    other => {
                        return Err(MigrateError::Field { section: name.clone(), msg: format!("unknown MODE {other:?}") });
                    }
                };
                // A peer to a playback ("parrot") server on this host: OLU has the echo built in.
                let loopback = |h: &str| h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
                let up = name.to_ascii_uppercase();
                if mode == "PEER" && s.opt("MASTER_IP").is_some_and(loopback) && (up.contains("PARROT") || up.contains("ECHO") || s.opt("CALLSIGN").is_some_and(|c| c.eq_ignore_ascii_case("ECHO"))) {
                    notes.push(format!(
                        "[{name}] was a peer to a local playback (parrot) server at {}:{}; it is now OLU's built-in echo (mode = \"echo\"), which needs no separate server.",
                        s.opt("MASTER_IP").unwrap_or_default(),
                        s.opt("MASTER_PORT").unwrap_or_default()
                    ));
                    systems.push(System {
                        name: name.clone(),
                        enabled,
                        acl: None,
                        mode: Mode::Echo { delay_ms: 1000, max_secs: 60 },
                        secret: Secret::default(),
                        listen: String::new(),
                        group_hangtime_secs: hang,
                        unit: false,
                        allow: vec![],
                        deny: vec![],
                        max_pps_per_source: None,
                    });
                    continue;
                }
                systems.push(System {
                    name: name.clone(),
                    enabled,
                    acl: s.acl(mode == "OPENBRIDGE")?,
                    mode: m,
                    secret,
                    listen: s.listen()?,
                    group_hangtime_secs: hang,
                    unit: false,
                    allow: vec![],
                    deny: vec![],
                    max_pps_per_source: None,
                });
            }
        }
    }

    let mut bridges = Vec::new();
    if let Some(src) = rules_py {
        let a = pylit::assignments(src, &["BRIDGES", "UNIT"])?;
        if let Some(Py::List(units)) = a.get("UNIT") {
            for u in units {
                let n = u.as_str().ok_or_else(|| MigrateError::RulesShape("UNIT entries must be strings".into()))?;
                match systems.iter_mut().find(|s| s.name == n) {
                    Some(s) => s.unit = true,
                    None => notes.push(format!("rules.py UNIT names unknown system {n:?}; ignored.")),
                }
            }
        }
        match a.get("BRIDGES") {
            Some(Py::Dict(kv)) => {
                for (k, v) in kv {
                    let bname = k.as_str().ok_or_else(|| MigrateError::RulesShape("bridge names must be strings".into()))?;
                    let Py::List(rules) = v else {
                        return Err(MigrateError::RulesShape(format!("bridge {bname}: expected a list of rules")));
                    };
                    let mut out = Vec::new();
                    for r in rules {
                        out.push(rule(bname, r)?);
                    }
                    bridges.push(Bridge { name: bname.to_string(), rules: out });
                }
            }
            Some(_) => return Err(MigrateError::RulesShape("BRIDGES must be a dict".into())),
            None => notes.push("rules.py has no BRIDGES; no bridges imported.".into()),
        }
    }

    let config = Config { xlx_callhome: None, version: SCHEMA_VERSION, global, api: Api::default(), mcp: Default::default(), systems, bridges, m17_bridges: Vec::new(), ysf_bridges: Vec::new(), dstar_bridges: Vec::new(), nxdn_bridges: Vec::new(), p25_bridges: Vec::new(), analog_bridges: Vec::new(), cross_bridges: Vec::new(), codecs: Default::default() };
    config.validate()?;
    notes.push("Passphrases were copied inline; consider moving them to passphrase_file or passphrase_env.".into());
    Ok(Migration { config, notes })
}

fn rule(bridge: &str, r: &Py) -> Result<RuleSpec, MigrateError> {
    let bad = |m: &str| MigrateError::RulesShape(format!("bridge {bridge}: {m}"));
    let ids = |k: &str| -> Result<Vec<u32>, MigrateError> {
        match r.get(k) {
            None | Some(Py::None) => Ok(vec![]),
            Some(Py::List(v)) => v.iter().map(|x| x.as_int().and_then(|i| u32::try_from(i).ok()).ok_or_else(|| bad(&format!("{k} must hold IDs")))).collect(),
            _ => Err(bad(&format!("{k} must be a list"))),
        }
    };
    let int = |k: &str| r.get(k).and_then(Py::as_int).ok_or_else(|| bad(&format!("missing or non-integer {k}")));
    Ok(RuleSpec {
        system: r.get("SYSTEM").and_then(Py::as_str).ok_or_else(|| bad("missing SYSTEM"))?.to_string(),
        ts: u8::try_from(int("TS")?).map_err(|_| bad("TS out of range"))?,
        tgid: u32::try_from(int("TGID")?).map_err(|_| bad("TGID out of range"))?,
        active: r.get("ACTIVE").and_then(Py::as_bool).unwrap_or(false),
        timeout_secs: u64::try_from(int("TIMEOUT").unwrap_or(0)).unwrap_or(0) * 60,
        timer_type: match r.get("TO_TYPE").and_then(Py::as_str).map(str::to_ascii_uppercase).as_deref() {
            Some("ON") => TimerType::On,
            Some("OFF") => TimerType::Off,
            _ => TimerType::None,
        },
        on: ids("ON")?,
        off: ids("OFF")?,
        reset: ids("RESET")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPSTREAM_SAMPLE_CFG: &str = include_str!("../tests/fixtures/hblink-SAMPLE.cfg");
    const UPSTREAM_SAMPLE_RULES: &str = include_str!("../tests/fixtures/rules_SAMPLE.py");

    #[test]
    fn imports_upstream_samples() {
        // The sample rules reference CLIENT-1/CLIENT-2 which the sample cfg does not define, so add them.
        let cfg = format!(
            "{UPSTREAM_SAMPLE_CFG}\n[CLIENT-1]\nMODE: MASTER\nMAX_PEERS: 1\nPORT: 54010\nPASSPHRASE: x\n[CLIENT-2]\nMODE: MASTER\nMAX_PEERS: 1\nPORT: 54011\nPASSPHRASE: x\n"
        );
        let m = migrate(&cfg, Some(UPSTREAM_SAMPLE_RULES)).unwrap();
        let c = &m.config;
        let names: Vec<_> = c.systems.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["OBP-1", "MASTER-1", "REPEATER-1", "XLX-1", "CLIENT-1", "CLIENT-2"]);
        assert_eq!(c.global.ping_time_secs, 5);
        assert_eq!(c.global.acl.as_ref().unwrap().subscriber.as_deref(), Some("DENY:1"));
        assert!(matches!(&c.systems[0].mode, Mode::Openbridge { network_id: 3129100, both_slots: true, .. }));
        assert!(matches!(&c.systems[2].mode, Mode::Peer { radio_id: 312000, .. }));
        assert_eq!(c.systems[1].listen, "0.0.0.0:54000");
        assert_eq!(c.bridges.len(), 3);
        let ww = &c.bridges[0];
        assert_eq!(ww.name, "WORLDWIDE");
        assert_eq!((ww.rules[1].system.as_str(), ww.rules[1].tgid, ww.rules[1].timeout_secs), ("CLIENT-1", 3100, 120));
        assert_eq!(ww.rules[0].timer_type, TimerType::On);
        assert!(m.notes.iter().any(|n| n.contains("XLXPEER")));
        assert!(m.notes.iter().any(|n| n.contains("[REPORTS]")));
        // UNIT = ['ONE', 'TWO'] names systems that do not exist here.
        assert!(m.notes.iter().any(|n| n.contains("\"ONE\"")));
        // Round-trips through TOML.
        olu_config::Config::from_toml(&c.to_toml()).unwrap();
    }

    #[test]
    fn rules_for_missing_systems_fail_validation() {
        let e = migrate(UPSTREAM_SAMPLE_CFG, Some(UPSTREAM_SAMPLE_RULES)).unwrap_err();
        assert!(e.to_string().contains("CLIENT-1"), "{e}");
    }

    #[test]
    fn ini_errors_have_line_numbers() {
        let e = migrate("[A]\nMODE: MASTER\nthis is not a key value\n", None).unwrap_err();
        assert!(e.to_string().contains("line 3"), "{e}");
    }

    #[test]
    fn parrot_peer_becomes_the_built_in_echo_and_secrets_move_to_files() {
        let cfg = "[GLOBAL]\nPING_TIME: 5\n[M]\nMODE: MASTER\nPORT: 62031\nPASSPHRASE: s3cret\nMAX_PEERS: 3\n[PARROT]\nMODE: PEER\nPORT: 54099\nPASSPHRASE: x\nMASTER_IP: 127.0.0.1\nMASTER_PORT: 54100\nRADIO_ID: 9999\nCALLSIGN: ECHO\n[UPLINK]\nMODE: PEER\nPORT: 54098\nPASSPHRASE: up\nMASTER_IP: 192.0.2.1\nMASTER_PORT: 62031\nRADIO_ID: 3100001\nCALLSIGN: N0CALL\n";
        let mut m = migrate(cfg, None).unwrap();
        let by = |m: &Migration, n: &str| m.config.systems.iter().find(|s| s.name == n).unwrap().clone();
        assert!(matches!(by(&m, "PARROT").mode, Mode::Echo { .. }));
        assert!(matches!(by(&m, "UPLINK").mode, Mode::Peer { .. }));
        assert!(m.notes.iter().any(|n| n.contains("built-in echo")));
        m.config.validate().unwrap();
        let dir = std::env::temp_dir().join(format!("olu-migrate-secrets-{}", std::process::id()));
        assert_eq!(externalise_secrets(&mut m, &dir).unwrap(), 2);
        let mm = by(&m, "M");
        assert!(mm.secret.passphrase.is_none());
        assert_eq!(mm.secret.resolve("x").unwrap(), b"s3cret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("m.pass")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!m.config.to_toml().contains("s3cret"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
