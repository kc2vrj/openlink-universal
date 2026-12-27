//! The running daemon's control plane: its configuration, the engine (every system, router and
//! bridge), users and the audit log.
//!
//! Applying a configuration: it is parsed and validated, secrets are resolved and codec needs
//! checked; the file is backed up and replaced atomically. Then the running engine takes it (see
//! `engine`): only the systems and cross bridges whose settings changed (or a secret file they
//! read) stop and start, and the routers take the new bridges and rules; everything else runs
//! on, calls in progress included. A change to `[global]` or `[codecs]` instead stops and starts
//! the whole engine; systems whose own settings did not change then hand their sockets and
//! links to their successors (see `handover`). If starting fails (a port in use, a secret
//! missing), the whole engine is started with the new configuration, and if that fails too, the
//! previous file is put back and the previous engine started again. Changes to `[api]` need a
//! process restart; they are saved and reported as `restart_required`.

use crate::audit::Audit;
use crate::auth::Auth;
use crate::status::Shared;
use anyhow::{anyhow, Context, Result};
use olu_config::Config;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// Run blocking file work from async code without stalling the other tasks on this worker
/// (they move to other workers meanwhile). Inline on a single-threaded runtime or none.
pub(crate) fn blocking_io<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Write a file so that readers see the old or the new contents, never a mix: a temporary file
/// in the same directory, synced, then renamed over the target. `private` makes it mode 0600;
/// otherwise an existing file's mode is kept.
pub fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or_else(|| anyhow!("{}: not a file path", path.display()))?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp-{}-{}", std::process::id(), rand::random::<u32>()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = if private { 0o600 } else { std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644) };
        opts.mode(mode);
    }
    let r = (|| -> Result<()> {
        let mut f = opts.open(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// UTC "YYYYMMDDTHHMMSSmmmZ" for backup names.
pub fn stamp(unix_ms: u128) -> String {
    let secs = (unix_ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970-01-01 (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}{:03}Z", rem / 3600, rem / 60 % 60, rem % 60, unix_ms % 1000)
}

/// What a configuration would change, and what it needs.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// "system X added", "bridge Y changed", ...
    pub changes: Vec<String>,
    /// Settings that are saved but take effect only after restarting olud.
    pub restart_required: Vec<String>,
    /// Not fatal: e.g. a cross bridge whose codecs are not available.
    pub warnings: Vec<String>,
    pub applied: bool,
    /// Applied to the running engine: only `restarted` stopped or started, everything else ran
    /// on (otherwise everything restarted, as `[global]` or `[codecs]` changed).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    /// With `live`: the systems and cross bridges (`xc:NAME`) started, stopped or restarted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restarted: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}


#[derive(Debug, Clone, Serialize)]
pub struct Backup {
    pub name: String,
    pub bytes: u64,
    pub modified_unix: u64,
}

pub use crate::engine::Engine;

pub struct Current {
    pub cfg: Config,
    pub text: String,
    pub registry: olu_codec::Registry,
    pub addrs: HashMap<String, SocketAddr>,
    pub applied_unix_ms: u128,
    pub restart_required: Vec<String>,
}

pub struct Daemon {
    pub status: Shared,
    pub path: Option<PathBuf>,
    pub auth: Auth,
    pub audit: Audit,
    pub started: Instant,
    /// `[api]` as the process started with (changes need a restart).
    pub api_at_start: olu_config::Api,
    pub cur: RwLock<Current>,
    engine: tokio::sync::Mutex<Option<Engine>>,
    /// Set by `stop`: no apply starts an engine after that.
    exiting: std::sync::atomic::AtomicBool,
    pub host: crate::host::Sampler,
}

fn json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// Named items of each kind, for describing a change.
fn items(c: &Config) -> BTreeMap<String, serde_json::Value> {
    let mut m = BTreeMap::new();
    for s in &c.systems {
        m.insert(format!("system {}", s.name), json(s));
    }
    for b in &c.bridges {
        m.insert(format!("bridge {}", b.name), json(b));
    }
    for (kind, v) in [("m17_bridge", &c.m17_bridges), ("ysf_bridge", &c.ysf_bridges), ("dstar_bridge", &c.dstar_bridges), ("nxdn_bridge", &c.nxdn_bridges), ("p25_bridge", &c.p25_bridges), ("analog_bridge", &c.analog_bridges)] {
        for b in v {
            m.insert(format!("{kind} {}", b.name), json(b));
        }
    }
    for b in &c.cross_bridges {
        m.insert(format!("cross_bridge {}", b.name), json(b));
    }
    m.insert("[global]".into(), json(&c.global));
    m.insert("[codecs]".into(), json(&c.codecs));
    m.insert("[mcp]".into(), json(&c.mcp));
    m
}

pub fn describe_changes(old: &Config, new: &Config) -> Vec<String> {
    let (a, b) = (items(old), items(new));
    let mut out = Vec::new();
    for (k, v) in &b {
        match a.get(k) {
            None => out.push(format!("{k} added")),
            Some(o) if o != v => out.push(format!("{k} changed")),
            _ => {}
        }
    }
    for k in a.keys().filter(|k| !b.contains_key(*k)) {
        out.push(format!("{k} removed"));
    }
    out
}

fn api_restart_fields(at_start: &olu_config::Api, new: &olu_config::Api) -> Vec<String> {
    let (a, b) = (json(at_start), json(new));
    let keys: std::collections::BTreeSet<String> = a.as_object().into_iter().chain(b.as_object()).flat_map(|o| o.keys().cloned()).collect();
    keys.into_iter().filter(|k| a.get(k) != b.get(k)).map(|k| format!("api.{k}")).collect()
}

impl Daemon {
    pub fn new(cfg: Config, text: String, path: Option<PathBuf>, status: Shared) -> Result<Arc<Daemon>> {
        let auth = match &cfg.api.users_file {
            Some(p) => Auth::load(Path::new(p), cfg.api.session_hours)?,
            None => Auth::open(),
        };
        let bus = status.read().expect("status lock").bus.clone();
        let audit = Audit::new(cfg.api.audit_file.as_ref().map(PathBuf::from), bus);
        let api_at_start = cfg.api.clone();
        let registry = olu_codec::Registry::new();
        Ok(Arc::new(Daemon {
            status,
            path,
            auth,
            audit,
            started: Instant::now(),
            api_at_start,
            cur: RwLock::new(Current { cfg, text, registry, addrs: HashMap::new(), applied_unix_ms: crate::status::now_ms(), restart_required: vec![] }),
            engine: tokio::sync::Mutex::new(None),
            exiting: std::sync::atomic::AtomicBool::new(false),
            host: crate::host::Sampler::default(),
        }))
    }

    /// Start the engine with the current configuration.
    pub async fn start_engine(&self) -> Result<()> {
        let mut engine = self.engine.lock().await;
        let cfg = self.cur.read().expect("config").cfg.clone();
        let e = crate::start_engine(cfg, self.status.clone()).await?;
        {
            let mut c = self.cur.write().expect("config");
            c.registry = e.registry.clone();
            c.addrs = e.addrs.clone();
        }
        *engine = Some(e);
        Ok(())
    }

    /// Stop for good (olud is exiting).
    pub async fn stop(&self) {
        crate::handover::of(&self.status).set_exiting();
        let mut engine = self.engine.lock().await;
        self.exiting.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(e) = engine.take() {
            e.stop().await;
        }
    }

    /// Parse and check a configuration without applying it.
    pub fn check(&self, text: &str) -> std::result::Result<(Config, Report), String> {
        let cfg = Config::from_toml(text).map_err(|e| e.to_string())?;
        cfg.validate().map_err(|e| e.to_string())?;
        for s in cfg.systems.iter().filter(|s| s.enabled && s.mode.is_dmr() && !s.mode.is_builtin()) {
            crate::dmr_secret_ok(s).map_err(|e| e.to_string())?;
        }
        let mut r = Report { restart_required: api_restart_fields(&self.api_at_start, &cfg.api), ..Default::default() };
        r.changes = describe_changes(&self.cur.read().expect("config").cfg, &cfg);
        let reg = crate::codec_registry(&cfg);
        for b in &cfg.cross_bridges {
            if let Err(e) = crate::cross_bridge_ready(&cfg, &reg, b) {
                r.warnings.push(format!("cross_bridge {}: unavailable: {e}", b.name));
            }
        }
        Ok((cfg, r))
    }

    fn backup_dir(&self) -> Option<PathBuf> {
        let p = self.path.as_ref()?;
        Some(p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).join("backups"))
    }

    fn stem(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "config".into())
    }

    /// Copy the file as it is on disk now into the backup directory; keep the newest `keep`.
    fn backup_current(&self, old: &[u8], keep: usize) -> Result<Option<String>> {
        let Some(dir) = self.backup_dir() else { return Ok(None) };
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let stem = self.stem();
        let mut time = crate::status::now_ms();
        let name = loop {
            let name = format!("{stem}-{}.toml", stamp(time));
            if !dir.join(&name).try_exists()? {
                break name;
            }
            time += 1;
        };
        write_atomic(&dir.join(&name), old, true)?;
        let mut all = self.backups();
        if all.len() > keep {
            all.sort_by(|a, b| b.name.cmp(&a.name));
            for b in &all[keep..] {
                let _ = std::fs::remove_file(dir.join(&b.name));
            }
        }
        Ok(Some(name))
    }

    /// Backups, newest first.
    pub fn backups(&self) -> Vec<Backup> {
        let Some(dir) = self.backup_dir() else { return vec![] };
        let prefix = format!("{}-", self.stem());
        let mut v: Vec<Backup> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let m = e.metadata().ok()?;
                (name.starts_with(&prefix) && name.ends_with(".toml")).then(|| Backup { name, bytes: m.len(), modified_unix: m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()) })
            })
            .collect();
        v.sort_by(|a, b| b.name.cmp(&a.name));
        v
    }

    pub fn backup_text(&self, name: &str) -> Result<String> {
        if name.contains('/') || name.contains('\\') || name.starts_with('.') || !self.backups().iter().any(|b| b.name == name) {
            return Err(anyhow!("no backup {name}"));
        }
        let dir = self.backup_dir().ok_or_else(|| anyhow!("no configuration file"))?;
        Ok(std::fs::read_to_string(dir.join(name))?)
    }

    /// Apply a configuration (see the module documentation). `write`: also save it to the file.
    /// The work runs in its own task: a caller that goes away (a dropped HTTP request) cannot
    /// stop it between stopping the engine and starting the new one or rolling back.
    pub async fn apply(self: &Arc<Self>, text: &str, write: bool) -> std::result::Result<Report, String> {
        let (d, text) = (self.clone(), text.to_string());
        tokio::spawn(async move {
            let mut engine = d.engine.lock().await;
            d.apply_now(&mut engine, &text, write).await
        }).await.unwrap_or_else(|e| Err(format!("applying failed: {e}")))
    }

    async fn apply_now(&self, engine: &mut Option<Engine>, text: &str, write: bool) -> std::result::Result<Report, String> {
        if self.exiting.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("olud is stopping".into());
        }
        let (cfg, mut report) = self.check(text)?;
        let old_disk = if let Some(path) = self.path.as_ref().filter(|_| write) {
            let old = blocking_io(|| std::fs::read(path)).map_err(|e| format!("reading current configuration: {e}"))?;
            let keep = cfg.api.backups.max(1);
            report.backup = blocking_io(|| self.backup_current(&old, keep)).map_err(|e| format!("backing up: {e:#}"))?;
            blocking_io(|| write_atomic(path, text.as_bytes(), false)).map_err(|e| format!("writing: {e:#}"))?;
            Some((path, old))
        } else {
            None
        };
        if let Some(e) = engine.as_mut() {
            match e.update(&cfg).await {
                Ok(Some(restarted)) => {
                    tracing::info!(restarted = ?restarted, "configuration applied; nothing else restarted");
                    let mut c = self.cur.write().expect("config");
                    c.addrs = e.addrs.clone();
                    c.cfg = cfg;
                    c.text = text.to_string();
                    c.applied_unix_ms = crate::status::now_ms();
                    c.restart_required = report.restart_required.clone();
                    drop(c);
                    report.applied = true;
                    report.live = true;
                    report.restarted = restarted;
                    self.status.read().expect("status lock").bus.emit("config", serde_json::json!({ "changes": report.changes, "restart_required": report.restart_required }));
                    return Ok(report);
                }
                Ok(None) => tracing::info!("global or codec settings changed: restarting everything"),
                Err(e) => tracing::warn!(error = %e, "applying to the running systems failed: restarting everything"),
            }
        }
        let handover = crate::handover::of(&self.status);
        handover.plan(&self.cur.read().expect("config").cfg, &cfg);
        if let Some(e) = engine.take() {
            e.stop().await;
        }
        let started = crate::start_engine(cfg.clone(), self.status.clone()).await;
        handover.finish();
        match started {
            Ok(e) => {
                let mut c = self.cur.write().expect("config");
                c.registry = e.registry.clone();
                c.addrs = e.addrs.clone();
                c.cfg = cfg;
                c.text = text.to_string();
                c.applied_unix_ms = crate::status::now_ms();
                c.restart_required = report.restart_required.clone();
                *engine = Some(e);
                report.applied = true;
                drop(c);
                self.status.read().expect("status lock").bus.emit("config", serde_json::json!({ "changes": report.changes, "restart_required": report.restart_required }));
                Ok(report)
            }
            Err(err) => {
                let mut restored = true;
                if let Some((path, old)) = old_disk {
                    if let Err(e) = blocking_io(|| write_atomic(path, &old, false)) {
                        tracing::error!(error = %e, "restoring the previous configuration file failed");
                        restored = false;
                    }
                }
                let prev = self.cur.read().expect("config").cfg.clone();
                match crate::start_engine(prev, self.status.clone()).await {
                    Ok(e) => {
                        let mut current = self.cur.write().expect("config");
                        current.addrs = e.addrs.clone();
                        current.registry = e.registry.clone();
                        *engine = Some(e);
                    }
                    Err(e2) => {
                        tracing::error!(error = %e2, "restarting the previous configuration failed: nothing is running");
                        restored = false;
                    }
                }
                let recovery = if restored { "previous configuration restored" } else { "recovery incomplete; check server logs" };
                Err(format!("not applied, {recovery}: {err:#}"))
            }
        }
    }

    /// Re-read the configuration file and apply it.
    pub async fn reload(self: &Arc<Self>) -> std::result::Result<Report, String> {
        let d = self.clone();
        tokio::spawn(async move {
            let mut engine = d.engine.lock().await;
            let path = d.path.as_ref().ok_or("no configuration file")?;
            let text = blocking_io(|| std::fs::read_to_string(path)).map_err(|e| format!("reading {}: {e}", path.display()))?;
            d.apply_now(&mut engine, &text, false).await
        }).await.unwrap_or_else(|e| Err(format!("reloading failed: {e}")))
    }

    /// Change the configuration text with `toml_edit` (comments and layout kept) and apply it.
    pub async fn edit(self: &Arc<Self>, f: impl FnOnce(&mut toml_edit::DocumentMut) -> std::result::Result<(), String> + Send + 'static) -> std::result::Result<Report, String> {
        let d = self.clone();
        // Asked for with an MCP token: held to what is marked editable.
        let limited = crate::api::mcp::limited();
        tokio::spawn(async move {
            let mut engine = d.engine.lock().await;
            let text = d.cur.read().expect("config").text.clone();
            let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("current configuration: {e}"))?;
            f(&mut doc)?;
            if limited {
                let old = d.cur.read().expect("config").cfg.clone();
                crate::api::mcp::permit(&old, &mut doc)?;
            } else {
                crate::api::mcp::tidy(&mut doc);
            }
            d.apply_now(&mut engine, &doc.to_string(), true).await
        }).await.unwrap_or_else(|e| Err(format!("editing failed: {e}")))
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        assert_eq!(stamp(0), "19700101T000000000Z");
        // 2026-12-09 13:00:05.959 UTC
        assert_eq!(stamp(1_796_821_205_959), "20261209T130005959Z");
        assert_eq!(stamp(951_782_400_000), "20000229T000000000Z");
    }

    #[tokio::test]
    async fn overlapping_edits_use_the_latest_configuration() {
        let dir = std::env::temp_dir().join(format!("olu-overlapping-edits-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("olu.toml");
        let text = "version = 1\n[api]\nenabled = false\n".to_string();
        std::fs::write(&path, &text).unwrap();
        let cfg = Config::from_toml(&text).unwrap();
        let daemon = Daemon::new(cfg, text, Some(path.clone()), Default::default()).unwrap();
        let (first, second) = tokio::join!(
            daemon.edit(|doc| {
                doc["api"]["public_dashboard"] = toml_edit::value(true);
                Ok(())
            }),
            daemon.edit(|doc| {
                doc["api"]["metrics_public"] = toml_edit::value(true);
                Ok(())
            }),
        );
        first.unwrap();
        second.unwrap();
        let saved = Config::from_toml(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(saved.api.public_dashboard && saved.api.metrics_public);
        assert_eq!(daemon.backups().len(), 2);
        daemon.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn atomic_write_keeps_mode() {
        let d = std::env::temp_dir().join(format!("olu-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("x.toml");
        write_atomic(&p, b"a", false).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
            write_atomic(&p, b"b", false).unwrap();
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"b");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temporary files left");
    }
}
