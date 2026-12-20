use crate::{ConfigError, Mode, System};
use olu_dstar::dprs::valid_address;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::net::IpAddr;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dprs {
    pub server: String,
    pub login: String,
    pub passcode_file: String,
    #[serde(rename = "source")]
    pub sources: Vec<DprsSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DprsSource {
    pub system: String,
    pub modules: String,
    pub address: IpAddr,
    pub peer: String,
    pub stations: Vec<String>,
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(format!("global.dprs: {}", message.into()))
}

impl Dprs {
    pub(crate) fn validate(&self, systems: &[System]) -> Result<(), ConfigError> {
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
        if !valid_server {
            return Err(invalid("server must be host:port"));
        }
        if !valid_address(&self.login) || self.passcode_file.is_empty() {
            return Err(invalid("set a valid APRS-IS login and passcode_file"));
        }
        if self.sources.is_empty() {
            return Err(invalid("configure at least one direct RF source"));
        }
        for source in &self.sources {
            let allowed = systems
                .iter()
                .find(|s| s.name == source.system)
                .and_then(|s| match &s.mode {
                    Mode::DstarReflector { modules, .. } | Mode::M17Reflector { modules, .. } => {
                        Some(modules)
                    }
                    _ => None,
                });
            let Some(allowed) = allowed else {
                return Err(invalid(format!(
                    "{} is not a D-STAR or M17 reflector",
                    source.system
                )));
            };
            if source.modules.is_empty() || !source.modules.chars().all(|m| allowed.contains(m)) {
                return Err(invalid(format!(
                    "{}: select existing reflector modules",
                    source.system
                )));
            }
            let address = olu_core::net::canonical(source.address);
            if address.is_unspecified()
                || address.is_multicast()
                || matches!(address, IpAddr::V4(ip) if ip.is_broadcast())
            {
                return Err(invalid(format!(
                    "{}: address must be a direct RF gateway IP",
                    source.system
                )));
            }
            let callsign = |v: &str| {
                (3..=8).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric())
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

    pub fn read_passcode(&self) -> Result<String, ConfigError> {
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
