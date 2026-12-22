//! The running engine: one router per mode family, and the units joined to them (each system,
//! each cross bridge, the XLX directory report). Each unit has its own stop switch, so a
//! configuration change restarts only the units it touches; the routers take the new bridges
//! and rules while running and keep calls in progress on whatever did not change.
//!
//! Only a change to `[global]` or `[codecs]` restarts everything (see `control`).

use crate::pass::{Ctl, PassMsg};
use crate::status::{Shared, SystemStatus};
use crate::{announce, dstar, echo, echolink, eldir, guard, handover, iax2, m17, nxdn, p25, remote, usrp, weather, xcode, ysf, Machine, RouterMsg, QUEUE};
use anyhow::{anyhow, Context, Result};
use olu_config::{Config, Mode};
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::ipsc::master::{IpscMaster, IpscMasterConfig};
use olu_dmr::ipsc::packet::{Auth, Local};
use olu_dmr::ipsc::peer::{IpscPeer, IpscPeerConfig};
use olu_dmr::master::{Master, MasterConfig};
use olu_dmr::openbridge::{OpenBridge, OpenBridgeConfig};
use olu_dmr::peer::{PeerClient, PeerClientConfig};
use olu_dmr::Output;
use olu_router::bridge::{BridgeRouter, BridgeSpec as PassSpec};
use olu_router::{Router, SystemKind, SystemSpec};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

/// Changes to the DMR router while it runs.
pub(crate) enum DmrCtl {
    Add(String, mpsc::Sender<Dmrd>),
    Remove(String),
    Reconfigure(Vec<SystemSpec>, Vec<olu_router::BridgeSpec>),
}

/// The routers a family of systems talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fam {
    Dmr,
    M17,
    Ysf,
    Dstar,
    Nxdn,
    P25,
    Analog,
}

/// A pass-through router: frames in, and its control channel.
pub(crate) struct PassLeg<F> {
    pub to: mpsc::Sender<PassMsg<F>>,
    pub ctl: mpsc::UnboundedSender<Ctl<F>>,
}

impl<F> Clone for PassLeg<F> {
    fn clone(&self) -> Self {
        PassLeg { to: self.to.clone(), ctl: self.ctl.clone() }
    }
}

impl<F> PassLeg<F> {
    /// A new outbox for `name`, joined to this router.
    fn join(&self, name: &str) -> mpsc::Receiver<(String, F)> {
        let (tx, rx) = mpsc::channel(QUEUE);
        let _ = self.ctl.send(Ctl::Add(name.to_string(), tx));
        rx
    }
}

/// Channels into the running routers.
#[derive(Clone)]
pub(crate) struct Routers {
    dmr: mpsc::Sender<RouterMsg>,
    dmr_ctl: mpsc::UnboundedSender<DmrCtl>,
    idle: mpsc::Sender<announce::IdleQuery>,
    m17: PassLeg<olu_m17::StreamFrame>,
    ysf: PassLeg<olu_ysf::DataFrame>,
    dstar: PassLeg<olu_dstar::DvFrame>,
    dprs: Option<mpsc::Sender<crate::dprs::Report>>,
    nxdn: PassLeg<olu_nxdn::DataFrame>,
    p25: PassLeg<olu_p25::DataFrame>,
    analog: PassLeg<olu_core::PcmFrame>,
}

impl Routers {
    fn dmr_join(&self, name: &str) -> mpsc::Receiver<Dmrd> {
        let (tx, rx) = mpsc::channel(QUEUE);
        let _ = self.dmr_ctl.send(DmrCtl::Add(name.to_string(), tx));
        rx
    }

    fn leave(&self, fam: Fam, name: &str) {
        let n = name.to_string();
        let _ = match fam {
            Fam::Dmr => self.dmr_ctl.send(DmrCtl::Remove(n)).is_ok(),
            Fam::M17 => self.m17.ctl.send(Ctl::Remove(n)).is_ok(),
            Fam::Ysf => self.ysf.ctl.send(Ctl::Remove(n)).is_ok(),
            Fam::Dstar => self.dstar.ctl.send(Ctl::Remove(n)).is_ok(),
            Fam::Nxdn => self.nxdn.ctl.send(Ctl::Remove(n)).is_ok(),
            Fam::P25 => self.p25.ctl.send(Ctl::Remove(n)).is_ok(),
            Fam::Analog => self.analog.ctl.send(Ctl::Remove(n)).is_ok(),
        };
    }

    /// Give every router the bridges and rules of `cfg`.
    fn configure(&self, cfg: &Config) {
        let _ = self.dmr_ctl.send(DmrCtl::Reconfigure(dmr_specs(cfg), cfg.bridge_specs()));
        let _ = self.m17.ctl.send(Ctl::Specs(cfg.m17_bridge_specs()));
        let _ = self.ysf.ctl.send(Ctl::Specs(cfg.ysf_bridge_specs()));
        let _ = self.dstar.ctl.send(Ctl::Specs(cfg.dstar_bridge_specs()));
        let _ = self.nxdn.ctl.send(Ctl::Specs(cfg.nxdn_bridge_specs()));
        let _ = self.p25.ctl.send(Ctl::Specs(cfg.p25_bridge_specs()));
        let _ = self.analog.ctl.send(Ctl::Specs(cfg.analog_bridge_specs()));
    }
}

/// A system, cross bridge or other task that starts and stops on its own.
struct Unit {
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
    /// Routers it joined.
    fams: Vec<Fam>,
    /// Its settings, and what it takes from the rest of the configuration: a unit restarts
    /// when this changes.
    fp: String,
}

/// The XLX directory report's unit name.
const XLX: &str = "@xlx";

/// The running engine (routers and units).
pub struct Engine {
    pub addrs: HashMap<String, SocketAddr>,
    pub registry: olu_codec::Registry,
    /// Stops the routers.
    pub(crate) shutdown: watch::Sender<bool>,
    pub(crate) tasks: JoinSet<()>,
    units: BTreeMap<String, Unit>,
    routers: Routers,
    cfg: Config,
    status: Shared,
}

impl Engine {
    pub async fn stop(mut self) {
        for u in self.units.values() {
            let _ = u.stop.send(true);
        }
        for (_, u) in std::mem::take(&mut self.units) {
            if let Some(t) = u.task {
                let _ = t.await;
            }
        }
        let _ = self.shutdown.send(true);
        while self.tasks.join_next().await.is_some() {}
    }

    /// Apply `cfg` to the running engine: stop the units it changed or removed, have the
    /// routers take its bridges, start its new or changed units. Returns the units restarted,
    /// started or stopped, or `None` when `cfg` needs a full restart (`[global]` or `[codecs]`
    /// changed). On an error the engine is partly changed: restart it in full.
    pub(crate) async fn update(&mut self, cfg: &Config) -> Result<Option<Vec<String>>> {
        if json(&self.cfg.global) != json(&cfg.global) || json(&self.cfg.codecs) != json(&cfg.codecs) {
            return Ok(None);
        }
        cfg.validate()?;
        let want = fingerprints(cfg);
        let stop: Vec<String> = self.units.iter().filter(|(k, u)| want.get(*k) != Some(&u.fp)).map(|(k, _)| k.clone()).collect();
        let start: Vec<String> = want.iter().filter(|(k, fp)| self.units.get(*k).map(|u| &u.fp) != Some(*fp)).map(|(k, _)| k.clone()).collect();
        // Stop together (a D-STAR link waits for its unlink to be confirmed), then wait for all.
        let mut stopping = vec![];
        for k in &stop {
            let u = self.units.remove(k).expect("listed");
            for f in &u.fams {
                self.routers.leave(*f, k);
            }
            let _ = u.stop.send(true);
            stopping.push(u);
        }
        for u in stopping {
            if let Some(t) = u.task {
                let _ = t.await;
            }
        }
        {
            let mut st = self.status.write().expect("status lock");
            for k in &stop {
                st.systems.remove(k);
                self.addrs.remove(k);
            }
        }
        self.routers.configure(cfg);
        let ctx = Ctx::new(cfg, &self.status, &self.routers, &self.registry)?;
        for k in &start {
            let (u, local) = ctx.start_unit(k, &want[k]).await?;
            if let Some(a) = local {
                self.addrs.insert(k.clone(), a);
            }
            self.units.insert(k.clone(), u);
        }
        // Hubs that kept running: their permanent links, if those changed.
        for s in cfg.systems.iter().filter(|s| s.enabled && !start.contains(&s.name)) {
            let links = crate::reflectors::hub_links(cfg, &s.name);
            if links != crate::reflectors::hub_links(&self.cfg, &s.name) {
                if let Some(c) = crate::hub::control(&s.name) {
                    let _ = c.send(crate::hub::HubCmd::SetLinks(links));
                }
            }
        }
        // The EchoLink node kept running: its kept links, if those changed.
        if let Some(s) = cfg.echolink_system().filter(|s| s.enabled && !start.contains(&s.name)) {
            let links = echolink_links(cfg, &s.name);
            if links != echolink_links(&self.cfg, &s.name) {
                if let Some(c) = crate::echolink::control(&s.name) {
                    let _ = c.send(crate::echolink::ElCmd::SetLinks(links));
                }
            }
        }
        self.cfg = cfg.clone();
        let mut touched: Vec<String> = stop.into_iter().chain(start).filter(|k| k != XLX).collect();
        touched.sort();
        touched.dedup();
        Ok(Some(touched))
    }
}

fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// A digest of a secret (so a changed secret file restarts its system, and the secret itself
/// is not kept).
fn digest(r: Result<Vec<u8>, olu_config::ConfigError>) -> String {
    use sha2::{Digest, Sha256};
    match r {
        Ok(b) => Sha256::digest(&b).iter().take(8).map(|x| format!("{x:02x}")).collect(),
        Err(_) => "-".into(),
    }
}

/// What each unit of `cfg` runs with (see [`Unit::fp`]), by unit name.
fn fingerprints(cfg: &Config) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for s in cfg.systems.iter().filter(|s| s.enabled) {
        let mut extra = digest(s.secret.resolve("fingerprint"));
        match &s.mode {
            Mode::Iax2 { calls, registers, peers, accepts, hub, .. } => {
                extra += &format!(" rooms={}", cfg.analog_rooms(&s.name));
                if let Some(h) = hub.as_ref().filter(|h| h.register) {
                    extra += &digest(h.password.resolve("fingerprint"));
                }
                let opt = |r: Result<Option<String>, olu_config::ConfigError>| digest(r.map(|o| o.unwrap_or_default().into_bytes()));
                for c in calls {
                    extra += &opt(c.secret.resolve_optional("fingerprint"));
                }
                for r in registers {
                    extra += &digest(r.secret.resolve("fingerprint"));
                }
                for p in peers {
                    extra += &digest(p.secret.resolve("fingerprint"));
                }
                for a in accepts {
                    extra += &opt(a.secret.resolve_optional("fingerprint"));
                }
            }
            Mode::Weather { .. } => extra += &format!(" gap={}", weather_gap(cfg).as_secs()),
            _ => {}
        }
        // A hub's permanent links and an EchoLink node's kept links are handed to it while it
        // runs (see `update`): not a restart.
        let mut s = s.clone();
        match &mut s.mode {
            Mode::Iax2 { hub: Some(h), .. } => h.links.clear(),
            Mode::Echolink { links, .. } => links.clear(),
            _ => {}
        }
        m.insert(s.name.clone(), format!("{} {extra}", json(&s)));
    }
    for b in &cfg.cross_bridges {
        m.insert(olu_config::cross_system(&b.name), format!("{} {:?} {:?}", json(b), cfg.cross_families(b), crate::cross_ident(cfg, b).map(|i| format!("{i:?}"))));
    }
    if cfg.xlx_callhome.is_some() && cfg.global.data_dir.is_some() {
        m.insert(XLX.into(), json(&cfg.xlx_callhome).to_string());
    }
    m
}

/// The links an EchoLink system keeps, as written in `cfg`.
fn echolink_links(cfg: &Config, name: &str) -> Vec<String> {
    match cfg.systems.iter().find(|s| s.name == name).map(|s| &s.mode) {
        Some(Mode::Echolink { links, .. }) => links.clone(),
        _ => vec![],
    }
}

/// An EchoLink node's voice and control addresses: `listen` (port 5198) and the fixed control
/// port on the same host.
fn echolink_addrs(listen: SocketAddr) -> (SocketAddr, SocketAddr) {
    // Tests only: ephemeral ports in place of the fixed 5198/5199.
    #[cfg(debug_assertions)]
    if std::env::var_os("OLU_TEST_ECHOLINK_PORTS").is_some() {
        return (SocketAddr::new(listen.ip(), 0), SocketAddr::new(listen.ip(), 0));
    }
    (listen, SocketAddr::new(listen.ip(), olu_config::ECHOLINK_CONTROL_PORT))
}

/// Weather calls wait this long after the last DMR traffic.
fn weather_gap(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.systems.iter().filter(|x| x.mode.is_dmr()).map(|x| x.group_hangtime_secs).max().unwrap_or(5)) + Duration::from_secs(1)
}

/// The DMR router's systems: DMR systems, built-ins, and cross bridges with a DMR leg.
fn dmr_specs(cfg: &Config) -> Vec<SystemSpec> {
    let mut v: Vec<SystemSpec> = cfg
        .cross_bridges
        .iter()
        .filter(|b| cfg.cross_families(b).contains(&"dmr"))
        .map(|b| SystemSpec { name: olu_config::cross_system(&b.name), kind: SystemKind::OpenBridge, group_hangtime: Duration::ZERO, unit: false })
        .collect();
    for s in cfg.systems.iter().filter(|s| s.enabled && s.mode.is_dmr()) {
        let (kind, unit) = match &s.mode {
            Mode::Echo { .. } | Mode::Weather { .. } | Mode::Announce { .. } => (SystemKind::Internal, false),
            Mode::Openbridge { .. } => (SystemKind::OpenBridge, s.unit),
            _ => (SystemKind::Hbp, s.unit),
        };
        v.push(SystemSpec { name: s.name.clone(), kind, group_hangtime: Duration::from_secs(s.group_hangtime_secs), unit });
    }
    v
}

/// Start everything described by `cfg`.
pub(crate) async fn start(cfg: Config, status: Shared) -> Result<Engine> {
    cfg.validate()?;
    {
        // A restart: the previous engine's systems and bridges are gone; calls heard stay.
        let mut st = status.write().expect("status lock");
        st.systems.clear();
        st.bridges = serde_json::Value::Null;
        st.pass_bridges.clear();
    }
    let (shutdown, shutdown_rx) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let registry = crate::codec_registry(&cfg);

    // Routers first, empty: units join them as they start.
    fn pass<F: olu_core::BridgeFrame + Send + 'static>(tasks: &mut JoinSet<()>, protocol: &'static str, specs: Vec<PassSpec>, timeout: Duration, status: &Shared, shutdown: &watch::Receiver<bool>) -> PassLeg<F> {
        let (to, rx) = mpsc::channel(QUEUE * 4);
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        tasks.spawn(crate::pass::router_task(protocol, BridgeRouter::new(specs, timeout), rx, ctl_rx, status.clone(), shutdown.clone()));
        PassLeg { to, ctl }
    }
    let (dmr, dmr_rx) = mpsc::channel::<RouterMsg>(QUEUE * 4);
    let (dmr_ctl, dmr_ctl_rx) = mpsc::unbounded_channel();
    let (idle, idle_rx) = mpsc::channel::<announce::IdleQuery>(8);
    let router = Router::new(dmr_specs(&cfg), cfg.bridge_specs(), Instant::now())?;
    tasks.spawn(crate::router_task(router, dmr_rx, idle_rx, dmr_ctl_rx, status.clone(), shutdown_rx.clone()));
    // A station taken out of the sources leaves the map at once.
    status.write().expect("status lock").positions.clear();
    let dprs = if let Some(dprs) = cfg.global.dprs.clone() {
        let passcode = if dprs.sends() { crate::control::blocking_io(|| dprs.read_passcode())? } else { String::new() };
        let (tx, rx) = mpsc::channel(32);
        tasks.spawn(crate::dprs::task(dprs, passcode, rx, status.clone(), shutdown_rx.clone()));
        Some(tx)
    } else {
        None
    };
    let routers = Routers {
        dmr,
        dmr_ctl,
        idle,
        m17: pass(&mut tasks, "m17", cfg.m17_bridge_specs(), Duration::from_secs(1), &status, &shutdown_rx),
        ysf: pass(&mut tasks, "ysf", cfg.ysf_bridge_specs(), Duration::from_millis(1500), &status, &shutdown_rx),
        dprs,
        dstar: pass(&mut tasks, "dstar", cfg.dstar_bridge_specs(), Duration::from_secs(1), &status, &shutdown_rx),
        nxdn: pass(&mut tasks, "nxdn", cfg.nxdn_bridge_specs(), Duration::from_millis(1500), &status, &shutdown_rx),
        p25: pass(&mut tasks, "p25", cfg.p25_bridge_specs(), Duration::from_millis(1500), &status, &shutdown_rx),
        analog: pass(&mut tasks, "analog", cfg.analog_bridge_specs(), Duration::from_millis(600), &status, &shutdown_rx),
    };
    let mut engine = Engine { addrs: HashMap::new(), registry: registry.clone(), shutdown, tasks, units: BTreeMap::new(), routers: routers.clone(), cfg: cfg.clone(), status: status.clone() };
    let ctx = Ctx::new(&cfg, &status, &routers, &registry)?;
    for (k, fp) in fingerprints(&cfg) {
        match ctx.start_unit(&k, &fp).await {
            Ok((u, local)) => {
                if let Some(a) = local {
                    engine.addrs.insert(k.clone(), a);
                }
                engine.units.insert(k, u);
            }
            Err(e) => {
                engine.stop().await;
                return Err(e);
            }
        }
    }
    Ok(engine)
}

/// What starting a unit needs.
struct Ctx<'a> {
    cfg: &'a Config,
    status: &'a Shared,
    routers: &'a Routers,
    registry: &'a olu_codec::Registry,
    handover: Arc<handover::Handover>,
    global_acl: Option<olu_config::ResolvedAcls>,
    ping: Duration,
}

impl<'a> Ctx<'a> {
    fn new(cfg: &'a Config, status: &'a Shared, routers: &'a Routers, registry: &'a olu_codec::Registry) -> Result<Ctx<'a>> {
        Ok(Ctx {
            cfg,
            status,
            routers,
            registry,
            handover: handover::of(status),
            global_acl: cfg.global.acl.as_ref().map(|a| a.resolve("global")).transpose()?,
            ping: Duration::from_secs(cfg.global.ping_time_secs),
        })
    }

    async fn start_unit(&self, name: &str, fp: &str) -> Result<(Unit, Option<SocketAddr>)> {
        let (stop, stop_rx) = watch::channel(false);
        let (task, fams, local) = if name == XLX {
            let (x, dir) = (self.cfg.xlx_callhome.clone().expect("listed"), self.cfg.global.data_dir.clone().expect("listed"));
            (Some(tokio::spawn(crate::xlx::task(x, std::path::PathBuf::from(dir), stop_rx))), vec![], None)
        } else if let Some(b) = self.cfg.cross_bridges.iter().find(|b| olu_config::cross_system(&b.name) == name) {
            let (task, fams) = self.start_cross(b, stop_rx)?;
            (task, fams, None)
        } else {
            let s = self.cfg.systems.iter().find(|s| s.name == name).ok_or_else(|| anyhow!("no system {name}"))?;
            let (task, fam, local) = self.start_system(s, stop_rx).await?;
            (Some(task), vec![fam], local)
        };
        Ok((Unit { stop, task, fams, fp: fp.to_string() }, local))
    }

    fn insert_status(&self, name: &str, mode: &str, local: Option<SocketAddr>, state: &str) {
        self.status.write().expect("status lock").systems.insert(
            name.to_string(),
            SystemStatus { mode: mode.into(), listen: local.map(|a| a.to_string()).unwrap_or_default(), state: state.into(), ..Default::default() },
        );
    }

    fn started(&self, s: &olu_config::System, mode: &str, local: Option<SocketAddr>) {
        match local {
            Some(local) => tracing::info!(system = %s.name, mode, %local, "system started"),
            None => tracing::info!(system = %s.name, mode, "built-in system started"),
        }
    }

    /// A cross bridge's transcoder, joined to the router of each of its modes.
    fn start_cross(&self, b: &olu_config::CrossBridge, stop: watch::Receiver<bool>) -> Result<(Option<JoinHandle<()>>, Vec<Fam>)> {
        let (cfg, r) = (self.cfg, self.routers);
        let sys = olu_config::cross_system(&b.name);
        let names = cfg.cross_families(b);
        let ident = crate::cross_ident(cfg, b).map_err(|e| anyhow!("cross_bridge {}: {e}", b.name))?;
        let mut legs = xcode::Legs::default();
        let mut fams = vec![];
        for f in &names {
            match *f {
                "m17" => legs.m17 = Some((r.m17.join(&sys), r.m17.to.clone())),
                "ysf" => legs.ysf = Some((r.ysf.join(&sys), r.ysf.to.clone())),
                "dstar" => legs.dstar = Some((r.dstar.join(&sys), r.dstar.to.clone())),
                "nxdn" => legs.nxdn = Some((r.nxdn.join(&sys), r.nxdn.to.clone())),
                "p25" => legs.p25 = Some((r.p25.join(&sys), r.p25.to.clone())),
                "analog" => legs.analog = Some((r.analog.join(&sys), r.analog.to.clone())),
                "dmr" => legs.dmr = Some((r.dmr_join(&sys), r.dmr.clone())),
                _ => continue,
            }
            fams.push(match *f {
                "m17" => Fam::M17,
                "ysf" => Fam::Ysf,
                "dstar" => Fam::Dstar,
                "nxdn" => Fam::Nxdn,
                "p25" => Fam::P25,
                "analog" => Fam::Analog,
                _ => Fam::Dmr,
            });
        }
        let modes: Vec<xcode::Family> = names.iter().filter_map(|f| xcode::Family::from_name(f)).collect();
        match xcode::Transcoder::new(modes.clone(), self.registry.clone(), ident) {
            Ok(mut xc) => {
                xc.max_streams = b.max_streams as usize;
                if cfg.global.callsign_lookup {
                    let st = self.status.read().expect("status lock");
                    xc.callsigns = Some(st.callsigns.clone());
                    xc.nxdn_callsigns = Some(st.nxdn_callsigns.clone());
                }
                self.insert_status(&sys, "transcoder", None, "idle");
                tracing::info!(bridge = %b.name, modes = ?modes, "cross bridge started");
                Ok((Some(tokio::spawn(xcode::spawn_thread(b.name.clone(), xc, legs, self.status.clone(), stop))), fams))
            }
            Err(e) => {
                // Unavailable, not fatal: the rest of the configuration runs.
                tracing::error!(bridge = %b.name, error = %e, "cross bridge unavailable");
                self.insert_status(&sys, "transcoder", None, &format!("unavailable: {e}"));
                Ok((None, fams))
            }
        }
    }

    /// One system: its socket (or one handed over by its predecessor), its protocol machine and
    /// its task, joined to its router.
    async fn start_system(&self, s: &olu_config::System, stop: watch::Receiver<bool>) -> Result<(JoinHandle<()>, Fam, Option<SocketAddr>)> {
        let (cfg, status, r) = (self.cfg, self.status, self.routers);
        let bind = || guard::Socket::bind(s, &cfg.global, status);
        let mut link_remote = None;
        if s.mode.is_m17() {
            let (machine, mode) = match &s.mode {
                Mode::M17Reflector { callsign, modules, max_clients } => {
                    let mut rc = olu_m17::reflector::ReflectorConfig::new(olu_m17::Address::parse(callsign)?, modules.chars().collect());
                    rc.max_clients = *max_clients;
                    (m17::M17Machine::Reflector(olu_m17::reflector::Reflector::new(rc)), "m17-reflector")
                }
                Mode::M17Client { reflector, callsign, module, listen_only, reflector_name } => {
                    let mut cc = olu_m17::client::ClientConfig::new(olu_m17::Address::parse(callsign)?, remote::start(&mut link_remote, &s.name, reflector, &s.listen, &stop).await, *module);
                    cc.listen_only = *listen_only;
                    cc.reflector_name = reflector_name.clone();
                    (m17::M17Machine::Client(olu_m17::client::Client::new(cc)), "m17-client")
                }
                _ => unreachable!("an M17 system"),
            };
            let (sock, machine) = match self.handover.take::<(guard::Socket, m17::M17Machine)>(&s.name) {
                Some(carried) => carried,
                None => (bind().await?, machine),
            };
            let local = sock.local_addr()?;
            self.insert_status(&s.name, mode, Some(local), "starting");
            let rx = r.m17.join(&s.name);
            self.started(s, mode, Some(local));
            let dprs = match (&machine, &self.cfg.global.dprs, &r.dprs) {
                (m17::M17Machine::Reflector(_), Some(cfg), Some(out)) => crate::dprs::M17Tap::new(cfg, &s.name, out.clone()),
                _ => None,
            };
            return Ok((tokio::spawn(m17::system_task(s.name.clone(), sock, machine, link_remote, rx, r.m17.to.clone(), status.clone(), dprs, stop)), Fam::M17, Some(local)));
        }
        if s.mode.is_ysf() {
            let (machine, mode) = match &s.mode {
                Mode::YsfReflector { reflector_name, description, reflector_id, poll_name, max_clients } => {
                    let mut rc = olu_ysf::reflector::ReflectorConfig::new(reflector_name);
                    rc.description = description.clone();
                    rc.id = *reflector_id;
                    rc.poll_name = poll_name.clone();
                    rc.max_clients = *max_clients;
                    (ysf::YsfMachine::Reflector(olu_ysf::reflector::Reflector::new(rc)), "ysf-reflector")
                }
                Mode::YsfClient { reflector, callsign, options } => {
                    let mut cc = olu_ysf::client::ClientConfig::new(callsign, remote::start(&mut link_remote, &s.name, reflector, &s.listen, &stop).await);
                    cc.options = options.clone();
                    (ysf::YsfMachine::Client(olu_ysf::client::Client::new(cc)), "ysf-client")
                }
                _ => unreachable!("a YSF system"),
            };
            let sock = bind().await?;
            let local = sock.local_addr()?;
            self.insert_status(&s.name, mode, Some(local), "starting");
            let rx = r.ysf.join(&s.name);
            self.started(s, mode, Some(local));
            let dprs = match (&machine, &self.cfg.global.dprs, &r.dprs) {
                (ysf::YsfMachine::Reflector(_), Some(cfg), Some(out)) => crate::dprs::YsfTap::new(cfg, &s.name, out.clone()),
                _ => None,
            };
            return Ok((tokio::spawn(ysf::system_task(s.name.clone(), sock, machine, link_remote, rx, r.ysf.to.clone(), status.clone(), dprs, stop)), Fam::Ysf, Some(local)));
        }
        if s.mode.is_dstar() {
            let (machine, mode) = match &s.mode {
                Mode::DstarReflector { protocol, callsign, modules, max_clients } => {
                    let mut rc = olu_dstar::reflector::ReflectorConfig::new(callsign, modules.as_bytes());
                    rc.max_clients = *max_clients;
                    rc.proto = crate::dstar_proto(*protocol);
                    (dstar::DstarMachine::Reflector(olu_dstar::reflector::Reflector::new(rc)), match protocol {
                        olu_config::DstarProtocol::Dextra => "dextra-reflector",
                        olu_config::DstarProtocol::Dcs => "dcs-reflector",
                        olu_config::DstarProtocol::Dplus => "dplus-reflector",
                    })
                }
                Mode::DstarClient { .. } => {
                    let (client, remote, mode) = crate::dstar_client(s, &stop).await;
                    link_remote = remote;
                    (dstar::DstarMachine::Client(client), mode)
                }
                _ => unreachable!("a D-STAR system"),
            };
            let (sock, machine) = match self.handover.take::<(guard::Socket, dstar::DstarMachine)>(&s.name) {
                Some(carried) => carried,
                None => (bind().await?, machine),
            };
            let local = sock.local_addr()?;
            self.insert_status(&s.name, mode, Some(local), "starting");
            let rx = r.dstar.join(&s.name);
            self.started(s, mode, Some(local));
            let dprs = match (&machine, &self.cfg.global.dprs, &r.dprs) {
                (dstar::DstarMachine::Reflector(_), Some(cfg), Some(out)) => crate::dprs::Tap::new(cfg, &s.name, out.clone()),
                _ => None,
            };
            return Ok((tokio::spawn(dstar::system_task(s.name.clone(), sock, machine, link_remote, rx, r.dstar.to.clone(), status.clone(), dprs, stop)), Fam::Dstar, Some(local)));
        }
        if s.mode.is_nxdn() {
            let (machine, mode) = match &s.mode {
                Mode::NxdnReflector { tg, max_clients } => {
                    let mut rc = olu_nxdn::reflector::ReflectorConfig::new(*tg);
                    rc.max_clients = *max_clients;
                    (nxdn::NxdnMachine::Reflector(olu_nxdn::reflector::Reflector::new(rc)), "nxdn-reflector")
                }
                Mode::NxdnClient { reflector, callsign, tg } => {
                    let cc = olu_nxdn::client::ClientConfig::new(callsign, remote::start(&mut link_remote, &s.name, reflector, &s.listen, &stop).await, *tg);
                    (nxdn::NxdnMachine::Client(olu_nxdn::client::Client::new(cc)), "nxdn-client")
                }
                _ => unreachable!("an NXDN system"),
            };
            let sock = bind().await?;
            let local = sock.local_addr()?;
            self.insert_status(&s.name, mode, Some(local), "starting");
            let rx = r.nxdn.join(&s.name);
            self.started(s, mode, Some(local));
            let dprs = match (&machine, &self.cfg.global.dprs, &r.dprs) {
                (nxdn::NxdnMachine::Reflector(_), Some(cfg), Some(out)) => {
                    let ids = status.read().expect("status lock").nxdn_callsigns.clone();
                    crate::dprs::NxdnTap::new(cfg, &s.name, ids, out.clone())
                }
                _ => None,
            };
            return Ok((tokio::spawn(nxdn::system_task(s.name.clone(), sock, machine, link_remote, rx, r.nxdn.to.clone(), status.clone(), dprs, stop)), Fam::Nxdn, Some(local)));
        }
        if s.mode.is_p25() {
            let (machine, mode) = match &s.mode {
                Mode::P25Reflector { tg, max_clients } => {
                    let mut rc = olu_p25::reflector::ReflectorConfig::new(*tg);
                    rc.max_clients = *max_clients;
                    (p25::P25Machine::Reflector(olu_p25::reflector::Reflector::new(rc)), "p25-reflector")
                }
                Mode::P25Client { reflector, callsign, tg } => {
                    let cc = olu_p25::client::ClientConfig::new(callsign, remote::start(&mut link_remote, &s.name, reflector, &s.listen, &stop).await, *tg);
                    (p25::P25Machine::Client(olu_p25::client::Client::new(cc)), "p25-client")
                }
                _ => unreachable!("a P25 system"),
            };
            let sock = bind().await?;
            let local = sock.local_addr()?;
            self.insert_status(&s.name, mode, Some(local), "starting");
            let rx = r.p25.join(&s.name);
            self.started(s, mode, Some(local));
            return Ok((tokio::spawn(p25::system_task(s.name.clone(), sock, machine, link_remote, rx, r.p25.to.clone(), status.clone(), stop)), Fam::P25, Some(local)));
        }
        if s.mode.is_usrp() {
            let Mode::Usrp { remote, talkgroup, rx_gain_db, tx_gain_db } = &s.mode else { unreachable!("a USRP system") };
            let mut ec = olu_usrp::EndpointConfig::new(remote::start(&mut link_remote, &s.name, remote, &s.listen, &stop).await);
            ec.talkgroup = *talkgroup;
            ec.rx_gain_db = *rx_gain_db;
            ec.tx_gain_db = *tx_gain_db;
            let sock = bind().await?;
            let local = sock.local_addr()?;
            self.insert_status(&s.name, "usrp", Some(local), "idle");
            let rx = r.analog.join(&s.name);
            self.started(s, "usrp", Some(local));
            return Ok((tokio::spawn(usrp::system_task(s.name.clone(), sock, olu_usrp::Endpoint::new(ec), link_remote, rx, r.analog.to.clone(), status.clone(), stop)), Fam::Analog, Some(local)));
        }
        if s.mode.is_iax2() {
            let (ec, remotes, trunks) = self.iax2_config(s, &stop).await?;
            let hub = match &s.mode {
                Mode::Iax2 { node, hub: Some(h), .. } => Some((crate::hub::Setup { node: node.clone(), deny: h.deny.clone(), verify_ip: h.verify_ip, links: h.links.clone() }, h)),
                _ => None,
            };
            let (sock, ep) = match self.handover.take::<(guard::Socket, olu_iax2::Endpoint)>(&s.name) {
                Some(carried) => carried,
                None => (bind().await?, olu_iax2::Endpoint::new(ec, Instant::now())),
            };
            let local = sock.local_addr()?;
            self.insert_status(&s.name, "iax2", Some(local), "idle");
            let rx = r.analog.join(&s.name);
            if let Some((setup, h)) = &hub {
                if h.register {
                    let pw = String::from_utf8(h.password.resolve(&format!("system {} hub password", s.name))?).context("the hub password is not UTF-8")?;
                    tokio::spawn(crate::aslreg::task(s.name.clone(), setup.node.clone(), pw, local.port(), stop.clone()));
                    // A registered node also reports to the stats server (the network's list of
                    // active nodes and their links).
                    tokio::spawn(crate::aslstats::task(s.name.clone(), setup.node.clone(), status.clone(), stop.clone()));
                }
            }
            self.started(s, "iax2", Some(local));
            let setup = hub.map(|(setup, _)| setup);
            let page = (!trunks.is_empty()).then(|| {
                let (tx, rx) = mpsc::channel(16);
                let pages = crate::pages::of(status);
                let id = pages.register(&s.name, tx);
                iax2::PageSetup { trunks, rx, pages, id }
            });
            return Ok((tokio::spawn(iax2::system_task(s.name.clone(), sock, ep, remotes, rx, r.analog.to.clone(), cfg.analog_rooms(&s.name), setup, page, status.clone(), stop)), Fam::Analog, Some(local)));
        }
        if s.mode.is_echolink() {
            return self.start_echolink(s, stop).await;
        }
        if s.mode.is_echolink() {
            return self.start_echolink(s, stop).await;
        }
        if !s.mode.is_dmr() {
            return Err(anyhow!("system {}: unknown mode", s.name));
        }
        // Built-in systems: no socket; many streams at once, on the slots their rules name.
        match &s.mode {
            Mode::Echo { delay_ms, max_secs } => {
                self.insert_status(&s.name, "echo", None, "starting");
                let rx = r.dmr_join(&s.name);
                let p = echo::Parrot::new(Duration::from_millis(*delay_ms), Duration::from_secs(*max_secs));
                self.started(s, "echo", None);
                return Ok((tokio::spawn(echo::task(s.name.clone(), p, rx, r.dmr.clone(), status.clone(), stop)), Fam::Dmr, None));
            }
            Mode::Weather { radio_id, areas, tts, tts_sample_rate, poll_secs, min_severity, repeat_mins, tone, on_request, announce_on_start, api, .. } => {
                self.insert_status(&s.name, "weather", None, "starting");
                let rx = r.dmr_join(&s.name);
                let engine = weather::Engine::new(areas.clone(), min_severity, *repeat_mins, *tone, *on_request, *announce_on_start);
                let set = weather::Settings { radio_id: *radio_id, tts: tts.clone(), tts_sample_rate: *tts_sample_rate, poll: Duration::from_secs(*poll_secs), api: api.clone(), gap: weather_gap(cfg) };
                self.started(s, "weather", None);
                return Ok((tokio::spawn(weather::task(s.name.clone(), engine, set, self.registry.clone(), crate::pages::of(status), rx, r.dmr.clone(), status.clone(), stop)), Fam::Dmr, None));
            }
            Mode::Announce { radio_id, tts, tts_sample_rate, tone } => {
                self.insert_status(&s.name, "announce", None, "starting");
                let rx = r.dmr_join(&s.name);
                let store = status.read().expect("status lock").announce.clone();
                if let Some(dir) = cfg.global.data_dir.as_deref() {
                    store.open(std::path::Path::new(dir));
                }
                let set = announce::Settings { speaker: announce::Speaker { system: s.name.clone(), tts: tts.clone(), rate: *tts_sample_rate, tone: *tone }, radio_id: *radio_id };
                self.started(s, "announce", None);
                return Ok((tokio::spawn(announce::task(s.name.clone(), set, store, self.registry.clone(), rx, r.dmr.clone(), r.idle.clone(), status.clone(), stop)), Fam::Dmr, None));
            }
            _ => {}
        }
        let sys_acl = s.acl.as_ref().map(|a| a.resolve(&format!("system {}", s.name))).transpose()?;
        let ipsc = matches!(s.mode, Mode::IpscPeer { .. } | Mode::IpscMaster { .. });
        // IPSC keys are optional and hex; they are read below.
        let pass = if ipsc { Vec::new() } else { s.secret.resolve(&format!("system {}", s.name))? };
        let acls = crate::acl_sets(&[self.global_acl.as_ref(), sys_acl.as_ref()]);
        let (machine, mode) = match &s.mode {
            Mode::Master { repeat, max_peers } => {
                let reg_acls = [self.global_acl.as_ref(), sys_acl.as_ref()].iter().flatten().map(|a| a.registration.clone()).collect();
                let m = Master::new(MasterConfig { passphrase: pass, max_peers: *max_peers, repeat: *repeat, reg_acls, acls, ping_time: self.ping, max_missed: cfg.global.max_missed });
                (Machine::Master(m), "master")
            }
            Mode::Peer { master, radio_id, loose, options, info } => {
                let p = PeerClient::new(PeerClientConfig {
                    radio_id: *radio_id,
                    master: remote::start(&mut link_remote, &s.name, master, &s.listen, &stop).await,
                    passphrase: pass,
                    config: PeerConfig {
                        callsign: info.callsign.clone(),
                        rx_freq: info.rx_freq.clone(),
                        tx_freq: info.tx_freq.clone(),
                        tx_power: info.tx_power.clone(),
                        color_code: info.color_code.clone(),
                        latitude: info.latitude.clone(),
                        longitude: info.longitude.clone(),
                        height: info.height.clone(),
                        location: info.location.clone(),
                        description: info.description.clone(),
                        slots: info.slots.clone(),
                        url: info.url.clone(),
                        software_id: info.software_id.clone(),
                        package_id: info.package_id.clone(),
                    },
                    options: options.clone(),
                    loose: *loose,
                    max_missed: cfg.global.max_missed,
                    acls,
                });
                (Machine::Peer(p), "peer")
            }
            Mode::Openbridge { network_id, target, both_slots } => {
                let o = OpenBridge::new(OpenBridgeConfig { network_id: *network_id, passphrase: pass, target: remote::start(&mut link_remote, &s.name, target, &s.listen, &stop).await, both_slots: *both_slots, acls });
                (Machine::OpenBridge(o), "openbridge")
            }
            Mode::IpscPeer { master, peer_id, slots, keepalive_secs, max_missed } => {
                let auth = crate::ipsc_key(s)?;
                let local = ipsc_local(*peer_id, slots, &auth, false);
                let p = IpscPeer::new(IpscPeerConfig {
                    local,
                    auth,
                    master: remote::start(&mut link_remote, &s.name, master, &s.listen, &stop).await,
                    keepalive: Duration::from_secs(*keepalive_secs),
                    max_missed: *max_missed,
                    acls,
                });
                (Machine::IpscPeer(p), "ipsc-peer")
            }
            Mode::IpscMaster { peer_id, slots, keepalive_secs, max_missed, max_peers, allowed_peers } => {
                let auth = crate::ipsc_key(s)?;
                let local = ipsc_local(*peer_id, slots, &auth, true);
                let m = IpscMaster::new(IpscMasterConfig {
                    local,
                    auth,
                    max_peers: *max_peers,
                    allowed: allowed_peers.clone(),
                    timeout: Duration::from_secs(*keepalive_secs * u64::from(*max_missed)),
                    acls,
                });
                (Machine::IpscMaster(m), "ipsc-master")
            }
            _ => unreachable!("every other mode is handled above"),
        };
        let (sock, machine) = match self.handover.take::<(guard::Socket, Master)>(&s.name) {
            Some((sock, mut previous)) => {
                if matches!(&machine, Machine::Master(next) if previous.same_passphrase(next)) {
                    (sock, Machine::Master(previous))
                } else {
                    for output in previous.shutdown() {
                        if let Output::Send(addr, packet) = output {
                            let _ = sock.send_to(&packet, addr).await;
                        }
                    }
                    (sock, machine)
                }
            }
            None => (bind().await?, machine),
        };
        let local = sock.local_addr()?;
        self.insert_status(&s.name, mode, Some(local), "starting");
        crate::refresh(status, &s.name, &machine);
        let rx = r.dmr_join(&s.name);
        self.started(s, mode, Some(local));
        // IPSC machines keep their own keepalive timers; ticking often ends quiet calls promptly.
        let tick = if ipsc { Duration::from_millis(500) } else { self.ping };
        let dprs = match (&machine, &self.cfg.global.dprs, &r.dprs) {
            (Machine::Master(_), Some(cfg), Some(out)) => {
                let callsigns = status.read().expect("status lock").callsigns.clone();
                crate::dprs::DmrTap::new(cfg, &s.name, callsigns, out.clone())
            }
            _ => None,
        };
        Ok((tokio::spawn(crate::system_task(s.name.clone(), sock, machine, link_remote, rx, r.dmr.clone(), status.clone(), tick, dprs, self.cfg.global.status_checkers.clone(), stop)), Fam::Dmr, Some(local)))
    }

    /// The EchoLink node: its two sockets (or those handed over by its predecessor), its directory
    /// task and its system task.
    async fn start_echolink(&self, s: &olu_config::System, stop: watch::Receiver<bool>) -> Result<(JoinHandle<()>, Fam, Option<SocketAddr>)> {
        let (cfg, status, r) = (self.cfg, self.status, self.routers);
        let Mode::Echolink { callsign, sysop_name, location, email, max_stations, allow, deny, links, welcome, servers, rtcp_timeout } = &s.mode else { unreachable!("an EchoLink system") };
        let password = String::from_utf8(s.secret.resolve(&format!("system {} password", s.name))?).context("the EchoLink password is not UTF-8")?;
        let (voice, ctrl, conf) = match self.handover.take::<(guard::Socket, guard::Socket, echolink::Conference)>(&s.name) {
            Some(carried) => carried,
            None => {
                let listen: SocketAddr = s.listen.parse().with_context(|| format!("system {}: listen", s.name))?;
                let (va, ca) = echolink_addrs(listen);
                let voice = guard::Socket::bind_at(s, &cfg.global, status, &va.to_string()).await?;
                let ctrl = guard::Socket::bind_at(s, &cfg.global, status, &ca.to_string()).await?;
                let setup = echolink::ElSetup {
                    callsign: callsign.clone(),
                    sysop_name: sysop_name.clone(),
                    max_stations: *max_stations,
                    allow: allow.clone(),
                    deny: deny.clone(),
                    links: links.clone(),
                    welcome: welcome.clone(),
                    rtcp_timeout: *rtcp_timeout,
                };
                let st = status.clone();
                let busy = Box::new(move |node: u32| echolink::linked_through_hub(&st, node));
                (voice, ctrl, echolink::Conference::new(setup, eldir::SharedDir::default(), busy))
            }
        };
        let local = voice.local_addr()?;
        self.insert_status(&s.name, "echolink", Some(local), "starting");
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();
        let (state_tx, state_rx) = watch::channel(eldir::DirState::default());
        let set = eldir::DirSettings { callsign: callsign.clone(), password, location: location.clone(), email: email.clone(), servers: servers.clone(), version: eldir::login_version(callsign).into() };
        tokio::spawn(eldir::task(s.name.clone(), set, conf.dir(), refresh_rx, state_tx, stop.clone()));
        let rx = r.analog.join(&s.name);
        self.started(s, "echolink", Some(local));
        Ok((tokio::spawn(echolink::system_task(s.name.clone(), voice, ctrl, conf, state_rx, refresh_tx, rx, r.analog.to.clone(), status.clone(), stop)), Fam::Analog, Some(local)))
    }

    /// An IAX2 system's endpoint settings, and the remote addresses it keeps resolved.
    #[allow(clippy::type_complexity)] // the endpoint, the names to resolve, and the trunks
    async fn iax2_config(&self, s: &olu_config::System, stop: &watch::Receiver<bool>) -> Result<(olu_iax2::EndpointConfig, Vec<(iax2::RemoteUse, remote::Remote)>, Vec<(String, olu_iax2::Dial)>)> {
        let Mode::Iax2 { profile, node, caller_name, calls, accepts, registers, peers, trunks, require_calltoken, jitter_ms, codecs, .. } = &s.mode else { unreachable!("an IAX2 system") };
        let profile = match profile {
            olu_config::Iax2Profile::Plain => olu_iax2::Profile::Plain,
            olu_config::Iax2Profile::Allstar => olu_iax2::Profile::Allstar,
        };
        let mut ec = olu_iax2::EndpointConfig::new(profile, node);
        if let Some(n) = caller_name {
            ec.caller_name = n.clone();
        }
        ec.require_calltoken = *require_calltoken;
        ec.jitter = Duration::from_millis(u64::from(*jitter_ms));
        ec.formats = codecs.iter().filter_map(|c| olu_iax2::format_by_name(c)).collect();
        let with_port = |to: &str| if to.contains(':') { to.to_string() } else { format!("{to}:4569") };
        let mut remotes = Vec::new();
        for (i, c) in calls.iter().enumerate() {
            let peer = match &c.peer {
                Some(p) => olu_iax2::Target::Registered(p.clone()),
                None => {
                    let (a, rx) = remote::watch(&s.name, &with_port(&c.to), s.listen.starts_with('['), stop.clone()).await;
                    remotes.push((iax2::RemoteUse::Dial(i), rx));
                    olu_iax2::Target::Addr(a.unwrap_or(remote::UNRESOLVED))
                }
            };
            ec.dial.push(olu_iax2::Dial {
                peer,
                user: c.user.clone(),
                secret: c.secret.resolve_optional(&format!("system {} call to {}", s.name, c.exten))?,
                exten: c.exten.clone(),
                context: c.context.clone(),
                caller: c.node.clone(),
            });
        }
        for (i, r) in registers.iter().enumerate() {
            let secret = r.secret.resolve(&format!("system {} register as {}", s.name, r.user))?;
            let (a, rx) = remote::watch(&s.name, &with_port(&r.to), s.listen.starts_with('['), stop.clone()).await;
            remotes.push((iax2::RemoteUse::Register(i), rx));
            ec.register.push(olu_iax2::Register { server: a.unwrap_or(remote::UNRESOLVED), user: r.user.clone(), secret: String::from_utf8(secret).context("register secret is not UTF-8")?, refresh: r.refresh });
        }
        for p in peers {
            let secret = p.secret.resolve(&format!("system {} peer {}", s.name, p.user))?;
            ec.peers.push(olu_iax2::Peer { user: p.user.clone(), secret: String::from_utf8(secret).context("peer secret is not UTF-8")? });
        }
        for a in accepts {
            ec.accept.push(olu_iax2::Accept { user: a.user.clone(), secret: a.secret.resolve_optional(&format!("system {} accept {}", s.name, a.exten))?, exten: a.exten.clone(), from: a.from.clone() });
        }
        if let Mode::Iax2 { hub: Some(h), .. } = &s.mode {
            // A hub answers any node for its own number (allow narrows it), each one checked
            // before it is answered.
            let from = if h.allow.is_empty() { vec!["*".to_string()] } else { h.allow.clone() };
            // First, so an explicit accept for the same number cannot narrow it.
            ec.accept.insert(0, olu_iax2::Accept { user: "radio".into(), secret: None, exten: node.clone(), from });
            ec.verify_callers = true;
        }
        let mut placed = vec![];
        for (i, t) in trunks.iter().enumerate() {
            let (a, rx) = remote::watch(&s.name, &with_port(&t.to), s.listen.starts_with('['), stop.clone()).await;
            remotes.push((iax2::RemoteUse::Trunk(i), rx));
            let secret = t.secret.resolve_optional(&format!("system {} trunk {}", s.name, t.name))?;
            placed.push((t.name.clone(), olu_iax2::Dial { peer: olu_iax2::Target::Addr(a.unwrap_or(remote::UNRESOLVED)), user: t.user.clone(), secret, exten: String::new(), context: t.context.clone(), caller: None }));
        }
        Ok((ec, remotes, placed))
    }
}

/// This end of an IPSC link: its peer ID, the slots it links ("1", "2" or "both").
fn ipsc_local(peer_id: u32, slots: &str, auth: &Auth, master: bool) -> Local {
    Local { peer_id, ts1: slots != "2", ts2: slots != "1", auth: !auth.is_none(), master }
}
