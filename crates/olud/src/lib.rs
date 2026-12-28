//! OpenLink Universal daemon runtime: binds every configured system to a UDP socket, runs its
//! protocol state machine, and connects all systems through the router.

pub mod analysis;
pub mod announce;
mod dprs;
pub mod dstarlinks;
pub mod talkgroups;
pub mod handover;
pub mod xlx;
pub mod reflectors;
pub mod rename;
pub mod ipsc;
pub mod openbridge;
pub mod api;
pub mod audit;
pub mod auth;
pub mod callsigns;
pub mod control;
pub mod echo;
pub mod weather;
pub mod pages;
pub mod guard;
pub mod httpguard;
pub mod level;
pub mod sdnotify;
pub mod host;
pub mod logs;
pub mod metrics;
pub mod web;
mod m17;
mod dstar;
mod nxdn;
mod p25;
mod usrp;
mod iax2;
mod engine;
mod nodedns;
mod aslreg;
mod eldir;
mod echolink;
mod aslstats;
mod hub;
mod overload;
mod pass;
mod remote;
mod xcode;
mod ysf;
mod signal;
pub mod status;

use anyhow::{Context, Result};
use olu_config::{Config, Mode, ResolvedAcls};
use olu_dmr::hbp::Dmrd;
use olu_dmr::ipsc::master::IpscMaster;
use olu_dmr::ipsc::peer::IpscPeer;
use olu_dmr::master::Master;
use olu_dmr::openbridge::OpenBridge;
use olu_dmr::peer::PeerClient;
use olu_dmr::{AclSet, Event, Output};
use olu_router::{Router, RouterEvent};
use status::{now_ms, LastHeard, PeerSummary, Shared, Status, SystemStatus};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Frames queued per system before new frames are dropped (backpressure without blocking routing).
pub(crate) const QUEUE: usize = 512;

#[allow(clippy::large_enum_variant)] // one per system, lives for the task's lifetime
enum Machine {
    Master(Master),
    Peer(PeerClient),
    OpenBridge(OpenBridge),
    IpscPeer(IpscPeer),
    IpscMaster(IpscMaster),
}

pub(crate) struct RouterMsg {
    pub(crate) system: String,
    pub(crate) frame: Dmrd,
    /// A built-in system's call into this bridge (announcements), rather than through the
    /// bridges whose rules match it.
    pub(crate) bridge: Option<String>,
    /// How strongly one of our own repeaters or hotspots received this frame.
    pub(crate) rssi_dbm: Option<i16>,
}

/// A running daemon.
pub struct Handle {
    /// Bound UDP address of each enabled system, as first started.
    pub addrs: HashMap<String, SocketAddr>,
    pub api_addr: Option<SocketAddr>,
    pub status: Shared,
    pub daemon: Arc<control::Daemon>,
    api: Option<api::Server>,
    /// Saves recent calls (with global.data_dir): told to stop, then awaited, on stop.
    persist: Option<(tokio::sync::watch::Sender<bool>, tokio::task::JoinHandle<()>)>,
}

impl Handle {
    /// Signal shutdown (MSTCL / RPTCL are sent) and wait for every task.
    pub async fn stop(self) {
        if let Some(a) = self.api {
            a.stop().await;
        }
        self.daemon.stop().await;
        if let Some((tx, task)) = self.persist {
            let _ = tx.send(true);
            let _ = task.await;
        }
    }
}

/// Start everything described by `cfg` (no configuration file: the API cannot save changes).
pub async fn start(cfg: Config) -> Result<Handle> {
    let text = cfg.to_toml();
    start_with(cfg, text, None).await
}

/// Start from a configuration file; the API can edit and reload it.
pub async fn run(path: &std::path::Path) -> Result<Handle> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let cfg = Config::from_toml(&text)?;
    start_with(cfg, text, Some(path.to_path_buf())).await
}

async fn start_with(cfg: Config, text: String, path: Option<std::path::PathBuf>) -> Result<Handle> {
    xlx::mark_start();
    cfg.validate()?;
    let status: Shared = Arc::new(RwLock::new(Status::default()));
    let mut persist = None;
    if let Some(dir) = cfg.global.data_dir.as_deref().map(std::path::PathBuf::from) {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(dir = %dir.display(), error = %e, "data_dir not usable: recent calls and callsigns are not kept");
        } else {
            let p = status::persist::path(&dir);
            let kept = status::persist::load(&p);
            if !kept.is_empty() {
                tracing::info!(calls = kept.len(), "recent calls restored");
            }
            status.write().expect("status lock").last_heard = kept.into();
            status.read().expect("status lock").announce.open(&dir);
            let (tx, rx) = tokio::sync::watch::channel(false);
            persist = Some((tx, status::persist::task(p, status.clone(), rx)));
            if cfg.global.callsign_lookup {
                let d = status.read().expect("status lock").callsigns.clone();
                callsigns::start(dir.clone(), cfg.global.callsign_url.clone(), d);
                // NXDN IDs are their own numbering: their list names NXDN callers (last heard,
                // other modes on cross bridges, D-PRS positions).
                if cfg.systems.iter().any(|s| s.mode.is_nxdn()) {
                    let d = status.read().expect("status lock").nxdn_callsigns.clone();
                    callsigns::start_list(dir.clone(), callsigns::NXDN_FILE, callsigns::NXDN_URL.into(), d, "NXDN ID list");
                }
            }
        }
    }
    let api_cfg = cfg.api.clone();
    let daemon = control::Daemon::new(cfg, text, path, status.clone())?;
    if daemon.auth.enabled() && !daemon.auth.has_users() {
        tracing::warn!("api.users_file has no users: use web setup or run `olud user add NAME --role admin` before starting");
    }
    daemon.start_engine().await?;
    let api = if api_cfg.enabled {
        match api::serve(daemon.clone(), &api_cfg).await {
            Ok(a) => Some(a),
            Err(e) => {
                daemon.stop().await;
                return Err(e);
            }
        }
    } else {
        None
    };
    let addrs = daemon.cur.read().expect("config").addrs.clone();
    Ok(Handle { addrs, api_addr: api.as_ref().map(|a| a.addr), status, daemon, api, persist })
}

fn acl_sets(levels: &[Option<&ResolvedAcls>]) -> Vec<AclSet> {
    levels
        .iter()
        .flatten()
        .map(|a| AclSet { subscriber: a.subscriber.clone(), tg_ts1: a.tg_ts1.clone(), tg_ts2: a.tg_ts2.clone() })
        .collect()
}

/// A DVSI device's provider. It is opened on first use, so a missing device does not stop the
/// daemon; `olud check` opens it.
pub fn dvsi_provider(d: &olu_config::DvsiDevice) -> olu_codec::dvsi::Dvsi {
    use olu_codec::dvsi::{DeviceConfig, Dvsi, Link};
    let link = match (&d.serial, &d.server) {
        (Some(path), _) => Link::Serial { path: path.clone(), baud: d.baud, rts_cts: d.flow_control },
        (None, Some(s)) => Link::Server(s.clone()),
        (None, None) => unreachable!("validated: serial or server"),
    };
    let mut c = DeviceConfig::new(&d.name, link);
    c.channels = d.channels;
    c.gain_in = d.gain_in;
    c.gain_out = d.gain_out;
    Dvsi::new(c)
}

/// The codec providers: the built-in codecs, DVSI devices, Codec2 if its library loads, then tcd.
pub fn codec_registry(cfg: &Config) -> olu_codec::Registry {
    let mut r = olu_codec::Registry::new();
    r.add(Arc::new(olu_codec::Builtin));
    // Hardware first: where a DVSI device can do a profile it is preferred.
    for d in &cfg.codecs.dvsi {
        r.add(Arc::new(dvsi_provider(d)));
    }
    match olu_codec::codec2::Codec2::load(cfg.codecs.codec2_library.as_deref()) {
        Ok(c) => {
            tracing::info!(library = c.path(), "codec2 provider loaded");
            r.add(Arc::new(c));
        }
        Err(e) => tracing::info!(error = %e, "codec2 provider not available"),
    }
    if let Some(path) = &cfg.codecs.tcd_library {
        match olu_codec::tcd::Tcd::load(path) {
            Ok(t) => {
                tracing::info!(library = t.path(), "tcd provider loaded");
                r.add(Arc::new(t));
            }
            Err(e) => tracing::error!(error = %e, "tcd provider not available"),
        }
    }
    r
}

fn cross_ident(cfg: &Config, b: &olu_config::CrossBridge) -> std::result::Result<xcode::Ident, String> {
    let dmr_tg = cfg.cross_dmr_tg(b);
    Ok(xcode::Ident { callsign: olu_m17::Address::parse(&b.callsign).map_err(|e| e.to_string())?, radio_id: b.radio_id, dstar: olu_dstar::Call::new(&b.callsign.trim().to_ascii_uppercase()), dmr_tg, nxdn_id: b.nxdn_source().unwrap_or(1), nxdn_tg: cfg.cross_nxdn_tg(b).unwrap_or(0), ysf: olu_ysf::Callsign::new(&b.callsign.trim().to_ascii_uppercase()), ysf_full_rate: b.ysf_mode == "vw", level_dbfs: b.level_control.then_some(b.level_dbfs), analog_src: false, highpass_hz: (b.analog_highpass_hz > 0).then_some(f64::from(b.analog_highpass_hz)), expander: b.analog_noise_reduction })
}

/// Whether a cross bridge has the codecs it needs.
pub fn cross_bridge_ready(cfg: &Config, registry: &olu_codec::Registry, b: &olu_config::CrossBridge) -> Result<(), String> {
    let fams = cfg.cross_families(b).iter().filter_map(|f| xcode::Family::from_name(f)).collect();
    xcode::Transcoder::new(fams, registry.clone(), cross_ident(cfg, b)?).map(|_| ())
}

/// Start everything described by `cfg`.
pub(crate) async fn start_engine(cfg: Config, status: Shared) -> Result<control::Engine> {
    engine::start(cfg, status).await
}

#[allow(clippy::too_many_arguments)]
async fn system_task(
    name: String,
    sock: guard::Socket,
    mut machine: Machine,
    mut remote: Option<remote::Remote>,
    mut outbox: mpsc::Receiver<Dmrd>,
    to_router: mpsc::Sender<RouterMsg>,
    status: Shared,
    ping: Duration,
    mut dprs: Option<dprs::DmrTap>,
    checkers: Vec<std::net::IpAddr>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 2048];
    let mut ticker = tokio::time::interval(ping);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stopping = false;
    // The last OpenBridge call refused, so each is logged once.
    let mut refused_stream: Option<u32> = None;
    loop {
        let mut ingress = None;
        let outputs: Vec<Output> = tokio::select! {
            r = sock.recv_from(&mut buf) => match r {
                Ok((n, from)) => {
                    ingress = Some(from);
                    let now = Instant::now();
                    let data = &buf[..n];
                    bump(&status, &name, |s| s.rx_packets += 1);
                    match &mut machine {
                        Machine::Master(m) => m.handle(data, from, now),
                        Machine::Peer(p) => p.handle(data, from, now),
                        Machine::IpscPeer(p) => p.handle(data, from, now),
                        Machine::IpscMaster(m) => m.handle(data, from, now),
                        Machine::OpenBridge(o) => match o.receive(data, from) {
                            Ok(d) => vec![Output::Received(d)],
                            Err(reason) => {
                                tracing::debug!(system = %name, %from, ?reason, "OpenBridge packet dropped");
                                if reason == olu_dmr::DropReason::BadAuth {
                                    bump(&status, &name, |s| s.dropped_malformed += 1);
                                } else {
                                    // Refused after its HMAC checked out, so the fields are the partner's.
                                    bump(&status, &name, |s| s.dropped_filtered += 1);
                                    if let Ok(d) = Dmrd::parse(&data[..olu_dmr::hbp::DMRD_LEN]) {
                                        if refused_stream.replace(d.stream_id) != Some(d.stream_id) && logs::allow_event(&name) {
                                            tracing::info!(system = %name, ?reason, src = d.src, dst = d.dst, slot = ?d.slot(), stream_id = d.stream_id, "OpenBridge call refused");
                                        }
                                    }
                                }
                                vec![]
                            }
                        },
                    }
                }
                Err(e) => {
                    // ICMP port unreachable etc. surface here on some platforms; keep serving.
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some(d) = outbox.recv() => match &mut machine {
                Machine::Master(m) => m.send_to_peers(&d),
                Machine::Peer(p) => p.send_dmrd(&d),
                Machine::OpenBridge(o) => vec![o.send(&d)],
                Machine::IpscPeer(p) => p.send_dmrd(&d, Instant::now()),
                Machine::IpscMaster(m) => m.send_dmrd(&d, Instant::now()),
            },
            a = remote::changed(&mut remote) => match &mut machine {
                Machine::Peer(p) => p.set_master(a),
                Machine::OpenBridge(o) => {
                    o.set_target(a);
                    vec![]
                }
                Machine::IpscPeer(p) => p.set_master(a),
                Machine::Master(_) | Machine::IpscMaster(_) => vec![],
            },
            _ = ticker.tick(), if remote::ready(&remote) => {
                let now = Instant::now();
                match &mut machine {
                    Machine::Master(m) => m.tick(now),
                    Machine::Peer(p) => p.tick(now),
                    Machine::OpenBridge(_) => vec![],
                    Machine::IpscPeer(p) => p.tick(now),
                    Machine::IpscMaster(m) => m.tick(now),
                }
            },
            r = shutdown.changed() => {
                // A closed channel (Handle dropped) also means stop.
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                let handover = handover::of(&status);
                if handover.keep(&name) {
                    if let Machine::Master(master) = machine {
                        tracing::info!(system = %name, "handed over DMR master and peer sessions");
                        handover.put(&name, (sock, master));
                        return;
                    }
                }
                let outs = match &mut machine {
                    Machine::Master(m) => m.shutdown(),
                    Machine::Peer(p) => p.shutdown(),
                    Machine::OpenBridge(_) => vec![],
                    Machine::IpscPeer(p) => p.shutdown(),
                    Machine::IpscMaster(m) => m.shutdown(),
                };
                stopping = true;
                outs
            }
        };
        for o in outputs {
            match o {
                Output::Send(a, b) => {
                    if sock.send_to(&b, a).await.is_ok() {
                        bump(&status, &name, |s| s.tx_packets += 1);
                    }
                }
                Output::Received(frame) => {
                    if let (Some(tap), Some(from)) = (&mut dprs, ingress) {
                        tap.receive(&machine, from, &frame);
                    }
                    let rssi_dbm = if matches!(machine, Machine::Master(_)) { signal::rssi_dbm(&frame) } else { None };
                    if to_router.try_send(RouterMsg { system: name.clone(), frame, bridge: None, rssi_dbm }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => log_event(&name, &e, expected_refusal(&e, ingress, &checkers)),
            }
        }
        if stopping {
            tracing::info!(system = %name, "stopped");
            return;
        }
        refresh(&status, &name, &machine);
    }
}

/// A D-STAR link's client as configured, the watcher of its reflector's address, and its mode.
pub(crate) async fn dstar_client(s: &olu_config::System, shutdown: &watch::Receiver<bool>) -> (olu_dstar::client::Client, Option<remote::Remote>, &'static str) {
    let Mode::DstarClient { protocol, reflector, callsign, own_module, module, reflector_callsign, echo_module } = &s.mode else { unreachable!("a D-STAR link") };
    let mut remote = None;
    let mut cc = olu_dstar::client::ClientConfig::new(callsign, *own_module as u8, remote::start(&mut remote, &s.name, reflector, &s.listen, shutdown).await, *module as u8);
    cc.reflector_callsign = reflector_callsign.clone();
    cc.echo_playback = *echo_module == Some(*module);
    cc.proto = dstar_proto(*protocol);
    let mode = match protocol {
        olu_config::DstarProtocol::Dextra => "dextra-client",
        olu_config::DstarProtocol::Dcs => "dcs-client",
        olu_config::DstarProtocol::Dplus => "dplus-client",
    };
    (olu_dstar::client::Client::new(cc), remote, mode)
}

pub(crate) fn bump(status: &Shared, name: &str, f: impl FnOnce(&mut SystemStatus)) {
    if let Some(s) = status.write().expect("status lock").systems.get_mut(name) {
        f(s);
    }
}

/// A reflector's client list with `since_unix_ms`, when each was first listed; `before` is the
/// list as it was. A client is the same one while its address, callsign and module stay.
pub(crate) fn with_since(before: &serde_json::Value, mut now: serde_json::Value) -> serde_json::Value {
    let key = |c: &serde_json::Value| ["address", "callsign", "module"].map(|k| c[k].as_str().unwrap_or("").to_string());
    for c in now.as_array_mut().into_iter().flatten() {
        let known = before.as_array().into_iter().flatten().find(|b| key(b) == key(c)).map(|b| b["since_unix_ms"].clone());
        c["since_unix_ms"] = known.filter(|s| s.is_number()).unwrap_or_else(|| serde_json::json!(status::now_ms() as u64));
    }
    now
}

fn refresh(status: &Shared, name: &str, machine: &Machine) {
    let (state, peers) = match machine {
        Machine::Master(m) => (
            format!("{} peers", m.connected_peer_ids().len()),
            m.peers()
                .map(|p| PeerSummary {
                    peer_id: p.peer_id,
                    callsign: p.config.as_ref().map(|c| c.callsign.clone()).unwrap_or_default(),
                    address: p.addr.to_string(),
                    state: format!("{:?}", p.state).to_lowercase(),
                    pings_received: p.pings_received,
                    connected_at: (p.state == olu_dmr::master::PeerState::Connected).then_some(p.connected_at),
                })
                .collect(),
        ),
        Machine::Peer(p) => (format!("{:?}", p.state()).to_lowercase(), vec![]),
        Machine::OpenBridge(o) => (format!("target {}", o.target()), vec![]),
        Machine::IpscPeer(p) => ipsc_summary(p.status()),
        Machine::IpscMaster(m) => ipsc_summary(m.status()),
    };
    bump(status, name, |s| {
        s.state = state;
        s.peers = peers;
    });
}

/// An IPSC system's state and members, as the dashboard shows DMR systems.
fn ipsc_summary(st: olu_dmr::ipsc::IpscStatus) -> (String, Vec<PeerSummary>) {
    let members = st
        .members
        .into_iter()
        .map(|m| PeerSummary {
            peer_id: m.peer_id,
            callsign: String::new(),
            address: m.addr.to_string(),
            state: if m.registered { "registered".into() } else { "unregistered".into() },
            pings_received: 0,
            connected_at: None,
        })
        .collect();
    (st.state, members)
}

/// An IPSC system's authentication key: none, or 1-40 hex digits (surrounding white space, as a
/// key file may end with a newline, is ignored).
pub fn ipsc_key(s: &olu_config::System) -> Result<olu_dmr::ipsc::packet::Auth> {
    let key = s.secret.resolve_optional(&format!("system {}", s.name))?.unwrap_or_default();
    olu_dmr::ipsc::packet::Auth::from_hex(key.trim()).map_err(|e| anyhow::anyhow!("system {}: {e}", s.name))
}

/// A DMR system's secret is usable: a passphrase where one is needed, or a well-formed IPSC key
/// (which is optional).
pub fn dmr_secret_ok(s: &olu_config::System) -> Result<()> {
    if matches!(s.mode, Mode::IpscPeer { .. } | Mode::IpscMaster { .. }) {
        ipsc_key(s).map(|_| ())
    } else {
        s.secret.resolve(&format!("system {}", s.name)).map(|_| ()).map_err(Into::into)
    }
}

/// Whether this is a status checker's login being refused as expected. A lockout or any other
/// refusal is still a warning.
fn expected_refusal(e: &Event, from: Option<SocketAddr>, checkers: &[std::net::IpAddr]) -> bool {
    matches!(e, Event::LoginRejected { reason, .. } if reason == "bad passphrase")
        && from.is_some_and(|f| checkers.iter().any(|c| olu_core::net::canonical(*c) == olu_core::net::canonical(f.ip())))
}

fn log_event(system: &str, e: &Event, expected: bool) {
    match e {
        _ if expected => tracing::debug!(%system, event = ?e, "status checker"),
        Event::Dropped { .. } => tracing::info!(%system, event = ?e),
        Event::LoginRejected { .. } | Event::UplinkLost { .. } => tracing::warn!(%system, event = ?e),
        _ => tracing::info!(%system, event = ?e),
    }
}

async fn router_task(
    mut router: Router,
    mut rx: mpsc::Receiver<RouterMsg>,
    mut idle: mpsc::Receiver<announce::IdleQuery>,
    mut ctl: mpsc::UnboundedReceiver<engine::DmrCtl>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut outboxes: HashMap<String, mpsc::Sender<Dmrd>> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut gate = overload::StreamGate::default();
    let mut meters = signal::Meters::default();
    publish_bridges(&router, &status);
    loop {
        let mut strength = None;
        tokio::select! {
            // Changes first: a system joins before any frame for it is routed.
            biased;
            Some(c) = ctl.recv() => {
                match c {
                    engine::DmrCtl::Add(name, tx) => {
                        outboxes.insert(name, tx);
                    }
                    engine::DmrCtl::Remove(name) => {
                        outboxes.remove(&name);
                    }
                    engine::DmrCtl::Reconfigure(systems, bridges) => match router.reconfigure(systems, bridges, Instant::now()) {
                        Ok(()) => publish_bridges(&router, &status),
                        Err(e) => tracing::error!(error = %e, "DMR bridges not changed"),
                    },
                }
                continue;
            }
            Some(q) = idle.recv() => {
                let now = Instant::now();
                let _ = q.reply.send(q.bridges.iter().map(|b| router.bridge_idle(b, q.quiet, now)).collect());
                continue;
            }
            Some(m) = rx.recv() => {
                let now = Instant::now();
                if let Some(dbm) = m.rssi_dbm {
                    strength = meters.frame(&m.system, m.frame.stream_id, dbm, now).map(|dbm| (m.system.clone(), m.frame.stream_id, dbm));
                }
                let routed = match &m.bridge {
                    Some(b) => router.route_into(&m.system, b, &m.frame, now),
                    None => router.route(&m.system, &m.frame, now),
                };
                for r in routed {
                    if let Some(tx) = outboxes.get(&r.system) {
                        let (stream, last) = (r.frame.stream_id, r.frame.is_terminator());
                        gate.send(tx, &r.system, stream, last, r.frame, now).record(&status, &r.system);
                    }
                }
            }
            _ = ticker.tick() => {
                let now = Instant::now();
                router.tick(now);
                gate.tick(now);
                meters.tick(now);
            }
            r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { return },
        }
        let events = router.take_events();
        if events.is_empty() && strength.is_none() {
            continue;
        }
        let mut changed = false;
        {
            let mut st = status.write().expect("status lock");
            for e in &events {
                match e {
                    RouterEvent::CallStart { system, stream_id, src, dst, slot, call_type } => {
                        tracing::info!(%system, stream_id, src, dst, slot, ?call_type, "call start");
                        st.push_heard(LastHeard {
                            time_unix_ms: now_ms(),
                            system: system.clone(),
                            protocol: "dmr",
                            src: *src,
                            dst: *dst,
                            src_callsign: None,
                            dst_callsign: None,
                            src_name: None,
                            module: None,
                            slot: *slot,
                            call_type: format!("{call_type:?}").to_lowercase(),
                            stream_id: *stream_id,
                            duration_ms: None,
                            rssi_dbm: None,
                        });
                    }
                    RouterEvent::CallEnd { system, stream_id, duration_ms, .. } => {
                        tracing::info!(%system, stream_id, duration_ms, "call end");
                        if let Some(dbm) = meters.end(system, *stream_id) {
                            st.signal(system, *stream_id, dbm);
                        }
                        st.end_heard("dmr", system, *stream_id, *duration_ms);
                    }
                    RouterEvent::RuleChanged { .. } => {
                        tracing::info!(event = ?e, "bridge rule changed");
                        changed = true;
                    }
                    other => tracing::info!(event = ?other),
                }
            }
            if let Some((system, stream_id, dbm)) = strength {
                st.signal(&system, stream_id, dbm);
            }
        }
        if changed {
            publish_bridges(&router, &status);
        }
    }
}

fn publish_bridges(router: &Router, status: &Shared) {
    let v = serde_json::to_value(router.bridges()).unwrap_or_default();
    status.write().expect("status lock").bridges = v;
}

fn dstar_proto(p: olu_config::DstarProtocol) -> olu_dstar::Proto {
    match p {
        olu_config::DstarProtocol::Dextra => olu_dstar::Proto::DExtra,
        olu_config::DstarProtocol::Dcs => olu_dstar::Proto::Dcs,
        olu_config::DstarProtocol::Dplus => olu_dstar::Proto::DPlus,
    }
}

#[cfg(test)]
mod since_tests {
    use super::with_since;
    use serde_json::json;

    #[test]
    fn a_client_keeps_when_it_was_first_listed() {
        let a = json!({ "address": "192.0.2.1:42000", "callsign": "N0CALL", "module": "A" });
        let first = with_since(&json!(null), json!([a.clone()]));
        let t = first[0]["since_unix_ms"].as_u64().expect("a time");
        assert!(t > 1_600_000_000_000);
        let old = json!([{ "address": "192.0.2.1:42000", "callsign": "N0CALL", "module": "A", "since_unix_ms": 5 }]);
        let b = json!({ "address": "192.0.2.2:42000", "callsign": "N0CALL", "module": "A" });
        let moved = json!({ "address": "192.0.2.1:42000", "callsign": "N0CALL", "module": "B" });
        let next = with_since(&old, json!([b, a, moved]));
        assert_eq!(next[1]["since_unix_ms"], 5);
        assert_ne!(next[0]["since_unix_ms"], 5);
        assert_ne!(next[2]["since_unix_ms"], 5);
        // Not a list (a client link has none): left alone.
        assert_eq!(with_since(&old, json!(null)), json!(null));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_listed_checkers_wrong_passphrase_is_expected() {
        let cfg = olu_config::Config::from_toml("version = 1\n[global]\nstatus_checkers = [\"192.0.2.50\"]\n").unwrap();
        let refused = |reason: &str| Event::LoginRejected { peer_id: 1, reason: reason.into() };
        let expected = |e: &Event, from: &str| expected_refusal(e, from.parse().ok(), &cfg.global.status_checkers);
        assert!(expected(&refused("bad passphrase"), "192.0.2.50:5000"));
        assert!(expected(&refused("bad passphrase"), "[::ffff:192.0.2.50]:5000"));
        assert!(!expected(&refused("bad passphrase"), "192.0.2.51:5000"));
        assert!(!expected(&refused("bad passphrase; 192.0.2.50 locked out for 300 s after 5 failures"), "192.0.2.50:5000"));
        assert!(!expected(&refused("max peers reached"), "192.0.2.50:5000"));
        assert!(!expected_refusal(&refused("bad passphrase"), None, &cfg.global.status_checkers));
    }
}
