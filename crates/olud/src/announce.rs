//! Built-in announcements: text read aloud into DMR bridges, now or on a schedule.
//!
//! The announcements are kept in `data_dir/announcements.json` and edited through the API (no
//! configuration change, no restart). A `mode = "announce"` system speaks them: text to speech,
//! an optional attention tone, AMBE+2, then one DMR call into each chosen bridge at once, after
//! the bridges have been quiet for a moment. Times are the host's local time.

use crate::bump;
use crate::status::Shared;
use crate::weather::{attention_tone, dmr_call, speak, speakable};
use crate::RouterMsg;
use olu_codec::{Profile, Registry};
use olu_dmr::hbp::Dmrd;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch, Notify};

/// Longest text read (characters): about a minute and a half of speech.
pub const MAX_TEXT: usize = 1200;
/// Most announcements kept.
pub const MAX_ITEMS: usize = 100;
/// The bridges must have been quiet this long before an announcement starts.
const QUIET: Duration = Duration::from_secs(3);
/// An announcement waits at most this long for its bridges to be quiet, then plays to the
/// members that are free.
const MAX_WAIT: Duration = Duration::from_secs(120);
/// Shortest repeat interval, minutes.
pub const MIN_EVERY: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Schedule {
    /// Only when someone presses Play.
    Manual,
    /// Once, at a local date and time "YYYY-MM-DDTHH:MM"; then the announcement turns itself
    /// off.
    Once { at: String },
    /// Every chosen day (0 = Sunday … 6 = Saturday) at "HH:MM".
    Daily { time: String, days: Vec<u8> },
    /// Every `every_mins` from `from` to `to` ("HH:MM", inclusive) on the chosen days.
    Interval { every_mins: u32, from: String, to: String, days: Vec<u8> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Announcement {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub text: String,
    /// DMR bridges (`[[bridge]]` names) it is read into.
    pub bridges: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub schedule: Schedule,
    /// When it last played (Unix ms), and how it went.
    #[serde(default)]
    pub last_run_ms: Option<i64>,
    #[serde(default)]
    pub last_result: Option<String>,
    /// Next scheduled time (Unix ms); worked out, not stored.
    #[serde(default, skip_deserializing)]
    pub next_ms: Option<i64>,
}

fn yes() -> bool {
    true
}

fn hhmm(s: &str) -> Option<(i32, i32)> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m) && s.trim().len() == 5).then_some((h, m))
}

fn date_time(s: &str) -> Option<(i32, i32, i32, i32, i32)> {
    let (d, t) = s.trim().split_once('T')?;
    let mut p = d.split('-');
    let (y, mo, da) = (p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?);
    if p.next().is_some() || !(2000..=2200).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    let days = match mo {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if da > days {
        return None;
    }
    let (h, m) = hhmm(t.get(..5)?)?;
    Some((y, mo, da, h, m))
}

impl Schedule {
    fn check(&self) -> Result<(), String> {
        let days_ok = |d: &[u8]| !d.is_empty() && d.iter().all(|x| *x < 7);
        match self {
            Schedule::Manual => Ok(()),
            Schedule::Once { at } => date_time(at).map(|_| ()).ok_or_else(|| format!("at {at:?} must be a date and time, YYYY-MM-DDTHH:MM")),
            Schedule::Daily { time, days } => {
                hhmm(time).ok_or_else(|| format!("time {time:?} must be HH:MM"))?;
                days_ok(days).then_some(()).ok_or_else(|| "pick at least one day (0 = Sunday … 6 = Saturday)".into())
            }
            Schedule::Interval { every_mins, from, to, days } => {
                if !(MIN_EVERY..=1440).contains(every_mins) {
                    return Err(format!("every_mins must be {MIN_EVERY}-1440"));
                }
                let (f, t) = (hhmm(from).ok_or_else(|| format!("from {from:?} must be HH:MM"))?, hhmm(to).ok_or_else(|| format!("to {to:?} must be HH:MM"))?);
                if t < f {
                    return Err("to must not be before from".into());
                }
                days_ok(days).then_some(()).ok_or_else(|| "pick at least one day (0 = Sunday … 6 = Saturday)".into())
            }
        }
    }

    /// The first time after `after` (Unix seconds) it is due, in local time.
    pub fn next_after(&self, after: i64) -> Option<i64> {
        match self {
            Schedule::Manual => None,
            Schedule::Once { at } => {
                let (y, mo, d, h, m) = date_time(at)?;
                Some(local::to_unix(y, mo, d, h, m)).filter(|t| *t > after)
            }
            Schedule::Daily { time, days } => {
                let (h, m) = hhmm(time)?;
                Self::scan(after, days, |_| vec![(h, m)])
            }
            Schedule::Interval { every_mins, from, to, days } => {
                let ((fh, fm), (th, tm)) = (hhmm(from)?, hhmm(to)?);
                let (start, end, step) = (fh * 60 + fm, th * 60 + tm, *every_mins as i32);
                Self::scan(after, days, |_| (start..=end).step_by(step.max(1) as usize).map(|x| (x / 60, x % 60)).collect())
            }
        }
    }

    /// Today and the next 7 days: the first of `times` on an allowed weekday after `after`.
    fn scan(after: i64, days: &[u8], times: impl Fn(i32) -> Vec<(i32, i32)>) -> Option<i64> {
        let (y, mo, d, _) = local::parts(after);
        for k in 0..8 {
            // Noon, to step across days whatever the daylight saving changes.
            let noon = local::to_unix(y, mo, d + k, 12, 0);
            let (yy, mm, dd, wd) = local::parts(noon);
            if !days.contains(&(wd as u8)) {
                continue;
            }
            if let Some(t) = times(wd).into_iter().map(|(h, m)| local::to_unix(yy, mm, dd, h, m)).find(|t| *t > after) {
                return Some(t);
            }
        }
        None
    }
}

impl Announcement {
    /// Checks an announcement from the API against the DMR bridges there are.
    pub fn check(&self, bridges: &[String]) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err("name must be 1-60 characters".into());
        }
        let n = self.text.trim().chars().count();
        if n == 0 || n > MAX_TEXT {
            return Err(format!("text must be 1-{MAX_TEXT} characters"));
        }
        if self.bridges.is_empty() {
            return Err("pick at least one bridge".into());
        }
        if let Some(b) = self.bridges.iter().find(|b| !bridges.contains(b)) {
            return Err(format!("no DMR bridge {b}"));
        }
        self.schedule.check()
    }
}

/// Local time through the C library (the host's time zone), or UTC where there is none.
pub mod local {
    /// (year, month 1-12, day, weekday 0 = Sunday) of a Unix time.
    pub fn parts(t: i64) -> (i32, i32, i32, i32) {
        #[cfg(unix)]
        // SAFETY: localtime_r writes only the struct it is given.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            let tt = t as libc::time_t;
            if !libc::localtime_r(&tt, &mut tm).is_null() {
                return (tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_wday);
            }
        }
        let days = t.div_euclid(86_400);
        let (y, m, d) = civil(days);
        (y, m, d, (days + 4).rem_euclid(7) as i32)
    }

    /// The Unix time of a local date and time; days past the month's end roll over.
    pub fn to_unix(y: i32, mo: i32, d: i32, h: i32, mi: i32) -> i64 {
        #[cfg(unix)]
        // SAFETY: mktime reads and normalises the struct it is given.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            tm.tm_year = y - 1900;
            tm.tm_mon = mo - 1;
            tm.tm_mday = d;
            tm.tm_hour = h;
            tm.tm_min = mi;
            tm.tm_isdst = -1;
            let t = libc::mktime(&mut tm);
            if t != -1 {
                return t as i64;
            }
        }
        days_from_civil(y, mo, 1) * 86_400 + i64::from(d - 1) * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60
    }

    /// The host's time zone abbreviation now ("EST"), for the UI.
    pub fn zone() -> String {
        #[cfg(unix)]
        // SAFETY: as above; tm_zone points at static storage of the C library.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            let tt = libc::time(std::ptr::null_mut());
            if !libc::localtime_r(&tt, &mut tm).is_null() && !tm.tm_zone.is_null() {
                return std::ffi::CStr::from_ptr(tm.tm_zone).to_string_lossy().into_owned();
            }
        }
        "UTC".into()
    }

    fn days_from_civil(y: i32, m: i32, d: i32) -> i64 {
        let y = i64::from(if m <= 2 { y - 1 } else { y });
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = i64::from((m + 9) % 12);
        let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn civil(z: i64) -> (i32, i32, i32) {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as i32;
        ((yoe + era * 400) as i32 + i32::from(m <= 2), m, d)
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The announcements, shared by the API and the announce system; kept on disk.
#[derive(Default)]
pub struct Store {
    inner: Mutex<Inner>,
    /// Woken when something changes or is asked to play.
    pub wake: Notify,
}

#[derive(Default)]
struct Inner {
    path: Option<PathBuf>,
    items: Vec<Announcement>,
    /// Asked to play now, by ID.
    play: VecDeque<String>,
    /// The system speaking them, while one runs: (name, its TTS command and sample rate, tone).
    speaker: Option<Speaker>,
}

#[derive(Clone)]
pub struct Speaker {
    pub system: String,
    pub tts: Vec<String>,
    pub rate: u32,
    pub tone: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("announce::Store")
    }
}

impl Store {
    /// Loads `dir/announcements.json` (once; later calls with the same directory do nothing).
    pub fn open(&self, dir: &std::path::Path) {
        let p = dir.join("announcements.json");
        let mut g = self.inner.lock().expect("announcements");
        if g.path.as_ref() == Some(&p) {
            return;
        }
        g.items = match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::error!(file = %p.display(), error = %e, "announcements not readable: starting empty (the file is left as it is)");
                vec![]
            }),
            Err(_) => vec![],
        };
        if !g.items.is_empty() {
            tracing::info!(count = g.items.len(), "announcements loaded");
        }
        g.path = Some(p);
    }

    pub fn available(&self) -> bool {
        self.inner.lock().expect("announcements").path.is_some()
    }

    pub fn speaker(&self) -> Option<Speaker> {
        self.inner.lock().expect("announcements").speaker.clone()
    }

    fn set_speaker(&self, s: Option<Speaker>) {
        self.inner.lock().expect("announcements").speaker = s;
    }

    /// All of them, with their next times.
    pub fn list(&self) -> Vec<Announcement> {
        let now = now_secs();
        let g = self.inner.lock().expect("announcements");
        g.items
            .iter()
            .map(|a| {
                let mut a = a.clone();
                a.next_ms = if a.enabled { a.schedule.next_after(now).map(|t| t * 1000) } else { None };
                a
            })
            .collect()
    }

    fn save(g: &Inner) -> Result<(), String> {
        let p = g.path.as_ref().ok_or("announcements need global.data_dir")?;
        let tmp = p.with_extension("json.tmp");
        let text = serde_json::to_vec_pretty(&g.items).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, p)).map_err(|e| format!("saving {}: {e}", p.display()))
    }

    /// Adds (no `id`) or replaces (by `id`) an announcement; returns it as stored.
    pub fn put(&self, mut a: Announcement) -> Result<Announcement, String> {
        let mut g = self.inner.lock().expect("announcements");
        if g.path.is_none() {
            return Err("announcements need global.data_dir".into());
        }
        a.name = a.name.trim().to_string();
        a.text = a.text.trim().to_string();
        a.next_ms = None;
        if a.id.is_empty() {
            if g.items.len() >= MAX_ITEMS {
                return Err(format!("at most {MAX_ITEMS} announcements"));
            }
            if let Schedule::Once { .. } = a.schedule {
                if a.schedule.next_after(now_secs()).is_none() {
                    return Err("that time has passed".into());
                }
            }
            a.id = format!("{:08x}", olu_core::new_stream_id());
            a.last_run_ms = None;
            a.last_result = None;
            g.items.push(a.clone());
        } else {
            let i = g.items.iter().position(|x| x.id == a.id).ok_or_else(|| format!("no announcement {}", a.id))?;
            a.last_run_ms = g.items[i].last_run_ms;
            a.last_result = g.items[i].last_result.clone();
            g.items[i] = a.clone();
        }
        Self::save(&g)?;
        drop(g);
        self.wake.notify_one();
        Ok(a)
    }

    /// A bridge was renamed: the announcements read into it follow.
    pub fn rename_bridge(&self, old: &str, new: &str) -> Result<(), String> {
        let mut g = self.inner.lock().expect("announcements");
        let mut any = false;
        for b in g.items.iter_mut().flat_map(|a| a.bridges.iter_mut()).filter(|b| *b == old) {
            *b = new.to_string();
            any = true;
        }
        if any {
            Self::save(&g)?;
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<Announcement, String> {
        let mut g = self.inner.lock().expect("announcements");
        let i = g.items.iter().position(|x| x.id == id).ok_or_else(|| format!("no announcement {id}"))?;
        let a = g.items.remove(i);
        Self::save(&g)?;
        Ok(a)
    }

    /// Queues one to play as soon as its bridges are quiet.
    pub fn play(&self, id: &str) -> Result<Announcement, String> {
        let mut g = self.inner.lock().expect("announcements");
        if g.speaker.is_none() {
            return Err("no announce system is running".into());
        }
        let a = g.items.iter().find(|x| x.id == id).cloned().ok_or_else(|| format!("no announcement {id}"))?;
        if !g.play.contains(&a.id) {
            g.play.push_back(a.id.clone());
        }
        drop(g);
        self.wake.notify_one();
        Ok(a)
    }

    fn take_play(&self) -> Option<Announcement> {
        let mut g = self.inner.lock().expect("announcements");
        while let Some(id) = g.play.pop_front() {
            if let Some(a) = g.items.iter().find(|x| x.id == id) {
                return Some(a.clone());
            }
        }
        None
    }

    /// The scheduled ones due by `now` (Unix s) since `since`, oldest first.
    fn due(&self, since: i64, now: i64) -> Vec<Announcement> {
        let g = self.inner.lock().expect("announcements");
        g.items.iter().filter(|a| a.enabled && a.schedule.next_after(since).is_some_and(|t| t <= now)).cloned().collect()
    }

    fn finished(&self, id: &str, result: String) {
        let mut g = self.inner.lock().expect("announcements");
        if let Some(a) = g.items.iter_mut().find(|x| x.id == id) {
            a.last_run_ms = Some(now_secs() * 1000);
            a.last_result = Some(result);
            if let Schedule::Once { .. } = a.schedule {
                a.enabled = false;
            }
        }
        if let Err(e) = Self::save(&g) {
            tracing::warn!(error = %e, "announcements not saved");
        }
    }
}

/// The router's answer to "are these bridges quiet?".
pub(crate) struct IdleQuery {
    pub bridges: Vec<String>,
    pub quiet: Duration,
    pub reply: oneshot::Sender<Vec<bool>>,
}

/// The audio an announcement is read with: the attention tone if wanted, then the speech, 8 kHz.
pub async fn audio(sp: &Speaker, text: &str) -> anyhow::Result<Vec<i16>> {
    let mut pcm = if sp.tone { attention_tone() } else { vec![] };
    pcm.extend(speak(&sp.tts, sp.rate, &speakable(text, MAX_TEXT + 100)).await?);
    Ok(pcm)
}

/// 16-bit mono 8 kHz WAV, for the UI's preview.
pub fn wav(pcm: &[i16]) -> Vec<u8> {
    let n = (pcm.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + n as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + n).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&8000u32.to_le_bytes());
    b.extend_from_slice(&16000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&n.to_le_bytes());
    for s in pcm {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

pub(crate) struct Settings {
    pub speaker: Speaker,
    pub radio_id: u32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn task(name: String, set: Settings, store: Arc<Store>, registry: Registry, mut rx: mpsc::Receiver<Dmrd>, to_router: mpsc::Sender<RouterMsg>, idle: mpsc::Sender<IdleQuery>, status: Shared, mut shutdown: watch::Receiver<bool>) {
    let enc = match registry.encoder(Profile::Ambe2) {
        Ok((e, provider)) => {
            tracing::info!(system = %name, provider, "announcements: AMBE+2 encoder ready");
            Some(e)
        }
        Err(e) => {
            tracing::error!(system = %name, error = %e, "announcements cannot be spoken on DMR without an AMBE+2 encoder (codecs.tcd_library or a DVSI device)");
            bump(&status, &name, |s| s.state = "no AMBE+2 encoder".into());
            None
        }
    };
    let Some(mut enc) = enc else {
        let _ = shutdown.changed().await;
        return;
    };
    store.set_speaker(Some(set.speaker.clone()));
    let ready = |status: &Shared| bump(status, &name, |s| s.state = "ready".into());
    ready(&status);
    let mut since = now_secs();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut queue: VecDeque<Announcement> = VecDeque::new();
    loop {
        tokio::select! {
            // Nothing is sent to this system (it is in no bridge); drop whatever comes.
            Some(_) = rx.recv() => continue,
            _ = tick.tick() => {}
            _ = store.wake.notified() => {}
            r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { break } else { continue },
        }
        let now = now_secs();
        if now > since {
            for a in store.due(since, now) {
                if !queue.iter().any(|q| q.id == a.id) {
                    queue.push_back(a);
                }
            }
            since = now;
        }
        while let Some(a) = store.take_play() {
            if !queue.iter().any(|q| q.id == a.id) {
                queue.push_back(a);
            }
        }
        let Some(a) = queue.pop_front() else { continue };
        bump(&status, &name, |s| s.state = format!("speaking: {}", a.name));
        let result = tokio::select! {
            r = play(&name, &set, &a, enc.as_mut(), &to_router, &idle, &status) => r,
            r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { break } else { Err("stopped".into()) },
        };
        let text = match result {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(system = %name, announcement = %a.name, error = %e, "announcement not played");
                format!("not played: {e}")
            }
        };
        tracing::info!(system = %name, announcement = %a.name, result = %text, "announcement");
        store.finished(&a.id, text);
        ready(&status);
    }
    store.set_speaker(None);
}

/// Speaks one announcement into its bridges; says how it went.
async fn play(name: &str, set: &Settings, a: &Announcement, enc: &mut dyn olu_codec::Encoder, to_router: &mpsc::Sender<RouterMsg>, idle: &mpsc::Sender<IdleQuery>, status: &Shared) -> Result<String, String> {
    let pcm = audio(&set.speaker, &a.text).await.map_err(|e| e.to_string())?;
    // Encoding takes about a millisecond per 20 ms: off the async workers where the runtime allows.
    let multi = tokio::runtime::Handle::current().runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread;
    let mut encode = || dmr_call(enc, &pcm, 9, false, set.radio_id);
    let call = if multi { tokio::task::block_in_place(encode) } else { encode() }.map_err(|e| e.to_string())?;
    // Wait for quiet bridges (an unknown bridge never is: it was deleted since).
    let start = Instant::now();
    let quiet = loop {
        let (tx, rx) = oneshot::channel();
        idle.send(IdleQuery { bridges: a.bridges.clone(), quiet: QUIET, reply: tx }).await.map_err(|_| "router stopped")?;
        let quiet: Vec<bool> = rx.await.map_err(|_| "router stopped")?;
        if quiet.iter().all(|q| *q) || start.elapsed() >= MAX_WAIT {
            break quiet;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    // One stream per bridge, sent together, 60 ms per burst.
    let streams: Vec<u32> = a.bridges.iter().map(|_| olu_core::new_stream_id()).collect();
    let mut next = Instant::now();
    for (seq, f) in call.iter().enumerate() {
        tokio::time::sleep_until(next.into()).await;
        for (b, sid) in a.bridges.iter().zip(&streams) {
            let mut f = f.clone();
            f.seq = seq as u8;
            f.stream_id = *sid;
            if to_router.send(RouterMsg { system: name.to_string(), frame: f, bridge: Some(b.clone()), rssi_dbm: None }).await.is_err() {
                return Err("router stopped".into());
            }
            bump(status, name, |s| s.tx_packets += 1);
        }
        next += crate::echo::BURST;
    }
    let secs = pcm.len() as f64 / 8000.0;
    let busy: Vec<&str> = a.bridges.iter().zip(&quiet).filter(|(_, q)| !**q).map(|(b, _)| b.as_str()).collect();
    Ok(if busy.is_empty() {
        format!("played ({secs:.0} s)")
    } else {
        format!("played ({secs:.0} s); still busy after {} s, members in a call missed it: {}", MAX_WAIT.as_secs(), busy.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: i32, d: i32, h: i32, m: i32) -> i64 {
        local::to_unix(y, mo, d, h, m)
    }

    #[test]
    fn one_time_schedule_validates_dates() {
        assert_eq!(date_time("2028-02-29T09:30"), Some((2028, 2, 29, 9, 30)));
        assert_eq!(date_time("2028-02-29T09:30:00"), Some((2028, 2, 29, 9, 30)));
        assert_eq!(date_time("2100-02-29T09:30"), None);
        assert_eq!(date_time("2028-04-31T09:30"), None);
        assert_eq!(date_time("2028-04-30T"), None);
    }

    #[test]
    fn schedules() {
        // 2026-12-10 is a Thursday (4).
        let thu_18 = at(2026, 12, 10, 18, 0);
        assert_eq!(local::parts(thu_18).3, 4);
        let daily = Schedule::Daily { time: "19:30".into(), days: vec![4] };
        assert_eq!(daily.next_after(thu_18), Some(at(2026, 12, 10, 19, 30)));
        // After today's: next Thursday.
        assert_eq!(daily.next_after(at(2026, 12, 10, 19, 30)), Some(at(2026, 12, 17, 19, 30)));
        // Weekdays only, from Friday evening: Monday.
        let wk = Schedule::Daily { time: "08:00".into(), days: vec![1, 2, 3, 4, 5] };
        assert_eq!(wk.next_after(at(2026, 12, 11, 20, 0)), Some(at(2026, 12, 14, 8, 0)));
        // Across the month and year end.
        assert_eq!(Schedule::Daily { time: "00:05".into(), days: (0..7).collect() }.next_after(at(2026, 12, 31, 23, 0)), Some(at(2027, 1, 1, 0, 5)));
        // Every 90 minutes from 08:00 to 12:00: 08:00, 09:30, 11:00, then tomorrow.
        let iv = Schedule::Interval { every_mins: 90, from: "08:00".into(), to: "12:00".into(), days: (0..7).collect() };
        assert_eq!(iv.next_after(at(2026, 12, 10, 7, 0)), Some(at(2026, 12, 10, 8, 0)));
        assert_eq!(iv.next_after(at(2026, 12, 10, 8, 0)), Some(at(2026, 12, 10, 9, 30)));
        assert_eq!(iv.next_after(at(2026, 12, 10, 11, 0)), Some(at(2026, 12, 11, 8, 0)));
        // Once: only in the future.
        let once = Schedule::Once { at: "2026-12-24T18:00".into() };
        assert_eq!(once.next_after(thu_18), Some(at(2026, 12, 24, 18, 0)));
        assert_eq!(once.next_after(at(2026, 12, 25, 0, 0)), None);
        assert_eq!(Schedule::Manual.next_after(thu_18), None);
    }

    #[test]
    fn checks() {
        let bridges = vec!["NET".to_string()];
        let mut a = Announcement { id: String::new(), name: "Net".into(), text: "The net starts in five minutes.".into(), bridges: bridges.clone(), enabled: true, schedule: Schedule::Daily { time: "19:25".into(), days: vec![4] }, last_run_ms: None, last_result: None, next_ms: None };
        assert!(a.check(&bridges).is_ok());
        for (s, why) in [
            (Schedule::Daily { time: "25:00".into(), days: vec![1] }, "HH:MM"),
            (Schedule::Daily { time: "19:00".into(), days: vec![] }, "day"),
            (Schedule::Daily { time: "19:00".into(), days: vec![7] }, "day"),
            (Schedule::Interval { every_mins: 1, from: "08:00".into(), to: "09:00".into(), days: vec![1] }, "every_mins"),
            (Schedule::Interval { every_mins: 30, from: "10:00".into(), to: "09:00".into(), days: vec![1] }, "before"),
            (Schedule::Once { at: "tomorrow".into() }, "YYYY"),
        ] {
            a.schedule = s;
            assert!(a.check(&bridges).unwrap_err().contains(why));
        }
        a.schedule = Schedule::Manual;
        a.bridges = vec!["ELSEWHERE".into()];
        assert!(a.check(&bridges).unwrap_err().contains("ELSEWHERE"));
        a.bridges = bridges.clone();
        a.text = "x".repeat(MAX_TEXT + 1);
        assert!(a.check(&bridges).is_err());
    }

    #[test]
    fn store_keeps_them_on_disk() {
        let dir = std::env::temp_dir().join(format!("olu-ann-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = Store::default();
        let a = Announcement { id: String::new(), name: "ID".into(), text: "This is the net.".into(), bridges: vec!["NET".into()], enabled: true, schedule: Schedule::Manual, last_run_ms: None, last_result: None, next_ms: None };
        assert!(s.put(a.clone()).is_err(), "no data_dir yet");
        s.open(&dir);
        let got = s.put(a).unwrap();
        assert_eq!(got.id.len(), 8);
        assert!(s.play(&got.id).is_err(), "nothing speaks yet");
        let s2 = Store::default();
        s2.open(&dir);
        assert_eq!(s2.list().len(), 1);
        assert_eq!(s2.list()[0].name, "ID");
        s2.delete(&got.id).unwrap();
        let s3 = Store::default();
        s3.open(&dir);
        assert!(s3.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wav_header() {
        let w = wav(&[0, 1, -1]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 8000);
    }
}
