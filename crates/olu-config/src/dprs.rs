use crate::{ConfigError, Mode, System};
use olu_dstar::dprs::valid_address;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::net::IpAddr;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dprs {
    /// The APRS-IS server and login. Leave them out to only show positions on the map.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub login: String,
    /// A file with the login's passcode; left out, it is worked out from the login's callsign.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub passcode_file: String,
    /// Also show the positions on the map of the Weather page, to logged-in users.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_on_map: bool,
    /// Show the map's stations to guests too (with api.public_dashboard), not only to logged-in users.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_map: bool,
    /// Additional APRS-IS servers (host:port) to forward each position to, alongside `server`.
    /// Every server shares the same login.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_servers: Vec<String>,
    #[serde(rename = "source")]
    pub sources: Vec<DprsSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DprsSource {
    pub system: String,
    /// The reflector modules it covers (D-STAR and M17; the other modes have none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub modules: String,
    /// The gateway's IP address; left out, any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
    /// The callsign the gateway links with; left out or "*", any.
    #[serde(default = "any")]
    pub peer: String,
    /// Callsigns, or "*" for every station.
    pub stations: Vec<String>,
}

fn any() -> String {
    "*".into()
}

impl DprsSource {
    pub fn takes_address(&self, ip: IpAddr) -> bool {
        self.address
            .is_none_or(|a| olu_core::net::canonical(a) == olu_core::net::canonical(ip))
    }

    /// `peer`: the gateway's callsign without suffix.
    pub fn takes_peer(&self, peer: &str) -> bool {
        self.peer == "*" || self.peer.eq_ignore_ascii_case(peer)
    }

    /// `station`: a callsign without suffix. "*" takes only what looks like one, and not the
    /// placeholder of a radio nobody has set up.
    pub fn takes_station(&self, station: &str) -> bool {
        self.stations.iter().any(|s| {
            if s == "*" {
                (3..=8).contains(&station.len())
                    && station.bytes().all(|b| b.is_ascii_alphanumeric())
                    && station.bytes().any(|b| b.is_ascii_digit())
                    && station.bytes().any(|b| b.is_ascii_alphabetic())
                    && !station.eq_ignore_ascii_case("N0CALL")
            } else {
                s.eq_ignore_ascii_case(station)
            }
        })
    }
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(format!("global.dprs: {}", message.into()))
}

/// The APRS-IS passcode of a callsign (the SSID does not count).
fn passcode(login: &str) -> u16 {
    let call = login.split('-').next().unwrap_or_default().to_ascii_uppercase();
    let hash = call.bytes().enumerate().fold(0x73e2, |hash, (i, b)| {
        hash ^ if i % 2 == 0 { u16::from(b) << 8 } else { u16::from(b) }
    });
    hash & 0x7fff
}

impl Dprs {
    /// Whether positions go to APRS-IS, rather than only to the map.
    pub fn sends(&self) -> bool {
        !(self.server.is_empty() && self.login.is_empty() && self.passcode_file.is_empty())
    }

    pub(crate) fn validate(
        &self,
        systems: &[System],
        callsign_lookup: bool,
    ) -> Result<(), ConfigError> {
        let valid_server = self.server.rsplit_once(':').is_some_and(|(host, port)| {
            let valid_host =
                if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                    ip.parse::<std::net::Ipv6Addr>().is_ok()
                } else {
                    !host.is_empty()
                        && host
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                };
            valid_host && port.parse::<u16>().is_ok_and(|p| p != 0)
        });
        if !self.sends() && !self.show_on_map {
            return Err(invalid(
                "set server and login to send positions to APRS-IS, or show_on_map",
            ));
        }
        if self.public_map && !self.show_on_map {
            return Err(invalid("public_map needs show_on_map"));
        }
        if self.sends() && !valid_server {
            return Err(invalid("server must be host:port"));
        }
        for extra in &self.extra_servers {
            let ok = extra.rsplit_once(':').is_some_and(|(host, port)| {
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                    && port.parse::<u16>().is_ok_and(|p| p != 0)
            });
            if !ok {
                return Err(invalid(format!("extra server {extra} must be host:port")));
            }
        }
        if self.sends() && !valid_address(&self.login) {
            return Err(invalid("set a valid APRS-IS login"));
        }
        if self.sources.is_empty() {
            return Err(invalid("configure at least one direct RF source"));
        }
        for source in &self.sources {
            let mode = systems
                .iter()
                .find(|s| s.name == source.system)
                .map(|s| &s.mode);
            let modules = match mode {
                Some(Mode::DstarReflector { modules, .. } | Mode::M17Reflector { modules, .. }) => {
                    modules.as_str()
                }
                Some(Mode::YsfReflector { .. }) => "",
                Some(Mode::Master { .. } | Mode::NxdnReflector { .. }) if callsign_lookup => "",
                Some(Mode::NxdnReflector { .. }) => {
                    return Err(invalid(format!(
                        "{}: an NXDN source needs global.callsign_lookup, for the callsigns of NXDN IDs",
                        source.system
                    )));
                }
                Some(Mode::Master { .. }) => {
                    return Err(invalid(format!(
                        "{}: a DMR source needs global.callsign_lookup, for the callsigns of radio IDs",
                        source.system
                    )));
                }
                _ => {
                    return Err(invalid(format!(
                        "{} is not a D-STAR, M17, YSF or NXDN reflector or a DMR master",
                        source.system
                    )));
                }
            };
            if modules.is_empty() != source.modules.is_empty()
                || !source.modules.chars().all(|m| modules.contains(m))
            {
                return Err(invalid(format!(
                    "{}: {}",
                    source.system,
                    if modules.is_empty() {
                        "this mode has no modules to select"
                    } else {
                        "select existing reflector modules"
                    }
                )));
            }
            if source
                .address
                .map(olu_core::net::canonical)
                .is_some_and(|address| {
                    address.is_unspecified()
                        || address.is_multicast()
                        || matches!(address, IpAddr::V4(ip) if ip.is_broadcast())
                })
            {
                return Err(invalid(format!(
                    "{}: address must be a direct RF gateway IP",
                    source.system
                )));
            }
            let callsign = |v: &str| {
                v == "*" || (3..=8).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric())
            };
            if !callsign(&source.peer)
                || source.stations.is_empty()
                || !source.stations.iter().all(|s| callsign(s))
            {
                return Err(invalid(format!(
                    "{}: set a peer callsign and at least one station callsign",
                    source.system
                )));
            }
        }
        Ok(())
    }

    /// The login's passcode: from `passcode_file`, or worked out from its callsign.
    pub fn read_passcode(&self) -> Result<String, ConfigError> {
        if self.passcode_file.is_empty() {
            return Ok(passcode(&self.login).to_string());
        }
        let mut data = String::new();
        std::fs::File::open(&self.passcode_file)
            .and_then(|f| f.take(32).read_to_string(&mut data))
            .map_err(|source| ConfigError::Io {
                path: self.passcode_file.clone(),
                source,
            })?;
        let passcode = data.trim_end_matches(['\r', '\n']);
        if data.len() == 32
            || !(1..=5).contains(&passcode.len())
            || !passcode.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid("passcode_file must contain an APRS-IS passcode"));
        }
        Ok(passcode.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_system() -> System {
        System {
            name: "M17-REFL".into(),
            enabled: true,
            mode: Mode::M17Reflector {
                callsign: "M17-REFL".into(),
                modules: "A".into(),
                max_clients: 16,
            },
            secret: Default::default(),
            listen: String::new(),
            group_hangtime_secs: 0,
            unit: false,
            acl: None,
            allow: Vec::new(),
            deny: Vec::new(),
            max_pps_per_source: None,
        }
    }

    fn valid_source() -> DprsSource {
        DprsSource {
            system: "M17-REFL".into(),
            modules: "A".into(),
            address: None,
            peer: "*".into(),
            stations: vec!["N0CALL".into()],
        }
    }

    fn valid_dprs() -> Dprs {
        Dprs {
            server: "rotate.aprs2.net:14580".into(),
            login: "N0CALL-10".into(),
            passcode_file: "/tmp/olu-aprs-is.pass".into(),
            show_on_map: false,
            public_map: false,
            sources: vec![valid_source()],
            extra_servers: Vec::new(),
        }
    }

    #[test]
    fn passcode_from_the_login() {
        for login in ["N0CALL", "n0call", "N0CALL-10"] {
            assert_eq!(passcode(login), 13023, "{login}");
        }
        let mut d = valid_dprs();
        d.passcode_file = String::new();
        assert!(d.validate(&[valid_system()], false).is_ok());
        assert_eq!(d.read_passcode().unwrap(), "13023");
        d.passcode_file = "/nonexistent/passcode".into();
        assert!(d.read_passcode().is_err());
    }

    #[test]
    fn extra_servers_round_trip() {
        let mut d = valid_dprs();
        d.extra_servers = vec!["aprs.fi:14580".into(), "noam.aprs2.net:14580".into()];
        let s = toml::to_string(&d).unwrap();
        let d2: Dprs = toml::from_str(&s).unwrap();
        assert_eq!(
            d2.extra_servers,
            vec!["aprs.fi:14580", "noam.aprs2.net:14580"]
        );
    }

    #[test]
    fn extra_servers_empty_by_default() {
        let d: Dprs = toml::from_str(
            r#"server = "rotate.aprs2.net:14580"
login = "N0CALL-10"
passcode_file = "/tmp/p"

[[source]]
system = "DMR-MASTER"
stations = ["N0CALL"]"#,
        )
        .unwrap();
        assert!(d.extra_servers.is_empty());
    }

    #[test]
    fn extra_servers_validate_accepts_good() {
        let mut d = valid_dprs();
        d.extra_servers = vec!["aprs.fi:14580".into()];
        assert!(d.validate(&[valid_system()], false).is_ok());
    }

    #[test]
    fn extra_servers_validate_rejects_bad_port() {
        let mut d = valid_dprs();
        d.extra_servers = vec!["aprs.fi:0".into()];
        assert!(d.validate(&[valid_system()], false).is_err());
    }

    #[test]
    fn extra_servers_validate_rejects_not_host_port() {
        let mut d = valid_dprs();
        d.extra_servers = vec!["notaport".into()];
        assert!(d.validate(&[valid_system()], false).is_err());
    }

    #[test]
    fn extra_servers_validate_rejects_empty() {
        let mut d = valid_dprs();
        d.extra_servers = vec!["".into()];
        assert!(d.validate(&[valid_system()], false).is_err());
    }
}
