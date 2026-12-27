//! OpenLink Universal configuration (TOML, schema version 1).
//!
//! Secrets are given as `passphrase = "..."`, `passphrase_file = "/run/secrets/x"` or
//! `passphrase_env = "VAR"` and are resolved at load time; they are never written back or logged.

use olu_core::{Acl, DMR_ID_MAX, PEER_ID_MAX};
use olu_m17::Address;
use olu_router::bridge::{BridgeSpec as PassBridgeSpec, Member};
use olu_router::{BridgeSpec, RuleSpec, TimerType};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

mod dprs;
pub use dprs::{Dprs, DprsSource};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("parsing TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("unsupported config version {0} (this build supports {SCHEMA_VERSION})")]
    Version(u32),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub global: Global,
    #[serde(default)]
    pub api: Api,
    #[serde(default)]
    pub mcp: Mcp,
    #[serde(default, rename = "system")]
    pub systems: Vec<System>,
    #[serde(default, rename = "bridge")]
    pub bridges: Vec<Bridge>,
    #[serde(default, rename = "m17_bridge", skip_serializing_if = "Vec::is_empty")]
    pub m17_bridges: Vec<PassBridge>,
    #[serde(default, rename = "ysf_bridge", skip_serializing_if = "Vec::is_empty")]
    pub ysf_bridges: Vec<PassBridge>,
    #[serde(default, rename = "dstar_bridge", skip_serializing_if = "Vec::is_empty")]
    pub dstar_bridges: Vec<PassBridge>,
    #[serde(default, rename = "nxdn_bridge", skip_serializing_if = "Vec::is_empty")]
    pub nxdn_bridges: Vec<PassBridge>,
    #[serde(default, rename = "p25_bridge", skip_serializing_if = "Vec::is_empty")]
    pub p25_bridges: Vec<PassBridge>,
    /// Analog (8 kHz PCM) bridges between USRP and IAX2 systems. `[[usrp_bridge]]` is accepted
    /// as an older name.
    #[serde(default, rename = "analog_bridge", alias = "usrp_bridge", skip_serializing_if = "Vec::is_empty")]
    pub analog_bridges: Vec<PassBridge>,
    /// Bridges across modes: audio is transcoded between them.
    #[serde(default, rename = "cross_bridge", skip_serializing_if = "Vec::is_empty")]
    pub cross_bridges: Vec<CrossBridge>,
    #[serde(default)]
    pub codecs: Codecs,
    /// Register the reflector in the XLX directory (the XLX host list hotspots download).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xlx_callhome: Option<XlxCallHome>,
}

/// XLX directory registration. The ownership hash is kept in `global.data_dir`. Changes apply
/// with the rest of the configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XlxCallHome {
    /// "XLX" and three letters or digits, e.g. "XLX999".
    pub reflector: String,
    /// Dashboard link shown in the directory.
    #[serde(default)]
    pub dashboard_url: String,
    #[serde(default)]
    pub country: String,
    /// Up to 100 characters.
    #[serde(default)]
    pub comment: String,
    /// Address to list instead of the one the directory sees the report come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_ip: Option<String>,
    #[serde(default = "d_xlx_server")]
    pub server_url: String,
    /// Seconds between reports (300 or more).
    #[serde(default = "d_xlx_push")]
    pub push_secs: u64,
}

fn d_xlx_server() -> String {
    "http://xlxapi.rlx.lu/api.php".into()
}
fn d_xlx_push() -> u64 {
    600
}

/// A bridge between systems of different modes. Each mode's members also hear each other
/// directly (no transcoding); between modes the audio is decoded once and encoded once per mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrossBridge {
    pub name: String,
    /// As in the mode's own bridges: "SYSTEM:MODULE" for M17 and D-STAR, a system name (or
    /// "SYSTEM:NODE") for USRP and IAX2, a system name for P25, and "SYSTEM:TS:TG" for DMR.
    pub members: Vec<String>,
    /// M17 source address (and D-STAR MY callsign) for audio from a mode without callsigns
    /// (USRP, AllStar, P25).
    #[serde(default = "d_xc_callsign")]
    pub callsign: String,
    /// P25 and DMR source ID for audio whose source is not a number (M17 callsigns, USRP).
    #[serde(default = "d_xc_radio_id")]
    pub radio_id: u32,
    /// NXDN source ID (1-65535) for the same; defaults to radio_id when that fits.
    #[serde(default)]
    pub nxdn_id: Option<u16>,
    /// YSF voice mode the bridge sends: "dn" (V/D mode 2, AMBE+2; the default) or "vw" (Voice
    /// FR, full-rate IMBE). Both are received.
    #[serde(default = "d_ysf_mode")]
    pub ysf_mode: String,
    /// Streams the bridge transcodes at once; one more is refused (and counted) until one ends.
    /// 0, the default, sets no limit. See CODEC_SUPPORT.md for what a core carries.
    #[serde(default)]
    pub max_streams: u32,
    /// Level control between vocoders: each talker brought towards `level_dbfs` and soft-
    /// limited before re-encoding. On by default; off passes decoded audio unchanged.
    #[serde(default = "d_true")]
    pub level_control: bool,
    /// Speech level the level control aims for, dBFS RMS (-30 to -10; default -18).
    #[serde(default = "d_level_dbfs")]
    pub level_dbfs: f64,
    /// High-pass filter on analog audio (USRP, AllStar) entering the bridge, Hz: removes CTCSS
    /// tones and hum a node passes on. 100-600, or 0 for none; default 300.
    #[serde(default = "d_analog_highpass_hz")]
    pub analog_highpass_hz: u16,
    /// Turns the hiss on analog audio (a node's receiver, its sound card) down between words,
    /// so it is not brought up by level control and rendered as warble by a vocoder. On by
    /// default.
    #[serde(default = "d_true")]
    pub analog_noise_reduction: bool,
}

fn d_analog_highpass_hz() -> u16 {
    300
}

fn d_level_dbfs() -> f64 {
    -18.0
}

fn d_ysf_mode() -> String {
    "dn".into()
}

impl CrossBridge {
    /// The NXDN source ID: nxdn_id, else radio_id if it fits 16 bits.
    pub fn nxdn_source(&self) -> Option<u16> {
        self.nxdn_id.or_else(|| u16::try_from(self.radio_id).ok()).filter(|&v| v > 0)
    }
}

fn d_xc_radio_id() -> u32 {
    1
}

fn d_xc_callsign() -> String {
    "OLU".into()
}

/// Codec providers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Codecs {
    /// The Codec2 shared library; found by its usual names when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec2_library: Option<String>,
    /// `libolu_tcd.so`, built with providers/tcd/build.sh: IMBE, D-STAR AMBE and AMBE+2. Not
    /// loaded unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcd_library: Option<String>,
    /// DVSI vocoder chips (ThumbDV, DV3000, USB-3000/3003, AMBEserver), preferred over the
    /// software providers for D-STAR AMBE and AMBE+2.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dvsi: Vec<DvsiDevice>,
}

/// One DVSI device: `serial` (a USB or UART port) or `server` (an AMBEserver, `host:port`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DvsiDevice {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Serial speed: 460800 for a ThumbDV, 230400 for a DV3000 board.
    #[serde(default = "default_dvsi_baud")]
    pub baud: u32,
    /// RTS/CTS flow control on the serial port.
    #[serde(default = "d_true")]
    pub flow_control: bool,
    /// 1 for an AMBE-3000, 3 for an AMBE-3003.
    #[serde(default = "default_dvsi_channels")]
    pub channels: u8,
    /// Chip gains in dB.
    #[serde(default)]
    pub gain_in: i8,
    #[serde(default)]
    pub gain_out: i8,
}

fn default_dvsi_baud() -> u32 {
    460800
}

fn default_dvsi_channels() -> u8 {
    1
}

/// The modes a cross bridge can join, by the codec family their audio uses.
pub fn cross_family(m: &Mode) -> Option<&'static str> {
    if m.is_m17() {
        Some("m17")
    } else if m.is_usrp() || m.is_iax2() || m.is_echolink() {
        Some("analog")
    } else if m.is_p25() {
        Some("p25")
    } else if m.is_dstar() {
        Some("dstar")
    } else if m.is_dmr() {
        Some("dmr")
    } else if m.is_nxdn() {
        Some("nxdn")
    } else if m.is_ysf() {
        Some("ysf")
    } else {
        None
    }
}

/// The router member name standing for a cross bridge's transcoder.
pub fn cross_system(bridge: &str) -> String {
    format!("xc:{bridge}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Global {
    #[serde(default = "d_ping")]
    pub ping_time_secs: u64,
    #[serde(default = "d_missed")]
    pub max_missed: u32,
    #[serde(default)]
    pub acl: Option<AclConfig>,
    /// Packets per second one source address may send to a system before the rest are dropped
    /// (with a burst of twice that). 0 turns the limit off. A system can set its own.
    #[serde(default = "d_pps")]
    pub max_pps_per_source: u32,
    /// Where olud keeps state across restarts: recent calls (last heard) and the callsign list.
    /// Unset: nothing is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    /// Show callsigns and first names for DMR and P25 radio IDs, from the RadioID.net user list,
    /// and for NXDN IDs from RadioID.net's NXDN list when there is an NXDN system (both
    /// downloaded into data_dir and refreshed daily).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub callsign_lookup: bool,
    /// Where the user list comes from: CSV with RADIO_ID, CALLSIGN, FIRST_NAME first.
    #[serde(default = "d_callsign_url")]
    pub callsign_url: String,
    /// Addresses of services that check whether masters are up by logging in without the
    /// passphrase. Their refused logins are logged at debug level instead of as warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_checkers: Vec<std::net::IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dprs: Option<Dprs>,
}

impl Default for Global {
    fn default() -> Global {
        Global { ping_time_secs: d_ping(), max_missed: d_missed(), acl: None, max_pps_per_source: d_pps(), data_dir: None, callsign_lookup: false, callsign_url: d_callsign_url(), status_checkers: vec![], dprs: None }
    }
}

fn d_pps() -> u32 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Api {
    /// Bind address for the REST/WebSocket API and web UI. Defaults to loopback only.
    #[serde(default = "d_api")]
    pub listen: String,
    #[serde(default = "d_true")]
    pub enabled: bool,
    /// Users and API tokens (managed with `olud user` or the API). Without it the API is
    /// read-only and open to whoever can reach it: keep it on loopback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users_file: Option<String>,
    /// Append-only audit log (JSON lines). Recent entries are also kept in memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_file: Option<String>,
    /// Dedicated key store for the admin Keys page, in NAME=value format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_file: Option<String>,
    /// PEM certificate chain and private key: serve HTTPS instead of HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_key: Option<String>,
    /// Show live calls, last heard and system states (no addresses) without logging in.
    #[serde(default)]
    pub public_dashboard: bool,
    /// Serve `/metrics` without a token.
    #[serde(default)]
    pub metrics_public: bool,
    /// How long a login lasts.
    #[serde(default = "d_session_hours")]
    pub session_hours: u32,
    /// Configuration backups kept when the API writes the file.
    #[serde(default = "d_backups")]
    pub backups: usize,
    /// Reverse proxies (addresses or CIDR blocks) whose `X-Forwarded-For` and
    /// `X-Forwarded-Proto` are believed: the client address then comes from the header (for
    /// login throttling, rate limits and the audit log), and `https` there marks the session
    /// cookie Secure and sends HSTS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<String>,
    /// Requests per second one client address may make (twice that in a burst); 0 for no limit.
    #[serde(default = "d_api_rate")]
    pub max_requests_per_second: u32,
    /// Allow a non-loopback API without TLS (or a trusted proxy) or without users. Only for a
    /// network you control: passwords and tokens would cross it in the clear.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
}

/// The Model Context Protocol server at `/mcp` (on the `[api]` listener). Changes apply without a
/// restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mcp {
    /// Serve talkgroups, bridges, reflectors and radio settings to look up: to anyone with
    /// `api.public_dashboard`, otherwise to a token.
    #[serde(default)]
    pub enabled: bool,
    /// Let holders of an MCP token add things, and change those in `editable`.
    #[serde(default)]
    pub editing: bool,
    /// What may be changed, as "KIND/NAME": "bridge/Club net", "system/M17-REFLECTOR",
    /// "cross_bridge/LINK". What is added through the MCP server is listed by it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editable: Vec<String>,
}

impl Api {
    /// The parsed `trusted_proxies`.
    pub fn proxies(&self) -> Result<Vec<olu_core::IpNet>, ConfigError> {
        self.trusted_proxies.iter().map(|p| p.parse::<olu_core::IpNet>().map_err(|e| ConfigError::Invalid(format!("api.trusted_proxies {p:?}: {e}")))).collect()
    }

    /// True if `listen` is a loopback address (or `localhost`).
    pub fn loopback_only(&self) -> bool {
        let host = self.listen.rsplit_once(':').map_or(self.listen.as_str(), |(h, _)| h).trim_start_matches('[').trim_end_matches(']');
        host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

impl Default for Api {
    fn default() -> Api {
        Api {
            listen: d_api(),
            enabled: true,
            users_file: None,
            audit_file: None,
            keys_file: None,
            tls_cert: None,
            tls_key: None,
            public_dashboard: false,
            metrics_public: false,
            session_hours: d_session_hours(),
            backups: d_backups(),
            trusted_proxies: vec![],
            max_requests_per_second: d_api_rate(),
            insecure: false,
        }
    }
}

/// ACL strings, e.g. `"DENY:1"`, `"PERMIT:3100,91"`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AclConfig {
    pub registration: Option<String>,
    pub subscriber: Option<String>,
    pub tg_ts1: Option<String>,
    pub tg_ts2: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Secret {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase_env: Option<String>,
}

impl Secret {
    pub fn is_set(&self) -> bool {
        self.passphrase.is_some() || self.passphrase_file.is_some() || self.passphrase_env.is_some()
    }

    /// The secret if one is configured.
    pub fn resolve_optional(&self, what: &str) -> Result<Option<String>, ConfigError> {
        if !self.is_set() {
            return Ok(None);
        }
        let b = self.resolve(what)?;
        String::from_utf8(b).map(Some).map_err(|_| ConfigError::Invalid(format!("{what}: secret is not UTF-8")))
    }

    pub fn resolve(&self, what: &str) -> Result<Vec<u8>, ConfigError> {
        let n = [&self.passphrase, &self.passphrase_file, &self.passphrase_env].iter().filter(|o| o.is_some()).count();
        if n != 1 {
            return Err(ConfigError::Invalid(format!("{what}: set exactly one of passphrase, passphrase_file, passphrase_env")));
        }
        if let Some(p) = &self.passphrase {
            return Ok(p.clone().into_bytes());
        }
        if let Some(f) = &self.passphrase_file {
            let s = std::fs::read_to_string(f).map_err(|e| ConfigError::Io { path: f.clone(), source: e })?;
            return Ok(s.trim_end_matches(['\r', '\n']).as_bytes().to_vec());
        }
        let var = self.passphrase_env.as_ref().expect("counted");
        std::env::var(var).map(String::into_bytes).map_err(|_| ConfigError::Invalid(format!("{what}: environment variable {var} is not set")))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Iax2Profile {
    #[default]
    Plain,
    Allstar,
}

fn d_radio() -> String {
    "radio".into()
}

/// An outbound IAX2 call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Call {
    /// host:port (port 4569 if left out). Give this or `peer`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// A `[[system.peer]]` that registers with us: called where it registered from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default = "d_radio")]
    pub user: String,
    /// Number to dial; on AllStar, the node to link to.
    pub exten: String,
    /// Which of this system's nodes places the call (AllStar virtual nodes); the system's
    /// `node` if left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The user's secret, for MD5 authentication. Optional.
    #[serde(flatten)]
    pub secret: Secret,
}

/// Inbound IAX2 calls to answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Accept {
    #[serde(default = "d_radio")]
    pub user: String,
    /// Number callers must dial; on AllStar, this node's number.
    pub exten: String,
    /// Caller numbers (AllStar nodes) allowed, "*" for any. On AllStar an empty list allows none.
    #[serde(default)]
    pub from: Vec<String>,
    /// If set, callers must authenticate (MD5).
    #[serde(flatten)]
    pub secret: Secret,
}

/// A registration to keep with an IAX2 server, so it can call us.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Register {
    /// host:port (port 4569 if left out).
    pub to: String,
    pub user: String,
    /// Seconds between registrations we ask for; the server decides.
    #[serde(default = "d_refresh")]
    pub refresh: u16,
    /// Required: registration is always authenticated (MD5).
    #[serde(flatten)]
    pub secret: Secret,
}

/// A login on a PBX, for calls placed only when asked (weather alerts to a page group or a
/// phone). Never dialled on its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Trunk {
    pub name: String,
    /// host:port (port 4569 if left out).
    pub to: String,
    #[serde(default = "d_radio")]
    pub user: String,
    /// Dialplan context the numbers are dialled in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The user's secret, for MD5 authentication. Optional.
    #[serde(flatten)]
    pub secret: Secret,
}

/// A peer that may register with this system (and then be called with `peer = "<user>"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Peer {
    pub user: String,
    /// Required: registration is always authenticated (MD5).
    #[serde(flatten)]
    pub secret: Secret,
}

fn d_refresh() -> u16 {
    60
}

/// An AllStar system that is a hub node: registered with the AllStar network, open to any node
/// whose address matches the network's lookup, relaying audio between the nodes linked to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Iax2Hub {
    /// Register `node` with the AllStar network, so other nodes can find it.
    #[serde(default = "d_true")]
    pub register: bool,
    /// The node's AllStar password, needed to register.
    #[serde(flatten)]
    pub password: Secret,
    /// Nodes allowed to link in; empty allows any (after the address check). "*" also allows any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Nodes never allowed to link in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// Refuse a node whose address does not match the network's lookup for its number.
    #[serde(default = "d_true")]
    pub verify_ip: bool,
    /// Nodes to link to and keep linked: a node number, or `NODE@host:port` for a node the
    /// network's lookup does not know (a private node).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
}

// No deny_unknown_fields here: serde does not support it together with `flatten`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct System {
    pub name: String,
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub mode: Mode,
    #[serde(flatten)]
    pub secret: Secret,
    /// Local UDP bind address (not used by the built-in `echo` and `weather` systems).
    #[serde(default)]
    pub listen: String,
    #[serde(default = "d_hang")]
    pub group_hangtime_secs: u64,
    /// Route unit (private) calls to/from this system.
    #[serde(default)]
    pub unit: bool,
    #[serde(default)]
    pub acl: Option<AclConfig>,
    /// Only these addresses or networks may send to this system (empty: any). E.g.
    /// `["192.0.2.10", "198.51.100.0/24"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// These addresses or networks may never send to this system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// Overrides `global.max_pps_per_source` for this system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pps_per_source: Option<u32>,
}

impl System {
    fn validate_builtin(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(format!("system {}: {m}", self.name)));
        if self.secret.passphrase.is_some() || self.secret.passphrase_file.is_some() || self.secret.passphrase_env.is_some() || !self.listen.is_empty() {
            return bad("built-in systems take no listen address or passphrase".into());
        }
        match &self.mode {
            Mode::Announce { radio_id, tts, tts_sample_rate, .. } => {
                if *radio_id == 0 || *radio_id > 0xFF_FFFF {
                    return bad("radio_id must be a DMR ID (1-16777215)".into());
                }
                if tts.is_empty() || tts[0].trim().is_empty() {
                    return bad("tts must name a text-to-speech command".into());
                }
                if !(8000..=48000).contains(tts_sample_rate) {
                    return bad("tts_sample_rate must be 8000-48000".into());
                }
            }
            Mode::Echo { max_secs, .. } => {
                if !(1..=300).contains(max_secs) {
                    return bad("max_secs must be 1-300".into());
                }
            }
            Mode::Weather { radio_id, areas, tts, tts_sample_rate, poll_secs, min_severity, api, geocoder, .. } => {
                if *radio_id == 0 || *radio_id > 0xFF_FFFF {
                    return bad("radio_id must be a DMR ID (1-16777215)".into());
                }
                if areas.is_empty() {
                    return bad("needs at least one [[system.area]]".into());
                }
                for a in areas {
                    let zone_ok = |z: &str| z.len() == 6 && z[..2].chars().all(|c| c.is_ascii_uppercase()) && matches!(&z[2..3], "C" | "Z") && z[3..].chars().all(|c| c.is_ascii_digit());
                    if a.name.trim().is_empty() || a.zones.is_empty() || !a.zones.iter().all(|z| zone_ok(z)) {
                        return bad(format!("area {:?}: needs a name and NWS zones like \"WAC045\" (county) or \"WAZ101\" (forecast zone)", a.name));
                    }
                    if a.tg == 0 || a.tg > 0xFF_FFFF || !matches!(a.ts, 1 | 2) {
                        return bad(format!("area {:?}: tg must be 1-16777215 and ts 1 or 2", a.name));
                    }
                }
                if tts.is_empty() || tts[0].trim().is_empty() {
                    return bad("tts must name a text-to-speech command".into());
                }
                if !(8000..=48000).contains(tts_sample_rate) {
                    return bad("tts_sample_rate must be 8000-48000".into());
                }
                if *poll_secs < 30 {
                    return bad("poll_secs must be at least 30".into());
                }
                if !WEATHER_SEVERITIES.contains(&min_severity.to_ascii_lowercase().as_str()) {
                    return bad(format!("min_severity must be one of {}", WEATHER_SEVERITIES.join(", ")));
                }
                let local = ["http://127.", "http://localhost", "http://[::1]"].iter().any(|p| api.starts_with(p));
                if !api.starts_with("https://") && !local {
                    return bad("api must be an https:// URL".into());
                }
                let local = ["http://127.", "http://localhost", "http://[::1]"].iter().any(|p| geocoder.starts_with(p));
                if !geocoder.starts_with("https://") && !local {
                    return bad("geocoder must be an https:// URL".into());
                }
                let mut seen = std::collections::HashSet::new();
                for a in areas {
                    if !seen.insert((a.tg, a.ts)) {
                        return bad(format!("area {:?}: another area already uses TG {} on TS{}", a.name, a.tg, a.ts));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The allow and deny lists, parsed.
    pub fn ip_lists(&self) -> Result<(Vec<olu_core::IpNet>, Vec<olu_core::IpNet>), ConfigError> {
        let parse = |v: &[String], what: &str| -> Result<Vec<olu_core::IpNet>, ConfigError> {
            v.iter().map(|x| x.parse().map_err(|e: String| ConfigError::Invalid(format!("system {}: {what}: {e}", self.name)))).collect()
        };
        Ok((parse(&self.allow, "allow")?, parse(&self.deny, "deny")?))
    }

    /// Packets per second allowed from one source (0: no limit).
    pub fn pps_limit(&self, g: &Global) -> u32 {
        self.max_pps_per_source.unwrap_or(g.max_pps_per_source)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
#[allow(clippy::large_enum_variant)] // a handful per config file
pub enum Mode {
    Master {
        #[serde(default = "d_true")]
        repeat: bool,
        #[serde(default = "d_peers")]
        max_peers: usize,
    },
    Peer {
        /// host:port of the master.
        master: String,
        radio_id: u32,
        #[serde(default)]
        loose: bool,
        #[serde(default)]
        options: Option<String>,
        #[serde(default)]
        info: PeerInfo,
    },
    Openbridge {
        network_id: u32,
        /// host:port of the other side.
        target: String,
        #[serde(default)]
        both_slots: bool,
    },
    /// IPSC peer: joins an IPSC network (a c-Bridge or Motorola repeater as master). The key, if
    /// the network is authenticated, is the passphrase: up to 40 hex digits.
    #[serde(rename = "ipsc-peer")]
    IpscPeer {
        /// host:port of the IPSC master.
        master: String,
        /// This end's IPSC peer ID.
        peer_id: u32,
        /// Slots linked: "1", "2" or "both".
        #[serde(default = "d_ipsc_slots")]
        slots: String,
        #[serde(default = "d_ipsc_keepalive")]
        keepalive_secs: u64,
        /// Keepalives in a row unanswered before the master or a member is dropped.
        #[serde(default = "d_ipsc_missed")]
        max_missed: u32,
    },
    /// IPSC master: runs an IPSC network that c-Bridges and repeaters join.
    #[serde(rename = "ipsc-master")]
    IpscMaster {
        peer_id: u32,
        #[serde(default = "d_ipsc_slots")]
        slots: String,
        /// Members are dropped after keepalive_secs x max_missed without a keepalive.
        #[serde(default = "d_ipsc_keepalive")]
        keepalive_secs: u64,
        #[serde(default = "d_ipsc_missed")]
        max_missed: u32,
        #[serde(default = "d_ipsc_peers")]
        max_peers: usize,
        /// Peer IDs allowed to join; empty: any that has the key.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_peers: Vec<u32>,
    },
    /// M17 reflector that clients link to.
    #[serde(rename = "m17-reflector")]
    M17Reflector {
        /// Reflector designator sent in keepalives, e.g. "M17-OLU" (at most 7 characters, so a
        /// module letter fits in the 9th position).
        callsign: String,
        /// Module letters offered, e.g. "ABC".
        modules: String,
        #[serde(default = "d_m17_clients")]
        max_clients: usize,
    },
    /// Link to one module of a remote M17 reflector.
    #[serde(rename = "m17-client")]
    M17Client {
        /// host:port of the reflector.
        reflector: String,
        /// Callsign this link identifies as.
        callsign: String,
        module: char,
        #[serde(default)]
        listen_only: bool,
        /// Reflector designator for the destination field; learned from keepalives if unset.
        #[serde(default)]
        reflector_name: Option<String>,
    },
    /// YSF reflector that gateways (YSFGateway, hotspots) link to. One room.
    #[serde(rename = "ysf-reflector")]
    YsfReflector {
        /// Name returned in status replies (up to 16 characters).
        reflector_name: String,
        /// Description returned in status replies (up to 14 characters).
        #[serde(default)]
        description: String,
        /// 5-digit ID returned in status replies, as registered in the public host list
        /// (1-99999). Unset: derived from the name, as YSFReflector does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reflector_id: Option<u32>,
        /// Text returned in poll replies (up to 10 characters).
        #[serde(default = "d_ysf_poll_name")]
        poll_name: String,
        #[serde(default = "d_m17_clients")]
        max_clients: usize,
    },
    /// Link to a remote YSF reflector, as a gateway.
    #[serde(rename = "ysf-client")]
    YsfClient {
        /// host:port of the reflector.
        reflector: String,
        /// Gateway callsign used in polls and as the gateway field of sent frames (up to 10).
        callsign: String,
        /// Optional options string sent after linking (YSFO), e.g. a DG-ID selection.
        #[serde(default)]
        options: Option<String>,
    },
    /// D-STAR reflector (DExtra or DCS).
    #[serde(rename = "dstar-reflector")]
    DstarReflector {
        #[serde(default)]
        protocol: DstarProtocol,
        /// Reflector callsign, up to 7 characters (e.g. "XRF999").
        callsign: String,
        /// Module letters offered, e.g. "ABC".
        modules: String,
        #[serde(default = "d_m17_clients")]
        max_clients: usize,
    },
    /// NXDN reflector serving one talkgroup.
    #[serde(rename = "nxdn-reflector")]
    NxdnReflector {
        tg: u16,
        #[serde(default = "d_m17_clients")]
        max_clients: usize,
    },
    /// Link to one talkgroup of a remote NXDN reflector, as a gateway does.
    #[serde(rename = "nxdn-client")]
    NxdnClient {
        /// host:port of the reflector.
        reflector: String,
        /// Callsign sent in polls (10 characters max).
        callsign: String,
        tg: u16,
    },
    /// USRP endpoint: 8 kHz PCM to and from one peer (e.g. an AllStar node's USRP channel).
    #[serde(rename = "usrp")]
    Usrp {
        /// host:port the peer listens on.
        remote: String,
        /// Talkgroup word in sent packets.
        #[serde(default)]
        talkgroup: u32,
        /// Gain on received audio, dB (-40 to 40).
        #[serde(default)]
        rx_gain_db: f32,
        /// Gain on sent audio, dB (-40 to 40).
        #[serde(default)]
        tx_gain_db: f32,
    },
    /// EchoLink node: answers and places EchoLink connections (voice UDP 5198, control UDP 5199).
    /// The password is the system's `passphrase_file` (or `passphrase`, `passphrase_env`).
    #[serde(rename = "echolink")]
    Echolink {
        /// Node callsign as registered with EchoLink, e.g. "N0CALL-L" or a conference "*NAME*".
        callsign: String,
        #[serde(default)]
        sysop_name: String,
        #[serde(default)]
        location: String,
        #[serde(default)]
        email: String,
        #[serde(default = "d_echolink_stations")]
        max_stations: usize,
        /// Callsigns that may connect (empty: any). Named `allow_calls` in the file, since
        /// `allow` is the system's address list.
        #[serde(default, rename = "allow_calls", skip_serializing_if = "Vec::is_empty")]
        allow: Vec<String>,
        /// Callsigns that may never connect. Named `deny_calls` in the file.
        #[serde(default, rename = "deny_calls", skip_serializing_if = "Vec::is_empty")]
        deny: Vec<String>,
        /// Stations (callsigns or node numbers) to keep a link to.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<String>,
        /// Text sent to a station when it connects.
        #[serde(default)]
        welcome: String,
        /// Directory servers, tried in turn.
        #[serde(default = "d_echolink_servers")]
        servers: Vec<String>,
        /// A station is dropped after this many missed 10 s heartbeats.
        #[serde(default = "d_echolink_rtcp_timeout")]
        rtcp_timeout: u32,
    },
    /// IAX2 endpoint: places and answers calls. With `profile = "allstar"` it is an AllStarLink
    /// node that links to other nodes.
    #[serde(rename = "iax2")]
    Iax2 {
        #[serde(default)]
        profile: Iax2Profile,
        /// Caller ID number on outbound calls; on AllStar, this node's number.
        #[serde(default)]
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_name: Option<String>,
        /// Calls to place and keep up.
        #[serde(default, rename = "call", skip_serializing_if = "Vec::is_empty")]
        calls: Vec<Iax2Call>,
        /// Calls to answer.
        #[serde(default, rename = "accept", skip_serializing_if = "Vec::is_empty")]
        accepts: Vec<Iax2Accept>,
        /// Servers to register with.
        #[serde(default, rename = "register", skip_serializing_if = "Vec::is_empty")]
        registers: Vec<Iax2Register>,
        /// Peers that may register with us.
        #[serde(default, rename = "peer", skip_serializing_if = "Vec::is_empty")]
        peers: Vec<Iax2Peer>,
        /// PBX logins for calls placed on request (plain profile only).
        #[serde(default, rename = "trunk", skip_serializing_if = "Vec::is_empty")]
        trunks: Vec<Iax2Trunk>,
        #[serde(default = "d_true")]
        require_calltoken: bool,
        /// Receive jitter buffer delay in milliseconds; 0 passes voice on as it arrives.
        #[serde(default = "d_jitter_ms")]
        jitter_ms: u16,
        /// Codecs offered and accepted, in order of preference: "ulaw", "alaw", "gsm".
        #[serde(default = "d_iax2_codecs")]
        codecs: Vec<String>,
        /// This node is an AllStar hub (AllStar profile only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hub: Option<Iax2Hub>,
    },
    /// P25 Phase 1 reflector serving one talkgroup.
    #[serde(rename = "p25-reflector")]
    P25Reflector {
        tg: u32,
        #[serde(default = "d_m17_clients")]
        max_clients: usize,
    },
    /// Link to a remote P25 reflector, as a gateway does.
    #[serde(rename = "p25-client")]
    P25Client {
        /// host:port of the reflector.
        reflector: String,
        /// Callsign sent in polls (10 characters max).
        callsign: String,
        /// Talkgroup that outgoing calls are addressed to.
        tg: u32,
    },
    /// Link to one module of a remote D-STAR reflector (DExtra or DCS).
    #[serde(rename = "dstar-client")]
    DstarClient {
        #[serde(default)]
        protocol: DstarProtocol,
        /// host:port of the reflector.
        reflector: String,
        /// Station callsign, up to 7 characters.
        callsign: String,
        /// This station's module letter.
        #[serde(default = "d_own_module")]
        own_module: char,
        /// Reflector module to link.
        module: char,
        /// Remote playback module. Its echoed streams reuse the caller's stream ID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        echo_module: Option<char>,
        /// Reflector callsign for RPT2; learned from keepalives if unset.
        #[serde(default)]
        reflector_callsign: Option<String>,
    },
    /// Built in, on DMR: records each transmission bridged to it and plays it back to the same
    /// talkgroup (a "parrot" for testing radios and hotspots).
    Echo {
        /// Pause between the end of a transmission and its playback.
        #[serde(default = "d_echo_delay")]
        delay_ms: u64,
        /// Longest transmission recorded; the rest is not played back.
        #[serde(default = "d_echo_max")]
        max_secs: u64,
    },
    /// Built in, on DMR: reads National Weather Service alerts aloud on talkgroups, as they are
    /// issued and when someone keys up on an area's talkgroup.
    Weather {
        /// DMR ID the announcements come from.
        radio_id: u32,
        #[serde(rename = "area")]
        areas: Vec<WeatherArea>,
        /// Text-to-speech command: reads text on stdin and writes speech to stdout, as a WAV
        /// file or raw 16-bit mono samples at `tts_sample_rate`. E.g. `["piper", "--model",
        /// "/usr/share/piper/en_US-lessac-medium.onnx", "--output_raw"]`.
        tts: Vec<String>,
        #[serde(default = "d_tts_rate")]
        tts_sample_rate: u32,
        /// Seconds between checks for new alerts (30 at least: the service asks clients not to
        /// poll faster).
        #[serde(default = "d_wx_poll")]
        poll_secs: u64,
        /// Least severe alert read out as it is issued: "extreme", "severe", "moderate", "minor".
        #[serde(default = "d_wx_severity")]
        min_severity: String,
        /// Re-read active alerts of `min_severity` or worse this often (minutes); 0: never.
        #[serde(default)]
        repeat_mins: u64,
        /// A short two-tone attention signal before each alert.
        #[serde(default = "d_true")]
        tone: bool,
        /// Keying up briefly on an area's talkgroup reads its active alerts (or says there are
        /// none).
        #[serde(default = "d_true")]
        on_request: bool,
        /// Read alerts already active when olud starts (otherwise only new ones, and repeats).
        #[serde(default)]
        announce_on_start: bool,
        /// Alerts service base URL.
        #[serde(default = "d_wx_api")]
        api: String,
        /// Place search the web UI uses to find a city's NWS zones (a Nominatim-compatible
        /// `/search`), e.g. a self-hosted Nominatim.
        #[serde(default = "d_wx_geocoder")]
        geocoder: String,
    },
    /// Built in, on DMR: spoken announcements read into DMR bridges, now or on a schedule. The
    /// announcements are kept in `global.data_dir` (announcements.json) and edited from the web
    /// UI or the API, without a restart; this system needs no bridge rules.
    Announce {
        /// DMR ID the announcements come from.
        radio_id: u32,
        /// Text-to-speech command, as for `weather`.
        tts: Vec<String>,
        #[serde(default = "d_tts_rate")]
        tts_sample_rate: u32,
        /// A short two-tone attention signal before each announcement.
        #[serde(default)]
        tone: bool,
    },
}

/// One area a `weather` system covers: its NWS zones and the talkgroup it is read on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeatherArea {
    /// Spoken name, e.g. "Mason County".
    pub name: String,
    /// NWS county and forecast zones, e.g. `["WAC045"]` (look a place up at
    /// `https://api.weather.gov/points/LAT,LON`).
    pub zones: Vec<String>,
    pub tg: u32,
    #[serde(default = "d_ts1")]
    pub ts: u8,
    /// Numbers on a PBX called with each new alert for this area.
    #[serde(default, rename = "call", skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<WeatherCall>,
}

/// How a number called with weather alerts behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeatherCallKind {
    /// A page group: answered at once, played over the phones' speakers.
    Page,
    /// A phone: rings until someone picks up.
    Phone,
}

/// A number on a PBX to call with an area's new alerts, through a trunk of an `iax2` system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeatherCall {
    /// The `iax2` system (plain profile).
    pub system: String,
    /// Its `[[system.trunk]]`.
    pub trunk: String,
    /// Page group or extension number.
    pub exten: String,
    pub kind: WeatherCallKind,
    /// How long a phone may ring, seconds (5-120; 45 if left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ring_secs: Option<u16>,
    /// How many times the alert is played on the call (1-3; 1 for a page, 2 for a phone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plays: Option<u8>,
}

impl WeatherCall {
    pub fn ring_secs(&self) -> u16 {
        self.ring_secs.unwrap_or(45)
    }
    pub fn plays(&self) -> u8 {
        self.plays.unwrap_or(match self.kind {
            WeatherCallKind::Page => 1,
            WeatherCallKind::Phone => 2,
        })
    }
}

/// Severities, least to most severe, as the alerts service names them.
pub const WEATHER_SEVERITIES: [&str; 4] = ["minor", "moderate", "severe", "extreme"];

impl Mode {
    /// Systems that run inside olud (no socket, no passphrase).
    pub fn is_builtin(&self) -> bool {
        matches!(self, Mode::Echo { .. } | Mode::Weather { .. } | Mode::Announce { .. })
    }
    pub fn is_m17(&self) -> bool {
        matches!(self, Mode::M17Reflector { .. } | Mode::M17Client { .. })
    }
    pub fn is_ysf(&self) -> bool {
        matches!(self, Mode::YsfReflector { .. } | Mode::YsfClient { .. })
    }
    pub fn is_dstar(&self) -> bool {
        matches!(self, Mode::DstarReflector { .. } | Mode::DstarClient { .. })
    }
    pub fn is_nxdn(&self) -> bool {
        matches!(self, Mode::NxdnReflector { .. } | Mode::NxdnClient { .. })
    }
    pub fn is_usrp(&self) -> bool {
        matches!(self, Mode::Usrp { .. })
    }
    pub fn is_iax2(&self) -> bool {
        matches!(self, Mode::Iax2 { .. })
    }
    pub fn is_echolink(&self) -> bool {
        matches!(self, Mode::Echolink { .. })
    }

    /// An AllStar IAX2 system's node numbers: `node`, nodes its calls link from, and nodes
    /// its accepts answer for. Empty for other systems.
    pub fn iax2_nodes(&self) -> Vec<String> {
        let Mode::Iax2 { profile: Iax2Profile::Allstar, node, calls, accepts, .. } = self else { return vec![] };
        let mut v = vec![node.clone()];
        for n in calls.iter().filter_map(|c| c.node.clone()).chain(accepts.iter().map(|a| a.exten.clone())) {
            if !v.contains(&n) {
                v.push(n);
            }
        }
        v
    }
    pub fn is_p25(&self) -> bool {
        matches!(self, Mode::P25Reflector { .. } | Mode::P25Client { .. })
    }
    /// Uses the DMR router (talkgroup bridges) rather than a same-mode bridge.
    pub fn is_dmr(&self) -> bool {
        !self.is_m17() && !self.is_ysf() && !self.is_dstar() && !self.is_nxdn() && !self.is_p25() && !self.is_usrp() && !self.is_iax2() && !self.is_echolink()
    }
}

/// A same-mode bridge (`[[m17_bridge]]`, `[[ysf_bridge]]`): a stream on any member is sent to
/// every other member.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PassBridge {
    pub name: String,
    /// M17: "SYSTEM:MODULE", e.g. ["REF:A", "UPLINK:C"]. YSF: system names, e.g. ["REF", "UPLINK"].
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerInfo {
    #[serde(default)]
    pub callsign: String,
    #[serde(default)]
    pub rx_freq: String,
    #[serde(default)]
    pub tx_freq: String,
    #[serde(default)]
    pub tx_power: String,
    #[serde(default = "d_cc")]
    pub color_code: String,
    #[serde(default)]
    pub latitude: String,
    #[serde(default)]
    pub longitude: String,
    #[serde(default)]
    pub height: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "d_slots")]
    pub slots: String,
    #[serde(default)]
    pub url: String,
    #[serde(default = "d_sw")]
    pub software_id: String,
    #[serde(default = "d_pkg")]
    pub package_id: String,
}

impl Default for PeerInfo {
    fn default() -> PeerInfo {
        toml::from_str("").expect("all fields default")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bridge {
    pub name: String,
    #[serde(rename = "rule")]
    pub rules: Vec<RuleSpec>,
}

fn d_ping() -> u64 { 5 }
fn d_missed() -> u32 { 3 }
fn d_api() -> String { "127.0.0.1:8080".into() }
fn d_api_rate() -> u32 { 50 }
fn d_callsign_url() -> String { "https://radioid.net/static/user.csv".into() }
fn d_echo_delay() -> u64 { 1000 }
fn d_echo_max() -> u64 { 60 }
fn d_tts_rate() -> u32 { 22050 }
fn d_wx_poll() -> u64 { 60 }
fn d_wx_severity() -> String { "moderate".into() }
/// Defaults for a `weather` system's `api` and `geocoder`.
pub const WEATHER_API: &str = "https://api.weather.gov";
pub const WEATHER_GEOCODER: &str = "https://nominatim.openstreetmap.org";
fn d_wx_api() -> String { WEATHER_API.into() }
fn d_wx_geocoder() -> String { WEATHER_GEOCODER.into() }
fn d_ts1() -> u8 { 1 }
fn d_session_hours() -> u32 { 12 }
fn d_backups() -> usize { 20 }
pub const IAX2_CODECS: [&str; 3] = ["ulaw", "alaw", "gsm"];

fn d_iax2_codecs() -> Vec<String> {
    IAX2_CODECS.iter().map(|c| c.to_string()).collect()
}

/// Checks both IPSC roles share. A key given inline must be hex; one in a file or the
/// environment is checked when the system starts (and by `olud check`).
fn ipsc_common(s: &System, peer_id: u32, slots: &str, keepalive_secs: u64, max_missed: u32) -> Result<(), ConfigError> {
    let bad = |m: &str| Err(ConfigError::Invalid(format!("system {}: {m}", s.name)));
    if peer_id == 0 {
        return bad("peer_id must be set");
    }
    if !matches!(slots, "1" | "2" | "both") {
        return bad("slots must be \"1\", \"2\" or \"both\"");
    }
    if !(1..=60).contains(&keepalive_secs) {
        return bad("keepalive_secs must be 1-60");
    }
    if max_missed == 0 {
        return bad("max_missed must be > 0");
    }
    if let Some(k) = &s.secret.passphrase {
        if !ipsc_key_ok(k) {
            return bad("the IPSC key (passphrase) must be 1-40 hex digits");
        }
    }
    Ok(())
}

/// An IPSC authentication key as equipment takes it: 1-40 hex digits.
pub fn ipsc_key_ok(k: &str) -> bool {
    (1..=40).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_hexdigit())
}

fn d_jitter_ms() -> u16 {
    60
}

fn d_true() -> bool { true }
fn d_hang() -> u64 { 5 }
fn d_peers() -> usize { 10 }
fn d_ipsc_slots() -> String { "both".into() }
fn d_ipsc_keepalive() -> u64 { 5 }
fn d_ipsc_missed() -> u32 { 20 }
fn d_ipsc_peers() -> usize { 15 }
fn d_echolink_stations() -> usize { 20 }
fn d_echolink_rtcp_timeout() -> u32 { 10 }
fn d_echolink_servers() -> Vec<String> {
    ["nasouth.echolink.org", "naeast.echolink.org", "servers.echolink.org", "backup.echolink.org"].map(String::from).to_vec()
}

/// EchoLink voice port; the control port is the next one.
pub const ECHOLINK_VOICE_PORT: u16 = 5198;
pub const ECHOLINK_CONTROL_PORT: u16 = 5199;

/// `^[A-Z0-9]{3,8}(-[LR])?$` or `^\*[A-Z0-9-]{1,10}\*$`, any case.
fn echolink_callsign_ok(c: &str) -> bool {
    let c = c.to_ascii_uppercase();
    if let Some(inner) = c.strip_prefix('*').and_then(|x| x.strip_suffix('*')) {
        return (1..=10).contains(&inner.len()) && inner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    }
    let base = c.strip_suffix("-L").or_else(|| c.strip_suffix("-R")).unwrap_or(&c);
    (3..=8).contains(&base.len()) && base.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn d_m17_clients() -> usize { 250 }
fn d_ysf_poll_name() -> String { "OLU".into() }
fn d_own_module() -> char { 'B' }
fn d_cc() -> String { "1".into() }
fn d_slots() -> String { "3".into() }
fn d_sw() -> String { concat!("OpenLink-", env!("CARGO_PKG_VERSION")).into() }
fn d_pkg() -> String { "OLU".into() }

/// Parsed ACLs for one level (global or system).
#[derive(Debug, Clone)]
pub struct ResolvedAcls {
    pub registration: Acl,
    pub subscriber: Acl,
    pub tg_ts1: Acl,
    pub tg_ts2: Acl,
}

impl AclConfig {
    pub fn resolve(&self, what: &str) -> Result<ResolvedAcls, ConfigError> {
        let p = |s: &Option<String>, max: u32, field: &str| {
            Acl::parse(s.as_deref().unwrap_or(""), max).map_err(|e| ConfigError::Invalid(format!("{what}.acl.{field}: {e}")))
        };
        Ok(ResolvedAcls {
            registration: p(&self.registration, PEER_ID_MAX, "registration")?,
            subscriber: p(&self.subscriber, DMR_ID_MAX, "subscriber")?,
            tg_ts1: p(&self.tg_ts1, DMR_ID_MAX, "tg_ts1")?,
            tg_ts2: p(&self.tg_ts2, DMR_ID_MAX, "tg_ts2")?,
        })
    }
}

impl Config {
    pub fn from_toml(s: &str) -> Result<Config, ConfigError> {
        let mut c: Config = toml::from_str(s)?;
        if c.version != SCHEMA_VERSION {
            return Err(ConfigError::Version(c.version));
        }
        for sys in c.systems.iter_mut().filter(|x| x.mode.is_echolink() && x.listen.is_empty()) {
            sys.listen = format!("0.0.0.0:{ECHOLINK_VOICE_PORT}");
        }
        c.validate()?;
        Ok(c)
    }

    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let s = std::fs::read_to_string(path).map_err(|e| ConfigError::Io { path: path.display().to_string(), source: e })?;
        Config::from_toml(&s)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config always serialises")
    }

    /// Structural checks that do not need the network or secrets.
    /// The cross and analog bridges a system is a member of (as `NAME` or `NAME:<room>`).
    pub fn hub_bridges(&self, system: &str) -> Vec<String> {
        let mine = |m: &String| parse_member(m).is_some_and(|x| x.system == system) || self.cross_member(m).is_some_and(|x| x.system == system);
        let mut v: Vec<String> = Vec::new();
        v.extend(self.analog_bridges.iter().filter(|b| b.members.iter().any(mine)).map(|b| b.name.clone()));
        v.extend(self.cross_bridges.iter().filter(|b| b.members.iter().any(mine)).map(|b| b.name.clone()));
        v
    }

    /// The EchoLink system, if one is defined.
    pub fn echolink_system(&self) -> Option<&System> {
        self.systems.iter().find(|s| s.mode.is_echolink())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        if self.global.ping_time_secs == 0 || self.global.max_missed == 0 {
            return bad("global.ping_time_secs and global.max_missed must be > 0".into());
        }
        if self.api.tls_cert.is_some() != self.api.tls_key.is_some() {
            return bad("api.tls_cert and api.tls_key go together".into());
        }
        if self.global.data_dir.is_none() {
            if let Some(s) = self.systems.iter().find(|s| s.enabled && matches!(s.mode, Mode::Announce { .. })) {
                return bad(format!("system {}: announcements need global.data_dir (where they are kept)", s.name));
            }
        }
        if let Some(x) = &self.xlx_callhome {
            let n = x.reflector.as_bytes();
            if n.len() != 6 || &n[..3] != b"XLX" || !n[3..].iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) {
                return bad("xlx_callhome.reflector must be XLX and three letters or digits, e.g. XLX999".into());
            }
            if self.global.data_dir.is_none() {
                return bad("xlx_callhome needs global.data_dir (where the ownership hash is kept)".into());
            }
            if x.push_secs < 300 {
                return bad("xlx_callhome.push_secs must be 300 or more".into());
            }
            if x.comment.chars().count() > 100 {
                return bad("xlx_callhome.comment must be at most 100 characters".into());
            }
            if !(x.server_url.starts_with("http://") || x.server_url.starts_with("https://")) {
                return bad("xlx_callhome.server_url must be an http(s) URL".into());
            }
            if x.override_ip.as_deref().is_some_and(|ip| ip.parse::<std::net::IpAddr>().is_err()) {
                return bad("xlx_callhome.override_ip must be an IP address".into());
            }
        }
        if let Some(dprs) = &self.global.dprs {
            dprs.validate(&self.systems, self.global.callsign_lookup)?;
        }
        if self.global.callsign_lookup && self.global.data_dir.is_none() {
            return bad("global.callsign_lookup needs global.data_dir (where the user list is kept)".into());
        }
        if !self.global.callsign_url.starts_with("https://") && !self.global.callsign_url.starts_with("http://127.") {
            return bad("global.callsign_url must be an https:// URL".into());
        }
        if self.api.session_hours == 0 {
            return bad("api.session_hours must be > 0".into());
        }
        let proxies = self.api.proxies()?;
        if self.api.enabled && !self.api.loopback_only() && !self.api.insecure {
            if self.api.users_file.is_none() {
                return bad(format!("api.listen {} is not loopback but api.users_file is not set: anyone who can reach it could read the logs and live state. Set users_file, listen on 127.0.0.1, or set api.insecure = true for a network you control", self.api.listen));
            }
            if self.api.tls_cert.is_none() && proxies.is_empty() {
                return bad(format!("api.listen {} is not loopback and has neither TLS (api.tls_cert, api.tls_key) nor a TLS-terminating proxy (api.trusted_proxies): passwords would cross the network in the clear. Set one, or api.insecure = true for a network you control", self.api.listen));
            }
        }
        if let Some(a) = &self.global.acl {
            a.resolve("global")?;
        }
        let mut dvsi_names = HashSet::new();
        for d in &self.codecs.dvsi {
            if d.name.is_empty() || !dvsi_names.insert(d.name.as_str()) {
                return bad(format!("codecs.dvsi name {:?} is empty or duplicated", d.name));
            }
            if d.serial.is_some() == d.server.is_some() {
                return bad(format!("codecs.dvsi {}: set exactly one of serial, server", d.name));
            }
            if !matches!(d.channels, 1 | 3) {
                return bad(format!("codecs.dvsi {}: channels must be 1 (AMBE-3000) or 3 (AMBE-3003)", d.name));
            }
            if !matches!(d.baud, 9600 | 19200 | 38400 | 57600 | 115200 | 230400 | 460800 | 921600) {
                return bad(format!("codecs.dvsi {}: unsupported baud {}", d.name, d.baud));
            }
            if !(-90..=90).contains(&d.gain_in) || !(-90..=90).contains(&d.gain_out) {
                return bad(format!("codecs.dvsi {}: gains must be within -90..=90 dB", d.name));
            }
        }
        let mut names = HashSet::new();
        let mut listens = HashSet::new();
        for s in &self.systems {
            if s.name.is_empty() || !names.insert(s.name.as_str()) {
                return bad(format!("system name {:?} is empty or duplicated", s.name));
            }
            s.ip_lists()?;
            if !s.enabled {
                continue;
            }
            if s.mode.is_builtin() {
                s.validate_builtin()?;
                continue;
            }
            if s.listen.parse::<std::net::SocketAddr>().is_err() {
                return bad(format!("system {}: listen {:?} is not ip:port", s.name, s.listen));
            }
            if !s.mode.is_echolink() && s.listen.parse::<std::net::SocketAddr>().is_ok_and(|a| a.port() == ECHOLINK_CONTROL_PORT) {
                return bad(format!("system {}: port {ECHOLINK_CONTROL_PORT} is the EchoLink control port and cannot be used by another system", s.name));
            }
            if !listens.insert(s.listen.as_str()) && !s.listen.ends_with(":0") {
                return bad(format!("system {}: listen {} is used by another system", s.name, s.listen));
            }
            if let Some(a) = &s.acl {
                a.resolve(&format!("system {}", s.name))?;
            }
            match &s.mode {
                Mode::Peer { master, radio_id, .. } => {
                    if !master.contains(':') {
                        return bad(format!("system {}: master must be host:port", s.name));
                    }
                    if *radio_id == 0 {
                        return bad(format!("system {}: radio_id must be set", s.name));
                    }
                }
                Mode::Openbridge { target, network_id, .. } => {
                    if !target.contains(':') {
                        return bad(format!("system {}: target must be host:port", s.name));
                    }
                    if *network_id == 0 {
                        return bad(format!("system {}: network_id must be set", s.name));
                    }
                }
                Mode::IpscPeer { master, peer_id, slots, keepalive_secs, max_missed } => {
                    if !master.contains(':') {
                        return bad(format!("system {}: master must be host:port", s.name));
                    }
                    ipsc_common(s, *peer_id, slots, *keepalive_secs, *max_missed)?;
                }
                Mode::IpscMaster { peer_id, slots, keepalive_secs, max_missed, max_peers, .. } => {
                    if *max_peers == 0 {
                        return bad(format!("system {}: max_peers must be > 0", s.name));
                    }
                    ipsc_common(s, *peer_id, slots, *keepalive_secs, *max_missed)?;
                }
                Mode::Master { max_peers, .. } if *max_peers == 0 => {
                    return bad(format!("system {}: max_peers must be > 0", s.name));
                }
                Mode::Master { .. } => {}
                Mode::M17Reflector { callsign, modules, max_clients } => {
                    if callsign.is_empty() || callsign.len() > 7 || !matches!(Address::parse(callsign), Ok(Address::Callsign(_))) {
                        return bad(format!("system {}: callsign must be 1-7 M17 characters", s.name));
                    }
                    if modules.is_empty() || !modules.chars().all(|c| c.is_ascii_uppercase()) || modules.chars().collect::<HashSet<_>>().len() != modules.len() {
                        return bad(format!("system {}: modules must be distinct letters A-Z", s.name));
                    }
                    if *max_clients == 0 {
                        return bad(format!("system {}: max_clients must be > 0", s.name));
                    }
                }
                Mode::M17Client { reflector, callsign, module, .. } => {
                    if !reflector.contains(':') {
                        return bad(format!("system {}: reflector must be host:port", s.name));
                    }
                    if !matches!(Address::parse(callsign), Ok(Address::Callsign(_))) {
                        return bad(format!("system {}: callsign is not a valid M17 callsign", s.name));
                    }
                    if !module.is_ascii_uppercase() {
                        return bad(format!("system {}: module must be a letter A-Z", s.name));
                    }
                }
                Mode::YsfReflector { reflector_name, description, reflector_id, poll_name, max_clients } => {
                    if reflector_id.is_some_and(|i| !(1..=99_999).contains(&i)) {
                        return bad(format!("system {}: reflector_id must be 1-99999", s.name));
                    }
                    let text = |v: &str, max: usize| !v.is_empty() && v.len() <= max && v.bytes().all(|b| (0x20..0x7f).contains(&b));
                    if !text(reflector_name, 16) || !(description.is_empty() || text(description, 14)) || !text(poll_name, 10) {
                        return bad(format!("system {}: reflector_name (1-16), description (0-14) and poll_name (1-10) must be printable ASCII", s.name));
                    }
                    if *max_clients == 0 {
                        return bad(format!("system {}: max_clients must be > 0", s.name));
                    }
                }
                Mode::Usrp { remote, rx_gain_db, tx_gain_db, .. } => {
                    if !remote.contains(':') {
                        return bad(format!("system {}: remote must be host:port", s.name));
                    }
                    if ![rx_gain_db, tx_gain_db].iter().all(|g| (-40.0..=40.0).contains(*g)) {
                        return bad(format!("system {}: rx_gain_db and tx_gain_db must be -40 to 40", s.name));
                    }
                }
                Mode::Iax2 { profile, node, calls, accepts, registers, peers, trunks, jitter_ms, codecs, hub, .. } => {
                    if codecs.is_empty() || codecs.iter().any(|c| !IAX2_CODECS.contains(&c.as_str())) {
                        return bad(format!("system {}: codecs must list some of {IAX2_CODECS:?}", s.name));
                    }
                    if *jitter_ms > 500 {
                        return bad(format!("system {}: jitter_ms must be 0..=500", s.name));
                    }
                    if *profile == Iax2Profile::Allstar && (node.is_empty() || !node.bytes().all(|b| b.is_ascii_digit())) {
                        return bad(format!("system {}: an AllStar node needs a numeric node", s.name));
                    }
                    if let Some(h) = hub {
                        if *profile != Iax2Profile::Allstar {
                            return bad(format!("system {}: a hub needs profile = \"allstar\"", s.name));
                        }
                        let num = |n: &String| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit());
                        // A link is a node number, or `NODE@host:port` for a node not in the network's
                        // lookup (a private node).
                        let link = |l: &String| match l.split_once('@') {
                            Some((n, at)) => num(&n.to_string()) && at.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok()),
                            None => num(l),
                        };
                        if !h.links.iter().all(link) || !h.deny.iter().all(num) || !h.allow.iter().all(|n| n == "*" || num(n)) {
                            return bad(format!("system {}: hub links, allow and deny take node numbers", s.name));
                        }
                        if h.register {
                            if !h.password.is_set() {
                                return bad(format!("system {}: a hub that registers needs its node password (passphrase_file)", s.name));
                            }
                            h.password.resolve(&format!("system {} hub password", s.name))?;
                        }
                    }
                    if calls.is_empty() && accepts.is_empty() && trunks.is_empty() && hub.is_none() {
                        return bad(format!("system {}: give at least one [[system.call]], [[system.accept]] or [[system.trunk]]", s.name));
                    }
                    if !trunks.is_empty() && *profile != Iax2Profile::Plain {
                        return bad(format!("system {}: trunks are for profile = \"plain\" (a PBX)", s.name));
                    }
                    for (i, t) in trunks.iter().enumerate() {
                        if t.name.trim().is_empty() || t.to.trim().is_empty() {
                            return bad(format!("system {}: a trunk needs `name` and `to`", s.name));
                        }
                        if trunks[..i].iter().any(|x| x.name == t.name) {
                            return bad(format!("system {}: two trunks named {:?}", s.name, t.name));
                        }
                        if t.secret.passphrase.is_some() {
                            return bad(format!("system {} trunk {}: use passphrase_file or passphrase_env for the trunk secret", s.name, t.name));
                        }
                        t.secret.resolve_optional(&format!("system {} trunk {}", s.name, t.name))?;
                    }
                    for c in calls {
                        if let Some(n) = &c.node {
                            if *profile != Iax2Profile::Allstar || n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
                                return bad(format!("system {}: a call's `node` must be a node number, on an AllStar system", s.name));
                            }
                        }
                        if c.to.is_empty() == c.peer.is_none() || c.exten.is_empty() {
                            return bad(format!("system {}: a call needs `exten` and one of `to` or `peer`", s.name));
                        }
                        if let Some(p) = &c.peer {
                            if !peers.iter().any(|x| &x.user == p) {
                                return bad(format!("system {}: call to peer {p:?}, which is not a [[system.peer]]", s.name));
                            }
                        }
                        c.secret.resolve_optional(&format!("system {} call to {}", s.name, c.exten))?;
                    }
                    for a in accepts {
                        if a.exten.is_empty() {
                            return bad(format!("system {}: an accept needs `exten`", s.name));
                        }
                        a.secret.resolve_optional(&format!("system {} accept {}", s.name, a.exten))?;
                    }
                    for r in registers {
                        if r.to.is_empty() || r.user.is_empty() {
                            return bad(format!("system {}: a register needs `to` and `user`", s.name));
                        }
                        r.secret.resolve(&format!("system {} register as {}", s.name, r.user))?;
                    }
                    for (i, p) in peers.iter().enumerate() {
                        if p.user.is_empty() || peers[..i].iter().any(|q| q.user == p.user) {
                            return bad(format!("system {}: peers need a `user`, each different", s.name));
                        }
                        p.secret.resolve(&format!("system {} peer {}", s.name, p.user))?;
                    }
                }
                Mode::P25Reflector { tg, max_clients } => {
                    if *tg == 0 || *tg > 0xFF_FFFF || *max_clients == 0 {
                        return bad(format!("system {}: tg must be 1-16777215 and max_clients > 0", s.name));
                    }
                }
                Mode::P25Client { reflector, callsign, tg } => {
                    if !reflector.contains(':') {
                        return bad(format!("system {}: reflector must be host:port", s.name));
                    }
                    if callsign.is_empty() || callsign.len() > 10 || *tg == 0 || *tg > 0xFF_FFFF {
                        return bad(format!("system {}: callsign must be 1-10 characters and tg 1-16777215", s.name));
                    }
                }
                Mode::NxdnReflector { tg, max_clients } => {
                    if *tg == 0 || *max_clients == 0 {
                        return bad(format!("system {}: tg and max_clients must be > 0", s.name));
                    }
                }
                Mode::NxdnClient { reflector, callsign, tg } => {
                    if !reflector.contains(':') {
                        return bad(format!("system {}: reflector must be host:port", s.name));
                    }
                    if callsign.is_empty() || callsign.len() > 10 || *tg == 0 {
                        return bad(format!("system {}: callsign must be 1-10 characters and tg > 0", s.name));
                    }
                }
                Mode::DstarReflector { callsign, modules, max_clients, .. } => {
                    if !dstar_call_ok(callsign) {
                        return bad(format!("system {}: callsign must be 1-7 letters or digits", s.name));
                    }
                    if modules.is_empty() || !modules.chars().all(|c| c.is_ascii_uppercase()) || modules.chars().collect::<HashSet<_>>().len() != modules.len() {
                        return bad(format!("system {}: modules must be distinct letters A-Z", s.name));
                    }
                    if *max_clients == 0 {
                        return bad(format!("system {}: max_clients must be > 0", s.name));
                    }
                }
                Mode::DstarClient { protocol, reflector, callsign, own_module, module, reflector_callsign, echo_module } => {
                    if echo_module.is_some_and(|m| !m.is_ascii_uppercase()) {
                        return bad(format!("system {}: echo_module must be a letter A-Z", s.name));
                    }
                    if *protocol == DstarProtocol::Dplus && reflector_callsign.is_none() {
                        return bad(format!("system {}: a DPlus client needs reflector_callsign (e.g. \"REF001\")", s.name));
                    }
                    if !reflector.contains(':') {
                        return bad(format!("system {}: reflector must be host:port", s.name));
                    }
                    if !dstar_call_ok(callsign) || reflector_callsign.as_deref().is_some_and(|r| !dstar_call_ok(r)) {
                        return bad(format!("system {}: callsign and reflector_callsign must be 1-7 letters or digits", s.name));
                    }
                    if !own_module.is_ascii_uppercase() || !module.is_ascii_uppercase() {
                        return bad(format!("system {}: own_module and module must be letters A-Z", s.name));
                    }
                }
                Mode::YsfClient { reflector, callsign, options } => {
                    if !reflector.contains(':') {
                        return bad(format!("system {}: reflector must be host:port", s.name));
                    }
                    if callsign.is_empty() || callsign.len() > 10 || !callsign.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/') {
                        return bad(format!("system {}: callsign must be 1-10 letters, digits, '-' or '/'", s.name));
                    }
                    if options.as_ref().is_some_and(|o| o.len() > 36 || !o.is_ascii()) {
                        return bad(format!("system {}: options must be at most 36 ASCII characters", s.name));
                    }
                }
                Mode::Echolink { callsign, links, allow, deny, max_stations, rtcp_timeout, servers, sysop_name, location, email, welcome } => {
                    if self.systems.iter().filter(|x| x.mode.is_echolink()).nth(1).is_some_and(|second| second.name == s.name) {
                        return bad(format!("system {}: only one echolink system is allowed", s.name));
                    }
                    match s.listen.parse::<std::net::SocketAddr>() {
                        Ok(a) if a.port() == ECHOLINK_VOICE_PORT => {}
                        _ => return bad(format!("system {}: an echolink system listens on port {ECHOLINK_VOICE_PORT}", s.name)),
                    }
                    if !echolink_callsign_ok(callsign) {
                        return bad(format!("system {}: callsign {callsign:?} is not an EchoLink callsign (3-8 letters or digits, then -L or -R; or *NAME*)", s.name));
                    }
                    if !s.secret.is_set() {
                        return bad(format!("system {}: an echolink system needs its password (passphrase_file)", s.name));
                    }
                    if *max_stations == 0 || *rtcp_timeout == 0 {
                        return bad(format!("system {}: max_stations and rtcp_timeout must be > 0", s.name));
                    }
                    if servers.is_empty() || servers.iter().any(|h| h.is_empty() || h.contains(char::is_whitespace)) {
                        return bad(format!("system {}: servers must be host names", s.name));
                    }
                    for l in links {
                        if !(l.bytes().all(|b| b.is_ascii_digit()) && !l.is_empty() || echolink_callsign_ok(l)) {
                            return bad(format!("system {}: link {l:?} is neither a node number nor a callsign", s.name));
                        }
                        if l.eq_ignore_ascii_case(callsign) {
                            return bad(format!("system {}: link {l:?} is this node itself", s.name));
                        }
                    }
                    for (field, text) in [("sysop_name", sysop_name), ("location", location), ("email", email), ("welcome", welcome)] {
                        if text.chars().any(char::is_control) {
                            return bad(format!("system {}: {field} must not hold control characters", s.name));
                        }
                    }
                    for c in allow.iter().chain(deny) {
                        if c.is_empty() || c.contains(char::is_whitespace) {
                            return bad(format!("system {}: allow_calls and deny_calls hold callsigns without spaces", s.name));
                        }
                    }
                }
                Mode::Echo { .. } | Mode::Weather { .. } | Mode::Announce { .. } => unreachable!("built-in systems are checked above"),
            }
            let has_secret = s.secret.passphrase.is_some() || s.secret.passphrase_file.is_some() || s.secret.passphrase_env.is_some();
            if !s.mode.is_dmr() && !s.mode.is_echolink() && has_secret {
                return bad(format!("system {}: M17, YSF, D-STAR, NXDN, P25, USRP and IAX2 systems do not use a passphrase", s.name));
            }
        }
        // Members of disabled systems are allowed (and skipped at run time), so a system can be
        // switched off without editing every bridge it is in.
        let defined: HashSet<&str> = self.systems.iter().map(|s| s.name.as_str()).collect();
        for b in &self.bridges {
            for r in &b.rules {
                if !defined.contains(r.system.as_str()) {
                    return bad(format!("bridge {}: system {:?} is not defined", b.name, r.system));
                }
                if r.ts != 1 && r.ts != 2 {
                    return bad(format!("bridge {}: ts must be 1 or 2", b.name));
                }
                if self.systems.iter().any(|s| s.name == r.system && !s.mode.is_dmr()) {
                    return bad(format!("bridge {}: {} is not a DMR system; use an m17_bridge, ysf_bridge, dstar_bridge, nxdn_bridge, p25_bridge or analog_bridge (cross-mode audio needs transcoding)", b.name, r.system));
                }
            }
        }
        self.validate_pass_bridges("m17_bridge", &self.m17_bridges)?;
        self.validate_pass_bridges("ysf_bridge", &self.ysf_bridges)?;
        self.validate_pass_bridges("dstar_bridge", &self.dstar_bridges)?;
        self.validate_pass_bridges("nxdn_bridge", &self.nxdn_bridges)?;
        self.validate_pass_bridges("p25_bridge", &self.p25_bridges)?;
        self.validate_pass_bridges("analog_bridge", &self.analog_bridges)?;
        self.validate_cross_bridges()?;
        self.validate_weather_calls()?;
        // A hub (and the EchoLink node) carries one bridge: its audio goes to that bridge and nowhere else.
        for sys in self.systems.iter().filter(|s| matches!(&s.mode, Mode::Iax2 { hub: Some(_), .. }) || s.mode.is_echolink()) {
            let b = self.hub_bridges(&sys.name);
            if b.len() > 1 {
                return bad(format!("system {}: a hub joins one bridge only, but is in {}", sys.name, b.join(", ")));
            }
        }
        // An AllStar system is bridged either as a whole or node by node, not both.
        for sys in self.systems.iter().filter(|s| s.mode.is_iax2()) {
            let members: Vec<Member> = self.analog_bridges.iter().flat_map(|b| &b.members).filter_map(|m| parse_member(m)).filter(|m| m.system == sys.name).collect();
            if members.iter().any(|m| m.room.is_empty()) && members.iter().any(|m| !m.room.is_empty()) {
                return bad(format!("analog bridges name system {} both with and without a node; use one form", sys.name));
            }
        }
        Ok(())
    }

    /// Each weather area's calls name a plain `iax2` system and one of its trunks.
    fn validate_weather_calls(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        for s in &self.systems {
            let Mode::Weather { areas, .. } = &s.mode else { continue };
            for a in areas {
                for c in &a.calls {
                    let at = format!("system {} area {:?}: call to {:?}", s.name, a.name, c.exten);
                    let Some(Mode::Iax2 { profile, trunks, .. }) = self.systems.iter().find(|x| x.name == c.system).map(|x| &x.mode).filter(|m| m.is_iax2()) else {
                        return bad(format!("{at}: no iax2 system {:?}", c.system));
                    };
                    if *profile != Iax2Profile::Plain {
                        return bad(format!("{at}: {} must be a plain iax2 system (a PBX), not AllStar", c.system));
                    }
                    if !trunks.iter().any(|t| t.name == c.trunk) {
                        return bad(format!("{at}: {} has no trunk {:?}", c.system, c.trunk));
                    }
                    if c.exten.trim().is_empty() || !c.exten.chars().all(|ch| ch.is_ascii_alphanumeric() || "*#+-_".contains(ch)) {
                        return bad(format!("{at}: exten must be a number to dial"));
                    }
                    if !(5..=120).contains(&c.ring_secs()) {
                        return bad(format!("{at}: ring_secs must be 5-120"));
                    }
                    if !(1..=3).contains(&c.plays()) {
                        return bad(format!("{at}: plays must be 1-3"));
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_cross_bridges(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        let mut names = HashSet::new();
        let mut used: HashMap<Member, &str> = HashMap::new();
        for (kind, list) in [("m17_bridge", &self.m17_bridges), ("analog_bridge", &self.analog_bridges), ("p25_bridge", &self.p25_bridges), ("dstar_bridge", &self.dstar_bridges)] {
            for b in list {
                for m in b.members.iter().filter_map(|m| parse_member(m)) {
                    used.insert(m, kind);
                }
            }
        }
        for b in &self.cross_bridges {
            if !names.insert(b.name.as_str()) {
                return bad(format!("cross_bridge {}: name is duplicated", b.name));
            }
            // Each mode's members must pass that mode's own bridge rules.
            let mut families = HashSet::new();
            let conferences = b.members.iter().filter(|m| m.starts_with("bridge:")).count();
            if conferences > 0 {
                let Some((name, tg)) = b.members.iter().find_map(|m| split_conference_member(m)) else {
                    return bad(format!("cross_bridge {}: a conference member is \"bridge:NAME:TG\"", b.name));
                };
                if conferences > 1 || !self.cross_dmr_members(b).is_empty() {
                    return bad(format!("cross_bridge {}: DMR joins either as one conference member (bridge:NAME:TG) or as SYSTEM:TS:TG members, not both", b.name));
                }
                if !self.bridges.iter().any(|x| x.name == name) {
                    return bad(format!("cross_bridge {}: no [[bridge]] named {name:?}", b.name));
                }
                if !(1..=DMR_ID_MAX).contains(&tg) {
                    return bad(format!("cross_bridge {}: talkgroup {tg} must be 1 to {DMR_ID_MAX}", b.name));
                }
                if self.cross_bridges.iter().filter(|o| o.name != b.name).any(|o| self.cross_conference(o).is_some_and(|(n, _)| n == name)) {
                    return bad(format!("cross_bridge {}: bridge {name:?} already has a cross bridge", b.name));
                }
                families.insert("dmr");
            }
            for m in b.members.iter().filter(|m| !m.starts_with("bridge:")) {
                let member = self.cross_member(m).ok_or_else(|| ConfigError::Invalid(format!("cross_bridge {}: member {m:?} is malformed", b.name)))?;
                let Some(s) = self.systems.iter().find(|s| s.name == member.system) else {
                    return bad(format!("cross_bridge {}: system {:?} is not defined", b.name, member.system));
                };
                if s.mode.is_dmr() {
                    let Some((_, ts, tg)) = split_dmr_member(m) else {
                        return bad(format!("cross_bridge {}: DMR member {m:?} must be SYSTEM:TS:TG", b.name));
                    };
                    if !(1..=2).contains(&ts) || !(1..=DMR_ID_MAX).contains(&tg) {
                        return bad(format!("cross_bridge {}: DMR member {m:?}: timeslot must be 1 or 2 and the talkgroup 1 to {DMR_ID_MAX}", b.name));
                    }
                    if self.bridges.iter().flat_map(|x| &x.rules).any(|r| r.system == s.name && r.ts == ts && r.tgid == tg) {
                        return bad(format!("cross_bridge {}: member {m:?} is already in a bridge; a member joins one bridge", b.name));
                    }
                    if used.insert(member.clone(), "cross_bridge").is_some() {
                        return bad(format!("cross_bridge {}: member {m:?} is already in a cross_bridge; a member joins one bridge", b.name));
                    }
                    families.insert("dmr");
                    continue;
                }
                let Some(family) = cross_family(&s.mode) else {
                    return bad(format!("cross_bridge {}: {} cannot be transcoded yet (DMR, M17, D-STAR, NXDN, P25, YSF, USRP and IAX2 can)", b.name, member.system));
                };
                let kind = format!("{family}_bridge");
                let kind = kind.as_str();
                self.validate_pass_bridges(kind, &[PassBridge { name: b.name.clone(), members: vec![m.clone(), m.clone()] }])
                    .map_err(|e| ConfigError::Invalid(e.to_string().replacen(kind, "cross_bridge", 1)))?;
                if let Some(other) = used.insert(member.clone(), "cross_bridge") {
                    return bad(format!("cross_bridge {}: member {m:?} is already in a{} {other}; a member joins one bridge", b.name, if other.starts_with('a') { "n" } else { "" }));
                }
                families.insert(family);
            }
            if families.len() < 2 {
                return bad(format!("cross_bridge {}: needs members of at least two modes (use a same-mode bridge otherwise)", b.name));
            }
            if (families.contains("p25") || families.contains("dmr")) && !(1..=0xFF_FFFF).contains(&b.radio_id) {
                return bad(format!("cross_bridge {}: radio_id must be 1 to 16777215", b.name));
            }
            if families.contains("nxdn") && b.nxdn_source().is_none() {
                return bad(format!("cross_bridge {}: set nxdn_id (1 to 65535): radio_id {} does not fit NXDN's 16 bits", b.name, b.radio_id));
            }
            if b.analog_highpass_hz != 0 && !(100..=600).contains(&b.analog_highpass_hz) {
                return bad(format!("cross_bridge {}: analog_highpass_hz {} must be 0 (off) or 100 to 600", b.name, b.analog_highpass_hz));
            }
            if !(-30.0..=-10.0).contains(&b.level_dbfs) {
                return bad(format!("cross_bridge {}: level_dbfs {} must be from -30 to -10", b.name, b.level_dbfs));
            }
            if !matches!(b.ysf_mode.as_str(), "dn" | "vw") {
                return bad(format!("cross_bridge {}: ysf_mode {:?} must be \"dn\" or \"vw\"", b.name, b.ysf_mode));
            }
            if families.contains("ysf") && !(1..=10).contains(&b.callsign.trim().len()) {
                return bad(format!("cross_bridge {}: callsign {:?} must be 1 to 10 characters for YSF", b.name, b.callsign));
            }
            if families.contains("dstar") && !(1..=8).contains(&b.callsign.trim().len()) {
                return bad(format!("cross_bridge {}: callsign {:?} must be 1 to 8 characters for D-STAR", b.name, b.callsign));
            }
            if families.contains("m17") && Address::parse(&b.callsign).ok().is_none_or(|a| !a.is_valid_source()) {
                return bad(format!("cross_bridge {}: callsign {:?} is not a valid M17 source address", b.name, b.callsign));
            }
        }
        Ok(())
    }

    /// The bridges a cross bridge adds to one mode's router: its members of that mode, and the
    /// transcoder.
    /// A cross bridge member: DMR members are "SYSTEM:TS:TG" (room "TS:TG"), others as in their
    /// mode's bridges.
    /// Defined and enabled: bridge members of other systems are left out at run time.
    pub fn live(&self, system: &str) -> bool {
        self.systems.iter().any(|s| s.name == system && s.enabled)
    }

    fn cross_member(&self, m: &str) -> Option<Member> {
        if let Some((sys, ts, tg)) = split_dmr_member(m) {
            if self.systems.iter().any(|s| s.name == sys && s.mode.is_dmr()) {
                return Some(Member::new(sys, format!("{ts}:{tg}")));
            }
        }
        parse_member(m)
    }

    /// The talkgroup of a cross bridge's first NXDN member.
    pub fn cross_nxdn_tg(&self, b: &CrossBridge) -> Option<u16> {
        b.members.iter().find_map(|m| match self.systems.iter().find(|s| &s.name == m).map(|s| &s.mode) {
            Some(Mode::NxdnReflector { tg, .. } | Mode::NxdnClient { tg, .. }) => Some(*tg),
            _ => None,
        })
    }

    /// The DMR (timeslot, talkgroup) of each of a cross bridge's DMR members.
    /// The `[[bridge]]` a cross bridge joins as a conference member, and its talkgroup.
    pub fn cross_conference(&self, b: &CrossBridge) -> Option<(String, u32)> {
        b.members.iter().find_map(|m| split_conference_member(m)).filter(|(n, _)| self.bridges.iter().any(|x| &x.name == n))
    }

    /// The talkgroup the transcoder sends DMR calls to.
    pub fn cross_dmr_tg(&self, b: &CrossBridge) -> u32 {
        self.cross_dmr_members(b).first().map(|m| m.2).or_else(|| self.cross_conference(b).map(|c| c.1)).unwrap_or(0)
    }

    pub fn cross_dmr_members(&self, b: &CrossBridge) -> Vec<(String, u8, u32)> {
        b.members.iter().filter_map(|m| split_dmr_member(m)).filter(|(sys, ..)| self.systems.iter().any(|s| &s.name == sys && s.mode.is_dmr() && s.enabled)).collect()
    }

    /// Router bridges for the DMR side of cross bridges: each DMR member's slot and talkgroup,
    /// and the transcoder on slot 1 with the first member's talkgroup.
    pub fn dmr_cross_specs(&self) -> Vec<BridgeSpec> {
        let rule = |system: String, ts: u8, tgid: u32| RuleSpec { system, ts, tgid, active: true, timeout_secs: 0, timer_type: TimerType::None, on: vec![], off: vec![], reset: vec![] };
        self.cross_bridges
            .iter()
            .filter_map(|b| {
                let ms = self.cross_dmr_members(b);
                let tg = ms.first()?.2;
                let mut rules: Vec<RuleSpec> = ms.into_iter().map(|(s, ts, tg)| rule(s, ts, tg)).collect();
                rules.push(rule(cross_system(&b.name), 1, tg));
                Some(BridgeSpec { name: format!("{}~dmr", b.name), rules })
            })
            .collect()
    }

    fn cross_specs(&self, family: &str) -> Vec<PassBridgeSpec> {
        let fam = |m: &Member| self.systems.iter().find(|s| s.name == m.system).and_then(|s| cross_family(&s.mode)) == Some(family);
        self.cross_bridges
            .iter()
            .filter_map(|b| {
                let mut members: Vec<Member> = b.members.iter().filter_map(|m| self.cross_member(m)).filter(|m| self.live(&m.system)).filter(fam).collect();
                (!members.is_empty()).then(|| {
                    members.push(Member::new(cross_system(&b.name), ""));
                    PassBridgeSpec { name: format!("{}~{family}", b.name), members }
                })
            })
            .collect()
    }

    /// Which modes a cross bridge joins.
    pub fn cross_families(&self, b: &CrossBridge) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = b.members.iter().filter_map(|m| self.cross_member(m)).filter_map(|m| self.systems.iter().find(|s| s.name == m.system && s.enabled).and_then(|s| cross_family(&s.mode))).collect();
        if self.cross_conference(b).is_some() {
            v.push("dmr");
        }
        v.sort_unstable();
        v.dedup();
        v
    }

    fn validate_pass_bridges(&self, kind: &str, bridges: &[PassBridge]) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        let mut names = HashSet::new();
        for b in bridges {
            if !names.insert(b.name.as_str()) {
                return bad(format!("{kind} {}: name is duplicated", b.name));
            }
            if b.members.len() < 2 {
                return bad(format!("{kind} {}: needs at least two members", b.name));
            }
            for m in &b.members {
                let member = parse_member(m).ok_or_else(|| ConfigError::Invalid(format!("{kind} {}: member {m:?} is malformed", b.name)))?;
                let Some(s) = self.systems.iter().find(|s| s.name == member.system) else {
                    return bad(format!("{kind} {}: system {:?} is not defined", b.name, member.system));
                };
                let module = member.room.chars().next();
                let ok = match (kind, &s.mode) {
                    ("m17_bridge", Mode::M17Reflector { modules, .. }) => module.is_some_and(|c| modules.contains(c)),
                    ("m17_bridge", Mode::M17Client { module: own, .. }) => module == Some(*own),
                    ("ysf_bridge", Mode::YsfReflector { .. } | Mode::YsfClient { .. }) => member.room.is_empty(),
                    ("nxdn_bridge", Mode::NxdnReflector { .. } | Mode::NxdnClient { .. }) => member.room.is_empty(),
                    ("p25_bridge", Mode::P25Reflector { .. } | Mode::P25Client { .. }) => member.room.is_empty(),
                    ("analog_bridge", Mode::Usrp { .. } | Mode::Echolink { .. }) => member.room.is_empty(),
                    ("analog_bridge", Mode::Iax2 { .. }) => member.room.is_empty() || s.mode.iax2_nodes().contains(&member.room),
                    ("dstar_bridge", Mode::DstarReflector { modules, .. }) => module.is_some_and(|c| modules.contains(c)),
                    ("dstar_bridge", Mode::DstarClient { module: own, .. }) => module == Some(*own),
                    _ => {
                        let what = match kind {
                            "m17_bridge" => "an M17",
                            "ysf_bridge" => "a YSF",
                            "nxdn_bridge" => "an NXDN",
                            "p25_bridge" => "a P25",
                            "analog_bridge" => "a USRP, IAX2 or EchoLink",
                            _ => "a D-STAR",
                        };
                        return bad(format!("{kind} {}: {} is not {what} system", b.name, member.system));
                    }
                };
                if !ok {
                    let nodes = s.mode.iax2_nodes();
                    if kind == "analog_bridge" && !nodes.is_empty() {
                        let has = if nodes.len() == 1 { format!("node {}", nodes[0]) } else { format!("nodes {}", nodes.join(", ")) };
                        return bad(format!("{kind} {}: member {m:?}: {} has {has}, so use {:?} or just {:?}", b.name, member.system, format!("{}:{}", member.system, nodes[0]), member.system));
                    }
                    return bad(format!(
                        "{kind} {}: member {m:?} must be {}",
                        b.name,
                        match kind {
                            "ysf_bridge" | "nxdn_bridge" | "p25_bridge" => "a bare system name",
                            "analog_bridge" => "a bare system name, or SYSTEM:NODE with one of an AllStar system's nodes",
                            _ => "SYSTEM:MODULE with a module the system has",
                        }
                    ));
                }
            }
        }
        Ok(())
    }

    fn pass_specs(&self, bridges: &[PassBridge]) -> Vec<PassBridgeSpec> {
        bridges.iter().map(|b| PassBridgeSpec { name: b.name.clone(), members: b.members.iter().filter_map(|m| parse_member(m)).filter(|m| self.live(&m.system)).collect() }).collect()
    }

    pub fn bridge_specs(&self) -> Vec<BridgeSpec> {
        let mut v: Vec<BridgeSpec> = self
            .bridges
            .iter()
            .map(|b| {
                let mut rules: Vec<RuleSpec> = b.rules.iter().filter(|r| self.live(&r.system)).cloned().collect();
                // Cross bridges that join this conference: their transcoder, on slot 1.
                for cb in &self.cross_bridges {
                    if let Some((_, tg)) = self.cross_conference(cb).filter(|(n, _)| n == &b.name) {
                        rules.push(RuleSpec { system: cross_system(&cb.name), ts: 1, tgid: tg, active: true, timeout_secs: 0, timer_type: TimerType::None, on: vec![], off: vec![], reset: vec![] });
                    }
                }
                BridgeSpec { name: b.name.clone(), rules }
            })
            .collect();
        v.extend(self.dmr_cross_specs());
        v
    }

    pub fn m17_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.m17_bridges);
        v.extend(self.cross_specs("m17"));
        v
    }

    pub fn ysf_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.ysf_bridges);
        v.extend(self.cross_specs("ysf"));
        v
    }

    pub fn dstar_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.dstar_bridges);
        v.extend(self.cross_specs("dstar"));
        v
    }

    pub fn nxdn_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.nxdn_bridges);
        v.extend(self.cross_specs("nxdn"));
        v
    }

    pub fn p25_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.p25_bridges);
        v.extend(self.cross_specs("p25"));
        v
    }

    /// Whether analog bridges address this (IAX2 AllStar) system by node: its audio then
    /// carries the node as the room.
    /// Whether an analog system's audio is bridged node by node ("SYSTEM:NODE" members), in
    /// analog bridges or cross bridges.
    pub fn analog_rooms(&self, system: &str) -> bool {
        let members = self.analog_bridges.iter().flat_map(|b| &b.members).chain(self.cross_bridges.iter().flat_map(|b| &b.members));
        members.filter_map(|m| parse_member(m)).any(|m| m.system == system && !m.room.is_empty())
    }

    pub fn analog_bridge_specs(&self) -> Vec<PassBridgeSpec> {
        let mut v = self.pass_specs(&self.analog_bridges);
        v.extend(self.cross_specs("analog"));
        v
    }
}

/// D-STAR link protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DstarProtocol {
    #[default]
    Dextra,
    Dcs,
    Dplus,
}

fn dstar_call_ok(c: &str) -> bool {
    !c.is_empty() && c.len() <= 7 && c.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// "SYSTEM" or "SYSTEM:ROOM" (ROOM a single letter A-Z).
/// "SYSTEM:TS:TG" as (system, timeslot, talkgroup).
/// A cross bridge's DMR conference member, `"bridge:NAME:TG"`: the transcoder joins the
/// `[[bridge]]` NAME on slot 1 with talkgroup TG, so everyone on that conference is bridged.
pub fn split_conference_member(m: &str) -> Option<(String, u32)> {
    let rest = m.strip_prefix("bridge:")?;
    let (name, tg) = rest.rsplit_once(':')?;
    (!name.is_empty()).then(|| (name.to_string(), tg.parse().ok())).and_then(|(n, t)| Some((n, t?)))
}

fn split_dmr_member(m: &str) -> Option<(String, u8, u32)> {
    let mut p = m.rsplitn(3, ':');
    let tg = p.next()?.parse().ok()?;
    let ts = p.next()?.parse().ok()?;
    let sys = p.next().filter(|s| !s.is_empty())?;
    Some((sys.to_string(), ts, tg))
}

fn parse_member(m: &str) -> Option<Member> {
    match m.rsplit_once(':') {
        None => (!m.is_empty()).then(|| Member::new(m, "")),
        Some((sys, room)) => {
            let mut cs = room.chars();
            let c = cs.next()?;
            // A module letter, or a node number (AllStar virtual nodes).
            let ok = (cs.next().is_none() && c.is_ascii_uppercase()) || room.bytes().all(|b| b.is_ascii_digit());
            (ok && !sys.is_empty()).then(|| Member::new(sys, room))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
version = 1

[global]
ping_time_secs = 5
max_missed = 3
acl = { subscriber = "DENY:1" }

[[system]]
name = "MASTER-1"
mode = "master"
listen = "0.0.0.0:54000"
passphrase = "s3cr37w0rd"
repeat = true
max_peers = 10

[[system]]
name = "UPLINK"
mode = "peer"
listen = "0.0.0.0:54001"
master = "master.example.org:62031"
radio_id = 312000
passphrase_env = "OLU_TEST_UNSET_VAR"
info = { callsign = "W1ABC", location = "Anywhere" }

[[system]]
name = "OBP-1"
mode = "openbridge"
listen = "0.0.0.0:62035"
network_id = 3129100
target = "192.0.2.1:62035"
passphrase_file = "/nonexistent"

[[bridge]]
name = "WORLDWIDE"
[[bridge.rule]]
system = "MASTER-1"
ts = 1
tgid = 1
active = true
timeout_secs = 120
timer_type = "ON"
on = [2]
off = [9, 10]
"#;

    const M17: &str = r#"
[[system]]
name = "REF"
mode = "m17-reflector"
listen = "0.0.0.0:17000"
callsign = "M17-OLU"
modules = "ABC"

[[system]]
name = "UP"
mode = "m17-client"
listen = "0.0.0.0:17001"
reflector = "192.0.2.2:17000"
callsign = "N0CALL"
module = "C"

[[m17_bridge]]
name = "LINK-C"
members = ["REF:A", "UP:C"]
"#;

    const YSF: &str = r#"
[[system]]
name = "YREF"
mode = "ysf-reflector"
listen = "0.0.0.0:42000"
reflector_name = "OLU TEST"
description = "Test"

[[system]]
name = "YUP"
mode = "ysf-client"
listen = "0.0.0.0:42001"
reflector = "192.0.2.3:42000"
callsign = "N0OLU"

[[ysf_bridge]]
name = "Y"
members = ["YREF", "YUP"]
"#;

    #[test]
    fn parses_iax2_systems() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"ASL\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1998\"\nlisten = \"127.0.0.1:4570\"\n\
             [[system.call]]\nto = \"127.0.0.1:4569\"\nexten = \"1999\"\n\
             [[system.accept]]\nexten = \"1998\"\nfrom = [\"1999\"]\npassphrase = \"pw\"\n\
             [[system]]\nname = \"U1\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34001\"\nremote = \"127.0.0.1:32001\"\n\
             [[analog_bridge]]\nname = \"A\"\nmembers = [\"ASL\", \"U1\"]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        let Mode::Iax2 { profile, node, calls, accepts, require_calltoken, .. } = &c.systems.iter().find(|s| s.name == "ASL").unwrap().mode else { panic!() };
        assert_eq!((*profile, node.as_str(), *require_calltoken), (Iax2Profile::Allstar, "1998", true));
        let Mode::Iax2 { jitter_ms, .. } = &c.systems.iter().find(|s| s.name == "ASL").unwrap().mode else { panic!() };
        assert_eq!(*jitter_ms, 60);
        assert!(Config::from_toml(&text.replace("node = \"1998\"", "node = \"1998\"\ncodecs = [\"gsm\", \"ulaw\"]")).is_ok());
        assert!(Config::from_toml(&text.replace("node = \"1998\"", "node = \"1998\"\ncodecs = [\"g729\"]")).is_err());
        assert_eq!((calls[0].user.as_str(), calls[0].secret.is_set()), ("radio", false));
        assert_eq!(accepts[0].secret.resolve_optional("x").unwrap().as_deref(), Some("pw"));
        assert_eq!(c.analog_bridge_specs()[0].members.len(), 2);
        assert!(Config::from_toml(&text.replace("node = \"1998\"", "node = \"N0CALL\"")).is_err());

        // Registration both ways, and a call to a registered peer.
        let reg = text.replace(
            "[[system.accept]]",
            "[[system.register]]\nto = \"127.0.0.1:4569\"\nuser = \"me\"\npassphrase = \"a\"\n\
             [[system.peer]]\nuser = \"phone\"\npassphrase = \"b\"\n\
             [[system.call]]\npeer = \"phone\"\nexten = \"5\"\n\
             [[system.accept]]",
        );
        let c = Config::from_toml(&reg).unwrap();
        let Mode::Iax2 { calls, registers, peers, .. } = &c.systems.iter().find(|s| s.name == "ASL").unwrap().mode else { panic!() };
        assert_eq!((registers[0].refresh, peers[0].user.as_str(), calls[1].peer.as_deref()), (60, "phone", Some("phone")));
        assert!(Config::from_toml(&reg.replace("peer = \"phone\"", "peer = \"nobody\"")).is_err());
        assert!(Config::from_toml(&reg.replace("user = \"phone\"\npassphrase = \"b\"", "user = \"phone\"")).is_err(), "peer without secret");
        assert!(Config::from_toml(&reg.replace("peer = \"phone\"", "peer = \"phone\"\nto = \"1.2.3.4\"")).is_err(), "both to and peer");

        // Virtual nodes: a second node links from the same system; bridges address each node.
        let vn = text
            .replace("[[system.accept]]", "[[system.call]]\nto = \"127.0.0.1:4569\"\nexten = \"1999\"\nnode = \"1997\"\n[[system.accept]]")
            .replace("members = [\"ASL\", \"U1\"]", "members = [\"ASL:1998\", \"U1\"]");
        let c = Config::from_toml(&vn).unwrap();
        let asl = &c.systems.iter().find(|s| s.name == "ASL").unwrap().mode;
        assert_eq!(asl.iax2_nodes(), ["1998", "1997"]);
        assert!(c.analog_rooms("ASL") && !c.analog_rooms("U1"));
        // A node that is only in a cross bridge is bridged node by node too.
        let xc = "version = 1\n[[system]]\nname = \"ASL\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1999\"\nlisten = \"127.0.0.1:4570\"\n[[system.call]]\nto = \"127.0.0.1:4569\"\nexten = \"41002\"\n[[system]]\nname = \"M\"\nmode = \"master\"\nlisten = \"127.0.0.1:62031\"\npassphrase = \"abcdefghij\"\n[[cross_bridge]]\nname = \"X\"\nmembers = [\"M:1:31340\", \"ASL:1999\"]\n";
        let c = Config::from_toml(xc).unwrap();
        c.validate().unwrap();
        assert!(c.analog_rooms("ASL") && !c.analog_rooms("M"));
        assert!(!Config::from_toml(&xc.replace("\"ASL:1999\"", "\"ASL\"")).unwrap().analog_rooms("ASL"));
        assert!(Config::from_toml(&vn.replace("\"ASL:1998\"", "\"ASL:1996\"")).is_err(), "not one of its nodes");
        assert!(Config::from_toml(&vn.replace("node = \"1997\"", "node = \"K1\"")).is_err());
        let mixed = vn.replace("[[analog_bridge]]", "[[analog_bridge]]\nname = \"B\"\nmembers = [\"ASL\", \"U1\"]\n[[analog_bridge]]");
        assert!(Config::from_toml(&mixed).is_err(), "whole and per node");
    }

    #[test]
    fn parses_ipsc_systems() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"CB\"\nmode = \"ipsc-peer\"\nlisten = \"0.0.0.0:50001\"\nmaster = \"cbridge.example.net:50000\"\npeer_id = 312999\npassphrase = \"1A2B3C\"\n\
             [[system]]\nname = \"IM\"\nmode = \"ipsc-master\"\nlisten = \"0.0.0.0:50000\"\npeer_id = 312998\nslots = \"2\"\nallowed_peers = [1, 2]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        let cb = c.systems.iter().find(|s| s.name == "CB").unwrap();
        let Mode::IpscPeer { master, peer_id, slots, keepalive_secs, max_missed } = &cb.mode else { panic!() };
        assert_eq!((master.as_str(), *peer_id, slots.as_str(), *keepalive_secs, *max_missed), ("cbridge.example.net:50000", 312_999, "both", 5, 20));
        assert!(cb.mode.is_dmr() && !cb.mode.is_builtin());
        let im = c.systems.iter().find(|s| s.name == "IM").unwrap();
        let Mode::IpscMaster { peer_id, slots, max_peers, allowed_peers, .. } = &im.mode else { panic!() };
        assert_eq!((*peer_id, slots.as_str(), *max_peers, allowed_peers.as_slice()), (312_998, "2", 15, &[1, 2][..]));
        assert!(!im.secret.is_set(), "no key: unauthenticated");
        // Written back out, read again.
        assert!(Config::from_toml(&c.to_toml()).is_ok());
        // In a talkgroup bridge like any DMR system.
        let br = format!("{text}[[bridge]]\nname = \"CBR\"\n[[bridge.rule]]\nsystem = \"CB\"\nts = 2\ntgid = 3100\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n[[bridge.rule]]\nsystem = \"IM\"\nts = 2\ntgid = 3100\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n");
        if let Err(e) = Config::from_toml(&br) { panic!("{e}") }
    }

    #[test]
    fn rejects_bad_ipsc_settings() {
        let base = format!("{SAMPLE}\n[[system]]\nname = \"CB\"\nmode = \"ipsc-peer\"\nlisten = \"0.0.0.0:50001\"\nmaster = \"h:50000\"\npeer_id = 312999\n");
        assert!(Config::from_toml(&base).is_ok());
        for (from, to) in [
            ("master = \"h:50000\"", "master = \"h\""),
            ("peer_id = 312999", "peer_id = 0"),
            ("peer_id = 312999", "peer_id = 312999\nslots = \"3\""),
            ("peer_id = 312999", "peer_id = 312999\nkeepalive_secs = 0"),
            ("peer_id = 312999", "peer_id = 312999\nkeepalive_secs = 61"),
            ("peer_id = 312999", "peer_id = 312999\nmax_missed = 0"),
            ("peer_id = 312999", "peer_id = 312999\npassphrase = \"not hex\""),
            ("peer_id = 312999", "peer_id = 312999\npassphrase = \"12345678901234567890123456789012345678901\""),
        ] {
            assert!(Config::from_toml(&base.replace(from, to)).is_err(), "{to}");
        }
        let m = format!("{SAMPLE}\n[[system]]\nname = \"IM\"\nmode = \"ipsc-master\"\nlisten = \"0.0.0.0:50000\"\npeer_id = 1\nmax_peers = 0\n");
        assert!(Config::from_toml(&m).is_err());
    }

    #[test]
    fn parses_usrp_systems_and_bridges() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"U1\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34001\"\nremote = \"127.0.0.1:32001\"\n\
             [[system]]\nname = \"U2\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34002\"\nremote = \"127.0.0.1:32002\"\ntalkgroup = 9\n\
             [[usrp_bridge]]\nname = \"U\"\nmembers = [\"U1\", \"U2\"]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        assert!(matches!(&c.systems[4].mode, Mode::Usrp { talkgroup: 9, .. }));
        assert_eq!(c.analog_bridge_specs()[0].members.len(), 2);
        assert!(Config::from_toml(&text.replace("remote = \"127.0.0.1:32001\"", "remote = \"nowhere\"")).is_err());
        assert!(Config::from_toml(&text.replace("talkgroup = 9", "talkgroup = 9\nrx_gain_db = -6.5")).is_ok());
        assert!(Config::from_toml(&text.replace("talkgroup = 9", "talkgroup = 9\ntx_gain_db = 41")).is_err());
    }

    #[test]
    fn parses_p25_systems_and_bridges() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"P25R\"\nmode = \"p25-reflector\"\nlisten = \"0.0.0.0:41000\"\ntg = 10200\n\
             [[system]]\nname = \"P25U\"\nmode = \"p25-client\"\nlisten = \"0.0.0.0:41001\"\nreflector = \"192.0.2.6:41000\"\ncallsign = \"N0OLU\"\ntg = 31337\n\
             [[p25_bridge]]\nname = \"P\"\nmembers = [\"P25R\", \"P25U\"]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        assert!(matches!(&c.systems[4].mode, Mode::P25Client { tg: 31337, .. }));
        assert_eq!(c.p25_bridge_specs()[0].members.len(), 2);
        assert!(Config::from_toml(&text.replace("tg = 10200", "tg = 16777216")).is_err());
        assert!(Config::from_toml(&text.replace("\"P25U\"]", "\"P25U:A\"]")).is_err());
    }

    #[test]
    fn parses_nxdn_systems_and_bridges() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"NXR\"\nmode = \"nxdn-reflector\"\nlisten = \"0.0.0.0:41400\"\ntg = 10200\n\
             [[system]]\nname = \"NXU\"\nmode = \"nxdn-client\"\nlisten = \"0.0.0.0:41401\"\nreflector = \"192.0.2.5:41400\"\ncallsign = \"N0OLU\"\ntg = 65000\n\
             [[nxdn_bridge]]\nname = \"N\"\nmembers = [\"NXR\", \"NXU\"]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        assert!(matches!(&c.systems[4].mode, Mode::NxdnClient { tg: 65000, .. }));
        assert_eq!(c.nxdn_bridge_specs()[0].members.len(), 2);
        assert!(Config::from_toml(&text.replace("\"NXU\"]", "\"NXU:A\"]")).unwrap_err().to_string().contains("bare system name"));
        assert!(Config::from_toml(&text.replace("tg = 10200", "tg = 0")).is_err());
        assert!(Config::from_toml(&text.replace("tg = 10200", "tg = 70000")).is_err());
    }

    #[test]
    fn parses_dstar_systems_and_bridges() {
        let text = format!(
            "{SAMPLE}\n[[system]]\nname = \"XRF\"\nmode = \"dstar-reflector\"\nprotocol = \"dcs\"\nlisten = \"0.0.0.0:30001\"\ncallsign = \"XRF999\"\nmodules = \"ABC\"\n\
             [[system]]\nname = \"XUP\"\nmode = \"dstar-client\"\nlisten = \"0.0.0.0:30002\"\nreflector = \"192.0.2.4:30001\"\ncallsign = \"N0OLU\"\nmodule = \"C\"\n\
             [[dstar_bridge]]\nname = \"D\"\nmembers = [\"XRF:A\", \"XUP:C\"]\n"
        );
        let c = Config::from_toml(&text).unwrap();
        assert!(matches!(&c.systems[3].mode, Mode::DstarReflector { protocol: DstarProtocol::Dcs, .. }));
        assert!(matches!(&c.systems[4].mode, Mode::DstarClient { protocol: DstarProtocol::Dextra, own_module: 'B', module: 'C', .. }));
        assert_eq!(c.dstar_bridge_specs()[0].members[1], Member::new("XUP", "C"));
        assert!(Config::from_toml(&text.replace("\"XUP:C\"", "\"XUP:D\"")).unwrap_err().to_string().contains("module the system has"));
        assert!(Config::from_toml(&text.replace("\"XUP:C\"", "\"YREF\"")).is_err());
        assert!(Config::from_toml(&text.replace("callsign = \"XRF999\"", "callsign = \"XRF99999\"")).unwrap_err().to_string().contains("1-7"));
        let dplus = text.replace("mode = \"dstar-client\"\n", "mode = \"dstar-client\"\nprotocol = \"dplus\"\n");
        assert!(Config::from_toml(&dplus).unwrap_err().to_string().contains("reflector_callsign"));
        assert!(Config::from_toml(&dplus.replace("module = \"C\"\n", "module = \"C\"\nreflector_callsign = \"REF001\"\n")).is_ok());
    }

    #[test]
    fn parses_ysf_systems_and_bridges() {
        let c = Config::from_toml(&format!("{SAMPLE}{YSF}")).unwrap();
        assert!(matches!(&c.systems[3].mode, Mode::YsfReflector { poll_name, .. } if poll_name == "OLU"));
        assert_eq!(c.ysf_bridge_specs()[0].members, vec![Member::new("YREF", ""), Member::new("YUP", "")]);
    }

    #[test]
    fn parses_m17_systems_and_bridges() {
        let c = Config::from_toml(&format!("{SAMPLE}{M17}")).unwrap();
        assert!(matches!(&c.systems[3].mode, Mode::M17Reflector { max_clients: 250, .. }));
        assert!(matches!(&c.systems[4].mode, Mode::M17Client { module: 'C', listen_only: false, .. }));
        let specs = c.m17_bridge_specs();
        assert_eq!(specs[0].members[1], Member::new("UP", "C"));
        let again = Config::from_toml(&c.to_toml()).unwrap();
        assert_eq!(again.m17_bridges[0].members, vec!["REF:A", "UP:C"]);
    }

    #[test]
    fn parses_sample_and_round_trips() {
        let c = Config::from_toml(SAMPLE).unwrap();
        assert_eq!(c.systems.len(), 3);
        assert!(matches!(c.systems[1].mode, Mode::Peer { radio_id: 312000, .. }));
        if let Mode::Peer { info, .. } = &c.systems[1].mode {
            assert_eq!((info.callsign.as_str(), info.color_code.as_str()), ("W1ABC", "1"));
        }
        let again = Config::from_toml(&c.to_toml()).unwrap();
        assert_eq!(again.systems.len(), 3);
        assert_eq!(again.bridges[0].rules[0].off, vec![9, 10]);
    }

    #[test]
    fn secrets_resolve_or_fail_clearly() {
        let c = Config::from_toml(SAMPLE).unwrap();
        assert_eq!(c.systems[0].secret.resolve("x").unwrap(), b"s3cr37w0rd");
        assert!(c.systems[1].secret.resolve("x").unwrap_err().to_string().contains("OLU_TEST_UNSET_VAR"));
        assert!(matches!(c.systems[2].secret.resolve("x"), Err(ConfigError::Io { .. })));
        let both = Secret { passphrase: Some("a".into()), passphrase_env: Some("B".into()), ..Default::default() };
        assert!(both.resolve("x").is_err());
    }

    #[test]
    fn rejects_bad_configs() {
        let cases = [
            (SAMPLE.replace("version = 1", "version = 2"), "version"),
            (SAMPLE.replace("name = \"OBP-1\"", "name = \"MASTER-1\""), "duplicated"),
            (SAMPLE.replace("system = \"MASTER-1\"", "system = \"NOPE\""), "not defined"),
            (SAMPLE.replace("DENY:1", "DENY:zero"), "acl"),
            (SAMPLE.replace("listen = \"0.0.0.0:54001\"", "listen = \"0.0.0.0:54000\""), "used by another"),
            (SAMPLE.replace("ts = 1", "ts = 3"), "ts must be"),
            (SAMPLE.replace("[global]", "[global]\nbogus = 1"), "unknown field"),
            (format!("{SAMPLE}{M17}").replace("modules = \"ABC\"", "modules = \"AAB\""), "distinct"),
            (format!("{SAMPLE}{M17}").replace("\"UP:C\"", "\"UP:D\""), "with a module the system has"),
            (format!("{SAMPLE}{M17}").replace("\"UP:C\"", "\"MASTER-1:C\""), "not an M17 system"),
            (format!("{SAMPLE}{M17}").replace("\"UP:C\"", "\"UP\""), "SYSTEM:MODULE"),
            (format!("{SAMPLE}{M17}{YSF}").replace("members = [\"YREF\", \"YUP\"]", "members = [\"YREF\", \"UP\"]"), "not a YSF system"),
            (format!("{SAMPLE}{M17}{YSF}").replace("members = [\"YREF\", \"YUP\"]", "members = [\"YREF:A\", \"YUP\"]"), "bare system name"),
            (format!("{SAMPLE}{M17}{YSF}").replace("callsign = \"N0OLU\"", "callsign = \"N0OLU-TOOLONG\""), "1-10"),
            (format!("{SAMPLE}{M17}").replace("module = \"C\"", "module = \"C\"\npassphrase = \"x\""), "do not use a passphrase"),
            (format!("{SAMPLE}{M17}").replace("system = \"MASTER-1\"", "system = \"UP\""), "not a DMR system"),
            (format!("{SAMPLE}{M17}").replace("callsign = \"M17-OLU\"", "callsign = \"M17-TOOLONG\""), "1-7"),
            (format!("{SAMPLE}{M17}").replace("system = \"MASTER-1\"", "system = \"REF\""), "use an m17_bridge"),
        ];
        for (text, want) in cases {
            let e = Config::from_toml(&text).unwrap_err().to_string();
            assert!(e.contains(want), "expected {want:?} in {e:?}");
        }
    }
}

#[cfg(test)]
mod cross_tests {
    use super::*;

    const BASE: &str = r#"
version = 1
[[system]]
name = "REF"
mode = "m17-reflector"
listen = "127.0.0.1:17000"
callsign = "M17-OLU"
modules = "AB"
[[system]]
name = "U1"
mode = "usrp"
listen = "127.0.0.1:34001"
remote = "127.0.0.1:32001"
[[system]]
name = "P"
mode = "p25-reflector"
listen = "127.0.0.1:41000"
tg = 10200
[[system]]
name = "HB"
mode = "master"
listen = "127.0.0.1:54000"
passphrase = "s3cr37w0rd"
[[system]]
name = "NX"
mode = "nxdn-reflector"
listen = "127.0.0.1:41400"
tg = 10200
[[system]]
name = "YS"
mode = "ysf-reflector"
listen = "127.0.0.1:42000"
reflector_name = "OLU"
"#;

    fn with(extra: &str) -> Result<Config, ConfigError> {
        Config::from_toml(&format!("{BASE}{extra}"))
    }

    #[test]
    fn cross_bridges() {
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"REF:A\", \"U1\"]\n").unwrap();
        assert_eq!(c.cross_families(&c.cross_bridges[0]), ["analog", "m17"]);
        // Each mode's router gets the members of that mode plus the transcoder.
        let m17 = c.m17_bridge_specs();
        assert_eq!((m17[0].name.as_str(), m17[0].members.len()), ("X~m17", 2));
        assert_eq!(m17[0].members[1], Member::new("xc:X", ""));
        assert_eq!(c.analog_bridge_specs()[0].members[0], Member::new("U1", ""));
        // Refused: one mode only, a module the reflector lacks, a mode not transcoded yet, a
        // member already in a same-mode bridge, and a bad callsign.
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"REF:A\", \"REF:B\"]\n").is_err());
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"REF:C\", \"U1\"]\n").is_err());
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"P\", \"U1\", \"REF:B\"]\nradio_id = 3100001\n").unwrap();
        assert_eq!(c.cross_families(&c.cross_bridges[0]), ["analog", "m17", "p25"]);
        assert_eq!(c.p25_bridge_specs()[0].members, [Member::new("P", ""), Member::new("xc:X", "")]);
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"P\", \"U1\"]\nradio_id = 0\n").is_err());
        assert!(with("[[m17_bridge]]\nname = \"M\"\nmembers = [\"REF:A\", \"REF:B\"]\n[[cross_bridge]]\nname = \"X\"\nmembers = [\"REF:A\", \"U1\"]\n").is_err());
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"REF:A\", \"U1\"]\ncallsign = \"\"\n").is_err());
        // DMR members are SYSTEM:TS:TG; the transcoder joins the DMR router on slot 1.
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"HB:2:91\", \"U1\"]\nradio_id = 3100001\n").unwrap();
        assert_eq!(c.cross_families(&c.cross_bridges[0]), ["analog", "dmr"]);
        assert_eq!(c.cross_dmr_members(&c.cross_bridges[0]), [("HB".to_string(), 2, 91)]);
        let r = &c.bridge_specs()[0];
        assert_eq!(r.name, "X~dmr");
        assert_eq!(r.rules.iter().map(|r| (r.system.as_str(), r.ts, r.tgid)).collect::<Vec<_>>(), [("HB", 2, 91), ("xc:X", 1, 91)]);
        for bad in ["HB:3:91", "HB:1:0", "HB", "HB:9"] {
            assert!(with(&format!("[[cross_bridge]]\nname = \"X\"\nmembers = [\"{bad}\", \"U1\"]\n")).is_err(), "{bad}");
        }
        let taken = "[[bridge]]\nname = \"B\"\n[[bridge.rule]]\nsystem = \"HB\"\nts = 2\ntgid = 91\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n";
        assert!(with(&format!("{taken}[[cross_bridge]]\nname = \"X\"\nmembers = [\"HB:2:91\", \"U1\"]\n")).is_err());
        // NXDN: a system name; the source ID must fit 16 bits (nxdn_id, else radio_id).
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"NX\", \"U1\"]\nradio_id = 4321\n").unwrap();
        assert_eq!(c.cross_families(&c.cross_bridges[0]), ["analog", "nxdn"]);
        assert_eq!(c.nxdn_bridge_specs()[0].members, [Member::new("NX", ""), Member::new("xc:X", "")]);
        assert_eq!(c.cross_bridges[0].nxdn_source(), Some(4321));
        assert_eq!(c.cross_nxdn_tg(&c.cross_bridges[0]), Some(10200));
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"NX\", \"HB:1:9\"]\nradio_id = 3100001\n").is_err());
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"NX\", \"HB:1:9\"]\nradio_id = 3100001\nnxdn_id = 65000\n").unwrap();
        assert_eq!(c.cross_bridges[0].nxdn_source(), Some(65000));
        // YSF: a system name; the callsign (gateway and default source) fits 10 characters.
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\ncallsign = \"N0OLU\"\n").unwrap();
        assert_eq!(c.cross_families(&c.cross_bridges[0]), ["analog", "ysf"]);
        assert_eq!(c.ysf_bridge_specs()[0].members, [Member::new("YS", ""), Member::new("xc:X", "")]);
        assert!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\ncallsign = \"N0OLU-123456\"\n").is_err());
        // The YSF voice mode sent: "dn" by default, or "vw".
        assert_eq!(c.cross_bridges[0].ysf_mode, "dn");
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\ncallsign = \"N0OLU\"\nysf_mode = \"vw\"\n").unwrap();
        assert_eq!(c.cross_bridges[0].ysf_mode, "vw");
        assert_eq!(c.cross_bridges[0].max_streams, 0);
        assert!(c.cross_bridges[0].level_control);
        assert_eq!(c.cross_bridges[0].level_dbfs, -18.0);
        assert_eq!(c.cross_bridges[0].analog_highpass_hz, 300);
        let e = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\nanalog_highpass_hz = 50\n").unwrap_err().to_string();
        assert!(e.contains("analog_highpass_hz"), "{e}");
        assert_eq!(with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\nanalog_highpass_hz = 0\n").unwrap().cross_bridges[0].analog_highpass_hz, 0);
        let c = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\nlevel_control = false\nlevel_dbfs = -22\n").unwrap();
        assert_eq!((c.cross_bridges[0].level_control, c.cross_bridges[0].level_dbfs), (false, -22.0));
        let e = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\nlevel_dbfs = -3\n").unwrap_err().to_string();
        assert!(e.contains("level_dbfs"), "{e}");
        let e = with("[[cross_bridge]]\nname = \"X\"\nmembers = [\"YS\", \"U1\"]\ncallsign = \"N0OLU\"\nysf_mode = \"vd1\"\n").unwrap_err().to_string();
        assert!(e.contains("ysf_mode"), "{e}");
        let c = with("[codecs]\ncodec2_library = \"/opt/codec2/libcodec2.so\"\n").unwrap();
        assert_eq!(c.codecs.codec2_library.as_deref(), Some("/opt/codec2/libcodec2.so"));
        let c = with("[[codecs.dvsi]]\nname = \"thumbdv\"\nserial = \"/dev/ttyUSB0\"\n[[codecs.dvsi]]\nname = \"ambeserver\"\nserver = \"127.0.0.1:2460\"\nchannels = 3\n").unwrap();
        assert_eq!((c.codecs.dvsi[0].baud, c.codecs.dvsi[0].flow_control, c.codecs.dvsi[0].channels), (460800, true, 1));
        assert_eq!(c.codecs.dvsi[1].server.as_deref(), Some("127.0.0.1:2460"));
        assert!(with("[[codecs.dvsi]]\nname = \"x\"\n").is_err(), "neither serial nor server");
        assert!(with("[[codecs.dvsi]]\nname = \"x\"\nserver = \"h:1\"\nchannels = 2\n").is_err());
    }

    #[test]
    fn a_public_api_needs_users_and_tls() {
        let base = "version = 1\n[api]\n";
        let ok = |extra: &str| Config::from_toml(&format!("{base}{extra}")).map(|_| ()).map_err(|e| e.to_string());
        assert!(ok("listen = \"127.0.0.1:8080\"").is_ok());
        assert!(ok("listen = \"[::1]:8080\"").is_ok());
        assert!(ok("listen = \"localhost:8080\"").is_ok());
        assert!(ok("listen = \"0.0.0.0:8080\"").unwrap_err().contains("users_file"));
        assert!(ok("listen = \"0.0.0.0:8080\"\nusers_file = \"u.toml\"").unwrap_err().contains("TLS"));
        assert!(ok("listen = \"0.0.0.0:8080\"\nusers_file = \"u.toml\"\ntrusted_proxies = [\"10.0.0.0/8\"]").is_ok());
        assert!(ok("listen = \"0.0.0.0:8080\"\nusers_file = \"u.toml\"\ntls_cert = \"c\"\ntls_key = \"k\"").is_ok());
        assert!(ok("listen = \"0.0.0.0:8080\"\ninsecure = true").is_ok());
        assert!(ok("listen = \"0.0.0.0:8080\"\nenabled = false").is_ok());
        assert!(ok("trusted_proxies = [\"not-an-address\"]").unwrap_err().contains("trusted_proxies"));
    }

    #[test]
    fn ysf_reflector_id_must_be_five_digits() {
        let base = "version = 1\n[[system]]\nname = \"Y\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"US-NC 440\"\n";
        let ok = Config::from_toml(&format!("{base}reflector_id = 441\n")).unwrap();
        assert!(matches!(&ok.systems[0].mode, Mode::YsfReflector { reflector_id: Some(441), .. }));
        for bad in ["0", "100000"] {
            assert!(Config::from_toml(&format!("{base}reflector_id = {bad}\n")).is_err(), "{bad}");
        }
    }


    const HUB: &str = "version = 1\n[[system]]\nname = \"HUB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:4569\"\n[system.hub]\npassphrase = \"pw\"\nlinks = [\"41002\"]\n[[system]]\nname = \"M\"\nmode = \"master\"\nlisten = \"127.0.0.1:62031\"\npassphrase = \"abcdefghij\"\n[[cross_bridge]]\nname = \"X\"\nmembers = [\"M:1:31340\", \"HUB:41001\"]\n";

    fn hub_of(c: &Config) -> Iax2Hub {
        let Mode::Iax2 { hub, .. } = &c.systems.iter().find(|s| s.name == "HUB").unwrap().mode else { panic!() };
        hub.clone().expect("a hub")
    }

    fn invalid(toml: &str) -> String {
        match Config::from_toml(toml).and_then(|c| c.validate().map(|_| c)) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("accepted"),
        }
    }

    #[test]
    fn hub_parses_and_defaults() {
        let c = Config::from_toml(HUB).unwrap();
        c.validate().unwrap();
        let h = hub_of(&c);
        assert!(h.register && h.verify_ip);
        assert_eq!(h.links, vec!["41002".to_string()]);
        assert!(h.allow.is_empty() && h.deny.is_empty());
        assert_eq!(c.hub_bridges("HUB"), vec!["X".to_string()]);
    }

    #[test]
    fn hub_needs_allstar_profile() {
        let e = invalid(&HUB.replace("profile = \"allstar\"\n", ""));
        assert!(e.contains("allstar"), "{e}");
    }

    #[test]
    fn hub_needs_password_to_register() {
        let e = invalid(&HUB.replace("passphrase = \"pw\"\n", ""));
        assert!(e.contains("password") || e.contains("passphrase"), "{e}");
        // Not registering needs no password.
        let c = Config::from_toml(&HUB.replace("passphrase = \"pw\"\n", "register = false\n")).unwrap();
        c.validate().unwrap();
    }

    #[test]
    fn hub_in_two_bridges_is_an_error() {
        let two = format!("{HUB}[[system]]\nname = \"M2\"\nmode = \"master\"\nlisten = \"127.0.0.1:62032\"\npassphrase = \"abcdefghij\"\n[[cross_bridge]]\nname = \"Y\"\nmembers = [\"M2:1:440\", \"HUB:41001\"]\n");
        let e = invalid(&two);
        assert!(e.contains("one bridge"), "{e}");
        // An analog bridge and a cross bridge: the hub check names both.
        let mixed = format!("{HUB}[[system]]\nname = \"U\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34001\"\nremote = \"127.0.0.1:32001\"\n[[analog_bridge]]\nname = \"A\"\nmembers = [\"U\", \"HUB\"]\n");
        let e = invalid(&mixed);
        assert!(e.contains("joins one bridge only, but is in A, X"), "{e}");
    }

    const ECHOLINK: &str = "version = 1\n[[system]]\nname = \"EL\"\nmode = \"echolink\"\ncallsign = \"N0CALL-R\"\npassphrase = \"x\"\nsysop_name = \"N0CALL\"\nlocation = \"Anytown ST\"\nemail = \"a@b.c\"\n";

    #[test]
    fn echolink_system_parses_with_defaults() {
        let c = Config::from_toml(ECHOLINK).unwrap();
        c.validate().unwrap();
        let Mode::Echolink { max_stations, rtcp_timeout, servers, welcome, .. } = &c.systems[0].mode else { panic!() };
        assert_eq!((*max_stations, *rtcp_timeout, servers.len()), (20, 10, 4));
        assert!(welcome.is_empty());
        assert_eq!(cross_family(&c.systems[0].mode), Some("analog"));
        assert!(!c.systems[0].mode.is_dmr());
        assert!(c.systems[0].mode.is_echolink());
        assert_eq!(c.echolink_system().map(|s| s.name.as_str()), Some("EL"));
        assert_eq!(c.systems[0].secret.passphrase.as_deref(), Some("x"));
    }

    #[test]
    fn echolink_lists_round_trip() {
        let t = format!("{ECHOLINK}allow_calls = [\"K1ABC\"]\ndeny_calls = [\"W9XYZ-L\"]\nlinks = [\"123456\", \"N1CALL-R\"]\n");
        let c = Config::from_toml(&t).unwrap();
        c.validate().unwrap();
        let Mode::Echolink { allow, deny, links, .. } = &Config::from_toml(&c.to_toml()).unwrap().systems[0].mode else { panic!() };
        assert_eq!((allow.as_slice(), deny.as_slice(), links.len()), (&["K1ABC".to_string()][..], &["W9XYZ-L".to_string()][..], 2));
    }

    #[test]
    fn echolink_rejects_two_systems() {
        let two = format!("{ECHOLINK}[[system]]\nname = \"EL2\"\nmode = \"echolink\"\ncallsign = \"N0CALL-L\"\npassphrase = \"x\"\nlisten = \"127.0.0.1:5198\"\n");
        let e = invalid(&two);
        assert!(e.contains("EL2") && e.contains("one"), "{e}");
    }

    #[test]
    fn echolink_rejects_wrong_listen_port() {
        let e = invalid(&format!("{ECHOLINK}listen = \"0.0.0.0:5300\"\n"));
        assert!(e.contains("EL") && e.contains("5198"), "{e}");
        // The control port belongs to the system too.
        let other = format!("{ECHOLINK}[[system]]\nname = \"U\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:5199\"\nremote = \"127.0.0.1:32001\"\n");
        let e = invalid(&other);
        assert!(e.contains("5199"), "{e}");
        Config::from_toml(&format!("{ECHOLINK}listen = \"127.0.0.1:5198\"\n")).unwrap().validate().unwrap();
    }

    #[test]
    fn echolink_rejects_bad_callsign() {
        for bad in ["bad call", "AB", "TOOLONGCALL", "K1ABC-X", ""] {
            let e = invalid(&ECHOLINK.replace("N0CALL-R", bad));
            assert!(e.contains("EL") && e.contains("callsign"), "{bad}: {e}");
        }
        for ok in ["k1abc", "K1ABC-L", "*ECHOTEST*", "*CONF-1*"] {
            Config::from_toml(&ECHOLINK.replace("N0CALL-R", ok)).unwrap().validate().unwrap();
        }
    }

    #[test]
    fn echolink_needs_a_password() {
        let e = invalid(&ECHOLINK.replace("passphrase = \"x\"\n", ""));
        assert!(e.contains("EL") && (e.contains("password") || e.contains("passphrase")), "{e}");
        Config::from_toml(&ECHOLINK.replace("passphrase = \"x\"", "passphrase_file = \"/etc/olu/echolink-EL.pass\"")).unwrap().validate().unwrap();
    }

    #[test]
    fn echolink_rejects_bad_links_and_lists() {
        for extra in ["links = [\"abc def\"]", "links = [\"\"]", "allow_calls = [\"K1 ABC\"]", "deny_calls = [\"\"]"] {
            let e = invalid(&format!("{ECHOLINK}{extra}\n"));
            assert!(e.contains("EL"), "{extra}: {e}");
        }
    }

    #[test]
    fn echolink_rejects_its_own_callsign_as_a_link() {
        for own in ["N0CALL-R", "n0call-r"] {
            let e = invalid(&format!("{ECHOLINK}links = [\"{own}\"]\n"));
            assert!(e.contains("EL") && e.contains("itself"), "{own}: {e}");
        }
    }

    #[test]
    fn echolink_rejects_control_characters_in_text() {
        let base = |field: &str, v: &str| {
            let mut c = Config::from_toml(ECHOLINK).unwrap();
            let Mode::Echolink { location, email, sysop_name, welcome, .. } = &mut c.systems[0].mode else { panic!() };
            match field {
                "location" => *location = v.into(),
                "email" => *email = v.into(),
                "sysop_name" => *sysop_name = v.into(),
                _ => *welcome = v.into(),
            }
            c.validate()
        };
        for field in ["location", "email", "sysop_name", "welcome"] {
            let e = base(field, "a\rb").unwrap_err().to_string();
            assert!(e.contains("EL") && e.contains(field), "{field}: {e}");
            assert!(base(field, "a\u{1b}b").is_err(), "{field}");
            base(field, "Plain text, ok").unwrap();
        }
    }

    #[test]
    fn echolink_in_two_bridges_is_an_error() {
        let base = format!("{ECHOLINK}[[system]]\nname = \"U\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34001\"\nremote = \"127.0.0.1:32001\"\n[[system]]\nname = \"U2\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:34002\"\nremote = \"127.0.0.1:32002\"\n");
        let one = format!("{base}[[analog_bridge]]\nname = \"A\"\nmembers = [\"U\", \"EL\"]\n");
        let c = Config::from_toml(&one).unwrap();
        c.validate().unwrap();
        assert_eq!(c.hub_bridges("EL"), vec!["A".to_string()]);
        let two = format!("{one}[[analog_bridge]]\nname = \"B\"\nmembers = [\"U2\", \"EL\"]\n");
        let e = invalid(&two);
        assert!(e.contains("EL") && e.contains("one bridge"), "{e}");
    }

    #[test]
    fn hub_in_no_bridge_is_allowed() {
        let lone = &HUB[..HUB.find("[[cross_bridge]]").unwrap()];
        let c = Config::from_toml(lone).unwrap();
        // Valid (the daemon warns about it), and in no bridge.
        c.validate().unwrap();
        assert!(c.hub_bridges("HUB").is_empty());
    }

    #[test]
    fn hub_node_numbers_are_digits() {
        for (from, to) in [("links = [\"41002\"]", "links = [\"5122x\"]"), ("links = [\"41002\"]", "links = [\"41002\"]\ndeny = [\"abc\"]"), ("links = [\"41002\"]", "links = [\"41002\"]\nallow = [\"1;2\"]")] {
            let e = invalid(&HUB.replace(from, to));
            assert!(e.contains("node number"), "{e}");
        }
        let c = Config::from_toml(&HUB.replace("links = [\"41002\"]", "allow = [\"*\"]")).unwrap();
        c.validate().unwrap();
        let c = Config::from_toml(&HUB.replace("links = [\"41002\"]", "links = [\"1999@127.0.0.1:4570\"]")).unwrap();
        c.validate().unwrap();
        let e = invalid(&HUB.replace("links = [\"41002\"]", "links = [\"1999@nowhere\"]"));
        assert!(e.contains("node number"), "{e}");
    }

    #[test]
    fn a_wrong_allstar_node_names_the_right_ones() {
        let text = "version = 1\n[[system]]\nname = \"N1\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41004\"\nlisten = \"127.0.0.1:4570\"\n[system.hub]\nregister = false\n[[system]]\nname = \"N2\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:4569\"\n[system.hub]\nregister = false\n[[analog_bridge]]\nname = \"A\"\nmembers = [\"N1:27220\", \"N2\"]\n";
        let e = Config::from_toml(text).unwrap_err().to_string();
        assert!(e.contains("N1 has node 41004") && e.contains("\"N1:41004\""), "{e}");
    }

    const WX_CALLS: &str = r#"
version = 1

[[system]]
name = "PBX"
mode = "iax2"
listen = "0.0.0.0:4570"

[[system.trunk]]
name = "office"
to = "198.51.100.7"
user = "olu"
context = "weather-in"

[[system]]
name = "WX"
mode = "weather"
radio_id = 3100001
tts = ["/bin/true"]

[[system.area]]
name = "Test County"
zones = ["WAC045"]
tg = 10

[[system.area.call]]
system = "PBX"
trunk = "office"
exten = "8000"
kind = "page"

[[system.area.call]]
system = "PBX"
trunk = "office"
exten = "201"
kind = "phone"
"#;

    #[test]
    fn weather_calls_parse_and_default() {
        let c = Config::from_toml(WX_CALLS).expect("valid");
        let Mode::Weather { areas, .. } = &c.systems[1].mode else { panic!("weather") };
        let calls = &areas[0].calls;
        assert_eq!((calls[0].kind, calls[0].plays(), calls[0].ring_secs()), (WeatherCallKind::Page, 1, 45));
        assert_eq!((calls[1].kind, calls[1].plays(), calls[1].exten.as_str()), (WeatherCallKind::Phone, 2, "201"));
        let Mode::Iax2 { trunks, .. } = &c.systems[0].mode else { panic!("iax2") };
        assert_eq!((trunks[0].name.as_str(), trunks[0].to.as_str(), trunks[0].context.as_deref()), ("office", "198.51.100.7", Some("weather-in")));
    }

    #[test]
    fn weather_calls_are_checked() {
        let err = |from: &str, to: &str| match Config::from_toml(&WX_CALLS.replacen(from, to, 1)) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("{from} -> {to} accepted"),
        };
        assert!(err("system = \"PBX\"\ntrunk", "system = \"NOPE\"\ntrunk").contains("no iax2 system"));
        assert!(err("mode = \"iax2\"", "mode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1999\"").contains("plain"));
        assert!(err("trunk = \"office\"", "trunk = \"home\"").contains("no trunk"));
        assert!(err("context = \"weather-in\"", "passphrase = \"inline-secret\"").contains("use passphrase_file or passphrase_env"));
        assert!(err("exten = \"8000\"", "exten = \"\"").contains("exten"));
        assert!(err("kind = \"page\"", "kind = \"page\"\nring_secs = 3").contains("ring_secs"));
        assert!(err("kind = \"page\"", "kind = \"page\"\nplays = 4").contains("plays"));
        assert!(err("[[system]]\nname = \"WX\"", "[[system.trunk]]\nname = \"office\"\nto = \"198.51.100.8\"\n\n[[system]]\nname = \"WX\"").contains("trunk"));
    }
}
