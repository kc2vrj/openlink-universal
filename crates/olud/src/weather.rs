//! The built-in weather alert system: polls the National Weather Service alerts service for its
//! areas' zones and reads alerts aloud on each area's DMR talkgroup. It reads them as they are
//! issued, again every `repeat_mins` if asked, and on request: a short key-up on the
//! talkgroup reads what is in effect.
//!
//! Text becomes speech through an external text-to-speech command, then AMBE+2 through the
//! codec providers, then DMR voice bursts paced at 60 ms.

use crate::bump;
use crate::status::Shared;
use crate::RouterMsg;
use olu_codec::{Encoder, Profile, Registry};
use olu_config::WeatherArea;
use olu_dmr::burst::CallBuilder;
use olu_dmr::hbp::Dmrd;
use olu_dmr::lc::{Lc, LC_OPT_GROUP};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// What clients identify as to the alerts service (it asks for a User-Agent).
const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (weather alerts)");
/// A key-up counts as a request once the talkgroup has been quiet this long after it.
const REQUEST_QUIET: Duration = Duration::from_millis(1200);
/// At most one on-request reading per area in this time.
const REQUEST_EVERY: Duration = Duration::from_secs(30);
/// An announcement waits until its talkgroup has been quiet this long.
const CHANNEL_QUIET: Duration = Duration::from_secs(2);
/// Longest speech read for one alert (characters of text).
const MAX_TEXT: usize = 900;
/// The text-to-speech command must finish within this.
const TTS_TIMEOUT: Duration = Duration::from_secs(120);
/// Most text-to-speech output taken: about 6 minutes of 22.05 kHz 16-bit mono.
const TTS_MAX_BYTES: u64 = 16 << 20;
/// Longest speech kept, whatever the rate.
const TTS_MAX_SECS: usize = 300;
/// Weather calls waiting to be made, and made calls waiting to be played.
const MAX_JOBS: usize = 8;
const MAX_READY: usize = 4;
/// A made call not played within this long is stale and dropped.
const READY_MAX_AGE: Duration = Duration::from_secs(600);

/// An alert, as far as it is read out.
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub id: String,
    pub event: String,
    /// 0 unknown, 1 minor, 2 moderate, 3 severe, 4 extreme.
    pub severity: u8,
    /// "Alert", "Update" or "Cancel".
    pub message_type: String,
    pub headline: String,
    pub description: String,
    pub instruction: String,
    /// The UGC zones it covers.
    pub zones: Vec<String>,
    /// When it ends (or expires), ISO 8601 with the issuing office's UTC offset.
    pub until: Option<String>,
}

pub fn severity_rank(s: &str) -> u8 {
    olu_config::WEATHER_SEVERITIES.iter().position(|x| x.eq_ignore_ascii_case(s.trim())).map_or(0, |i| i as u8 + 1)
}

/// The alerts in an alerts-service GeoJSON answer.
pub fn parse_alerts(v: &Value) -> Vec<Alert> {
    let Some(fs) = v["features"].as_array() else { return vec![] };
    let s = |p: &Value, k: &str| p[k].as_str().unwrap_or("").trim().to_string();
    fs.iter()
        .map(|f| &f["properties"])
        .filter(|p| p["id"].is_string() && p["event"].is_string())
        .map(|p| Alert {
            id: s(p, "id"),
            event: s(p, "event"),
            severity: severity_rank(p["severity"].as_str().unwrap_or("")),
            message_type: s(p, "messageType"),
            headline: p["parameters"]["NWSheadline"][0].as_str().map(str::to_string).unwrap_or_else(|| s(p, "headline")),
            description: s(p, "description"),
            instruction: s(p, "instruction"),
            zones: p["geocode"]["UGC"].as_array().map(|a| a.iter().filter_map(|z| z.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            until: p["ends"].as_str().or(p["expires"].as_str()).map(str::to_string),
        })
        .collect()
}

/// "Thursday at 9 PM" for `2026-12-11T21:00:00-08:00` (in the issuing office's own time).
pub fn spoken_time(iso: &str) -> Option<String> {
    let (date, time) = iso.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let h: u32 = time.get(0..2)?.parse().ok()?;
    let min: u32 = time.get(3..5)?.parse().ok()?;
    // Days since 1970-01-01 (proleptic Gregorian), for the weekday.
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let wd = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"][days.rem_euclid(7) as usize];
    let clock = match (h, min) {
        (0, 0) => "midnight".to_string(),
        (12, 0) => "noon".to_string(),
        _ => {
            let h12 = match h % 12 {
                0 => 12,
                x => x,
            };
            let ampm = if h < 12 { "AM" } else { "PM" };
            if min == 0 {
                format!("{h12} {ampm}")
            } else {
                format!("{h12}:{min:02} {ampm}")
            }
        }
    };
    Some(format!("{wd} at {clock}"))
}

/// Forecaster text made fit to read aloud: lines joined, bullets and dots turned into pauses,
/// shouted words lowered, units spelled out, and cut at a sentence near `max` characters.
pub fn speakable(text: &str, max: usize) -> String {
    let mut parts = vec![];
    for para in text.split("\n\n") {
        let mut p = para.split_whitespace().collect::<Vec<_>>().join(" ");
        p = p.trim_start_matches(['*', ' ']).to_string();
        // The bullets' labels, as a reader would say them ("What" goes without saying).
        for (label, said) in [("WHAT", ""), ("WHERE", "Affected area: "), ("WHEN", "Timing: "), ("IMPACTS", "Impacts: "), ("IMPACT", "Impact: "), ("ADDITIONAL DETAILS", "Additional details: "), ("HAZARD", "Hazard: "), ("SOURCE", "Source: "), ("LOCATIONS IMPACTED", "Locations: "), ("PRECAUTIONARY/PREPAREDNESS ACTIONS", "")] {
            if let Some(rest) = p.strip_prefix(&format!("{label}...")) {
                p = format!("{said}{rest}");
            }
        }
        let mut p = p.trim_matches('.').replace("...", ", ").replace(" ,", ",");
        // A paragraph in capitals (older products) reads better in sentence case.
        let (upper, letters) = p.chars().filter(|c| c.is_alphabetic()).fold((0, 0), |(u, n), c| (u + usize::from(c.is_uppercase()), n + 1));
        if letters > 0 && upper * 10 > letters * 7 {
            p = p.to_lowercase();
            if let Some(f) = p.get(0..1) {
                p = f.to_uppercase() + &p[1..];
            }
        }
        if !p.trim().is_empty() {
            parts.push(p.trim().to_string());
        }
    }
    let mut s = parts.join(". ");
    // Words in capitals (old-style products) read better lowered; short ones may be acronyms.
    s = s
        .split(' ')
        .map(|w| {
            let letters: String = w.chars().filter(|c| c.is_alphabetic()).collect();
            if letters.len() >= 4 && letters.chars().all(|c| c.is_ascii_uppercase()) {
                w.to_lowercase()
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    for (from, to) in [(" mph", " miles per hour"), (" kt", " knots"), (" ft", " feet"), (" in.", " inches."), ("..", ".")] {
        s = s.replace(from, to);
    }
    if s.len() > max {
        let cut = s.char_indices().take_while(|(i, _)| *i < max).filter(|(_, c)| *c == '.').map(|(i, _)| i + 1).last().unwrap_or_else(|| s.char_indices().take_while(|(i, _)| *i < max).last().map_or(0, |(i, c)| i + c.len_utf8()));
        s.truncate(cut);
    }
    let s = s.trim().to_string();
    if s.is_empty() || s.ends_with(['.', '!', '?']) {
        s
    } else {
        format!("{s}.")
    }
}

fn until(a: &Alert) -> String {
    a.until.as_deref().and_then(spoken_time).map(|t| format!(", in effect until {t}")).unwrap_or_default()
}

/// What is read when an alert is issued, updated or cancelled.
pub fn announcement(area: &str, a: &Alert) -> String {
    if a.message_type.eq_ignore_ascii_case("cancel") {
        return format!("Weather alert for {area}. The {} has been cancelled.", a.event);
    }
    let lead = if a.message_type.eq_ignore_ascii_case("update") { "Weather alert update" } else { "Weather alert" };
    let mut t = format!("{lead} for {area}. The National Weather Service has issued a {}{}.", a.event, until(a));
    let room = MAX_TEXT.saturating_sub(t.len());
    let desc = speakable(&a.description, room);
    if !desc.is_empty() {
        t.push(' ');
        t.push_str(&desc);
    }
    let room = MAX_TEXT.saturating_sub(t.len());
    if room > 80 && !a.instruction.is_empty() {
        t.push(' ');
        t.push_str(&speakable(&a.instruction, room));
    }
    t.push_str(&format!(" This concludes the weather alert for {area}."));
    t
}

/// What is read on request: the alerts in effect, most severe first.
pub fn summary(area: &str, alerts: &[&Alert], available: bool) -> String {
    if !available {
        return format!("Weather alert information for {area} is not available right now.");
    }
    if alerts.is_empty() {
        return format!("There are no weather alerts in effect for {area}.");
    }
    let mut v: Vec<&&Alert> = alerts.iter().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.severity));
    let n = v.len();
    let mut t = format!("{n} weather alert{} in effect for {area}.", if n == 1 { " is" } else { "s are" });
    for a in v.iter().take(6) {
        t.push_str(&format!(" {}{}.", a.event, until(a)));
    }
    if n > 6 {
        t.push_str(&format!(" And {} more.", n - 6));
    }
    t
}

/// Runs the text-to-speech command and returns its speech at 8 kHz.
pub async fn speak(cmd: &[String], raw_rate: u32, text: &str) -> anyhow::Result<Vec<i16>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    anyhow::ensure!(!cmd.is_empty(), "no text-to-speech command");
    let mut child = tokio::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("text-to-speech {:?}: {e}", cmd[0]))?;
    let mut stdin = child.stdin.take().expect("piped");
    let mut stdout = child.stdout.take().expect("piped");
    let text = format!("{text}\n");
    let run = async {
        let write = async {
            let r = stdin.write_all(text.as_bytes()).await;
            drop(stdin);
            // A command may finish without reading all of it; its exit status and audio decide.
            r.or_else(|e| if e.kind() == std::io::ErrorKind::BrokenPipe { Ok(()) } else { Err(e) })
        };
        let mut out = vec![];
        let mut limited = (&mut stdout).take(TTS_MAX_BYTES + 1);
        let (w, r) = tokio::join!(write, limited.read_to_end(&mut out));
        w?;
        r?;
        // Over the cap: give up (the child is killed when dropped).
        anyhow::ensure!(out.len() as u64 <= TTS_MAX_BYTES, "text-to-speech output over {} MiB", TTS_MAX_BYTES >> 20);
        let st = child.wait().await?;
        anyhow::ensure!(st.success(), "text-to-speech exited with {st}");
        Ok(out)
    };
    let out = tokio::time::timeout(TTS_TIMEOUT, run).await.map_err(|_| anyhow::anyhow!("text-to-speech took longer than {} s", TTS_TIMEOUT.as_secs()))??;
    // Decoding and resampling are CPU work: off the async workers.
    tokio::task::spawn_blocking(move || {
        let (rate, samples) = pcm_of(&out, raw_rate)?;
        anyhow::ensure!(samples.len() > rate as usize / 10, "text-to-speech produced no audio");
        anyhow::ensure!(samples.len() / rate as usize <= TTS_MAX_SECS, "text-to-speech longer than {TTS_MAX_SECS} s");
        Ok(normalise(resample(&samples, rate)))
    })
    .await?
}

/// A WAV file's samples (16-bit, first channel), or raw 16-bit little-endian mono.
fn pcm_of(b: &[u8], raw_rate: u32) -> anyhow::Result<(u32, Vec<i16>)> {
    if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE" {
        let (mut i, mut rate, mut ch, mut bits) = (12, 0u32, 0u16, 0u16);
        while i + 8 <= b.len() {
            let id = &b[i..i + 4];
            let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().expect("4 bytes")) as usize;
            let body = &b[i + 8..(i + 8 + n).min(b.len())];
            if id == b"fmt " && body.len() >= 16 {
                // 1 = PCM; 0xFFFE = extensible, whose subformat GUID starts with the format code.
                let tag = u16::from_le_bytes([body[0], body[1]]);
                let pcm = tag == 1 || (tag == 0xFFFE && body.len() >= 26 && body[24..26] == [1, 0]);
                anyhow::ensure!(pcm, "WAV must be PCM (format {tag:#06x})");
                ch = u16::from_le_bytes([body[2], body[3]]);
                rate = u32::from_le_bytes(body[4..8].try_into().expect("4 bytes"));
                bits = u16::from_le_bytes([body[14], body[15]]);
            } else if id == b"data" {
                anyhow::ensure!(bits == 16 && ch >= 1, "WAV must be 16-bit PCM (got {bits}-bit, {ch} channels)");
                anyhow::ensure!((8000..=96_000).contains(&rate), "WAV rate {rate} Hz is outside 8-96 kHz");
                let step = 2 * ch as usize;
                return Ok((rate, body.chunks_exact(step).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()));
            }
            i += 8 + n + (n & 1);
        }
        anyhow::bail!("WAV without a data chunk");
    }
    Ok((raw_rate, b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()))
}

/// To 8 kHz through a windowed-sinc low-pass at 3.6 kHz.
pub fn resample(x: &[i16], from: u32) -> Vec<i16> {
    if from == 8000 {
        return x.to_vec();
    }
    let ratio = f64::from(from) / 8000.0;
    let fc = 3600.0 / f64::from(from);
    let half = (12.0 * ratio.max(1.0)).ceil() as i64;
    let n_out = (x.len() as f64 / ratio) as usize;
    (0..n_out)
        .map(|n| {
            let c = n as f64 * ratio;
            let i0 = c.floor() as i64;
            let mut acc = 0.0;
            for k in (i0 - half).max(0)..=(i0 + half).min(x.len() as i64 - 1) {
                let t = k as f64 - c;
                let sinc = if t.abs() < 1e-9 { 1.0 } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) / (2.0 * fc) };
                let w = 0.42 + 0.5 * (std::f64::consts::PI * t / (half as f64 + 1.0)).cos() + 0.08 * (2.0 * std::f64::consts::PI * t / (half as f64 + 1.0)).cos();
                acc += f64::from(x[k as usize]) * 2.0 * fc * sinc * w;
            }
            acc.round().clamp(-32768.0, 32767.0) as i16
        })
        .collect()
}

/// Peak at about -8 dBFS: loud enough, with room for the vocoder.
fn normalise(mut x: Vec<i16>) -> Vec<i16> {
    let peak = x.iter().map(|v| i32::from(*v).abs()).max().unwrap_or(0);
    if peak > 0 {
        let g = 13_000.0 / f64::from(peak);
        for v in &mut x {
            *v = (f64::from(*v) * g).round().clamp(-32768.0, 32767.0) as i16;
        }
    }
    x
}

/// The two-tone attention signal (853 + 960 Hz, 1 s), then a short pause.
pub fn attention_tone() -> Vec<i16> {
    let tone = (0..8000).map(|i| {
        let t = i as f64 / 8000.0;
        let env = (i.min(8000 - i) as f64 / 80.0).min(1.0);
        (((2.0 * std::f64::consts::PI * 853.0 * t).sin() + (2.0 * std::f64::consts::PI * 960.0 * t).sin()) * 5500.0 * env) as i16
    });
    tone.chain(std::iter::repeat_n(0, 2400)).collect()
}

/// One DMR group voice call carrying `pcm` (8 kHz).
pub fn dmr_call(enc: &mut dyn Encoder, pcm: &[i16], tg: u32, slot2: bool, src: u32) -> anyhow::Result<Vec<Dmrd>> {
    anyhow::ensure!(enc.profile() == Profile::Ambe2, "needs an AMBE+2 encoder");
    let mut pcm = pcm.to_vec();
    // Whole bursts (3 frames of 160 samples), and a little silence to end on.
    pcm.resize(pcm.len().next_multiple_of(480) + 480, 0);
    let stream = olu_core::new_stream_id();
    let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, tg, src), 1, slot2, stream);
    let mut out = vec![b.header()];
    for burst in pcm.chunks_exact(480) {
        let mut frames = [[0u8; 9]; 3];
        for (i, f) in burst.chunks_exact(160).enumerate() {
            let p = enc.encode(f).map_err(|e| anyhow::anyhow!("AMBE+2 encoding: {e}"))?;
            let p: [u8; 7] = p.as_slice().try_into().map_err(|_| anyhow::anyhow!("AMBE+2 encoder gave {} bytes, not 7", p.len()))?;
            frames[i] = olu_codec::ambe2::params_to_dmr(&p);
        }
        out.push(b.voice(&frames));
    }
    out.push(b.terminator());
    Ok(out)
}

/// Something to read on an area's talkgroup.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub area: usize,
    pub text: String,
    pub tone: bool,
    /// A new alert: also called to the area's phones. Key-up summaries and repeats are not.
    pub call: bool,
}

/// How a call to one of an area's phones ended.
#[derive(Debug, Clone)]
pub struct CallResult {
    pub area: usize,
    /// Which of the area's calls.
    pub call: usize,
    pub at_ms: u64,
    pub result: String,
}

pub(crate) type Enc = std::sync::Arc<std::sync::Mutex<Box<dyn Encoder>>>;

/// What making a job needs besides the job: the voice, and where calls to phones go.
#[derive(Clone)]
pub(crate) struct Make {
    pub system: String,
    pub tts: Vec<String>,
    pub rate: u32,
    pub radio_id: u32,
    pub pages: crate::pages::Pages,
    pub results: mpsc::Sender<CallResult>,
}

/// Speak a job: a new alert goes to the area's phones at once (they wait for nothing on the
/// radio side), then it is made into a DMR call if there is an encoder (an empty call if not).
pub(crate) async fn make(m: &Make, job: &Job, a: &WeatherArea, enc: Option<Enc>) -> anyhow::Result<Vec<Dmrd>> {
    let mut pcm = if job.tone { attention_tone() } else { vec![] };
    pcm.extend(speak(&m.tts, m.rate, &job.text).await?);
    if job.call {
        let shared = std::sync::Arc::new(pcm.clone());
        for (i, c) in a.calls.iter().enumerate() {
            let (done, wait) = tokio::sync::oneshot::channel();
            let r = crate::pages::PageRequest { trunk: c.trunk.clone(), exten: c.exten.clone(), kind: c.kind, ring: Duration::from_secs(c.ring_secs().into()), plays: c.plays(), pcm: shared.clone(), label: a.name.clone(), done: Some(done) };
            let (area, results) = (job.area, m.results.clone());
            match m.pages.send(&c.system, r) {
                Ok(()) => {
                    tokio::spawn(async move {
                        let result = wait.await.map(|r| r.as_str()).unwrap_or_else(|_| "failed: the PBX system stopped".into());
                        let _ = results.send(CallResult { area, call: i, at_ms: crate::status::now_ms() as u64, result }).await;
                    });
                }
                Err(e) => {
                    tracing::warn!(system = %m.system, area = %a.name, exten = %c.exten, error = %e, "weather alert not called");
                    let _ = results.try_send(CallResult { area, call: i, at_ms: crate::status::now_ms() as u64, result: format!("failed: {e}") });
                }
            }
        }
    }
    let Some(e) = enc else { return Ok(vec![]) };
    let (tg, slot2, src) = (a.tg, a.ts == 2, m.radio_id);
    tokio::task::spawn_blocking(move || dmr_call(e.lock().expect("encoder").as_mut(), &pcm, tg, slot2, src)).await?
}

struct Heard {
    stream: u32,
    last: Instant,
}

/// The decisions, without I/O: what to read, and when.
pub struct Engine {
    areas: Vec<WeatherArea>,
    min: u8,
    repeat: Option<Duration>,
    tone: bool,
    on_request: bool,
    announce_on_start: bool,
    fetched: bool,
    stale: bool,
    active: Vec<Alert>,
    /// Alert ID -> when last read.
    read: HashMap<String, Instant>,
    heard: Vec<Option<Heard>>,
    last_request: Vec<Option<Instant>>,
    last_traffic: Vec<Option<Instant>>,
    /// (area, call) -> when and how its last call ended.
    call_results: HashMap<(usize, usize), (u64, String)>,
}

impl Engine {
    pub fn new(areas: Vec<WeatherArea>, min_severity: &str, repeat_mins: u64, tone: bool, on_request: bool, announce_on_start: bool) -> Engine {
        let n = areas.len();
        Engine {
            areas,
            min: severity_rank(min_severity).max(1),
            repeat: (repeat_mins > 0).then(|| Duration::from_secs(repeat_mins * 60)),
            tone,
            on_request,
            announce_on_start,
            fetched: false,
            stale: false,
            active: vec![],
            read: HashMap::new(),
            heard: (0..n).map(|_| None).collect(),
            last_request: vec![None; n],
            last_traffic: vec![None; n],
            call_results: HashMap::new(),
        }
    }

    /// Every zone of every area, for the query.
    pub fn zones(&self) -> Vec<String> {
        let mut z: Vec<String> = self.areas.iter().flat_map(|a| a.zones.iter().cloned()).collect();
        z.sort();
        z.dedup();
        z
    }

    fn areas_of(&self, a: &Alert) -> Vec<usize> {
        self.areas.iter().enumerate().filter(|(_, ar)| ar.zones.iter().any(|z| a.zones.contains(z))).map(|(i, _)| i).collect()
    }

    pub fn active_in(&self, area: usize) -> Vec<&Alert> {
        self.active.iter().filter(|a| !a.message_type.eq_ignore_ascii_case("cancel") && self.areas_of(a).contains(&area)).collect()
    }

    /// A fresh list of active alerts.
    pub fn fetched(&mut self, alerts: Vec<Alert>, now: Instant) -> Vec<Job> {
        let first = !self.fetched;
        self.fetched = true;
        self.stale = false;
        let mut jobs = vec![];
        for a in &alerts {
            if a.severity < self.min || self.read.contains_key(&a.id) {
                continue;
            }
            self.read.insert(a.id.clone(), now);
            if first && !self.announce_on_start {
                continue;
            }
            for area in self.areas_of(a) {
                jobs.push(Job { area, text: announcement(&self.areas[area].name, a), tone: self.tone && !a.message_type.eq_ignore_ascii_case("cancel"), call: !self.areas[area].calls.is_empty() });
            }
        }
        // Forget alerts that are gone (kept two days, so a brief gap in the answers does not
        // read them again).
        let ids: std::collections::HashSet<&str> = alerts.iter().map(|a| a.id.as_str()).collect();
        self.read.retain(|id, t| ids.contains(id.as_str()) || now.saturating_duration_since(*t) < Duration::from_secs(2 * 86_400));
        self.active = alerts;
        jobs
    }

    pub fn fetch_failed(&mut self) {
        self.stale = true;
    }

    /// A frame bridged to the weather system: someone is talking on an area's talkgroup.
    pub fn heard(&mut self, d: &Dmrd, now: Instant) {
        for (i, a) in self.areas.iter().enumerate() {
            if a.tg == d.dst {
                self.last_traffic[i] = Some(now);
                match &mut self.heard[i] {
                    Some(h) if h.stream == d.stream_id => h.last = now,
                    h => *h = Some(Heard { stream: d.stream_id, last: now }),
                }
            }
        }
    }

    /// True if nobody has talked on the area's talkgroup for a moment.
    pub fn quiet(&self, area: usize, now: Instant) -> bool {
        self.last_traffic[area].is_none_or(|t| now.saturating_duration_since(t) >= CHANNEL_QUIET)
    }

    /// Requests (a finished key-up) and repeats due now.
    pub fn tick(&mut self, now: Instant) -> Vec<Job> {
        let mut jobs = vec![];
        for i in 0..self.areas.len() {
            let done = self.heard[i].as_ref().is_some_and(|h| now.saturating_duration_since(h.last) >= REQUEST_QUIET);
            if done {
                self.heard[i] = None;
                let recent = self.last_request[i].is_some_and(|t| now.saturating_duration_since(t) < REQUEST_EVERY);
                if self.on_request && !recent {
                    self.last_request[i] = Some(now);
                    let available = self.fetched && !self.stale;
                    jobs.push(Job { area: i, text: summary(&self.areas[i].name, &self.active_in(i), available), tone: false, call: false });
                }
            }
        }
        if let Some(every) = self.repeat {
            let due: Vec<Alert> = self.active.iter().filter(|a| a.severity >= self.min && !a.message_type.eq_ignore_ascii_case("cancel") && self.read.get(&a.id).is_some_and(|t| now.saturating_duration_since(*t) >= every)).cloned().collect();
            for a in due {
                self.read.insert(a.id.clone(), now);
                for area in self.areas_of(&a) {
                    jobs.push(Job { area, text: announcement(&self.areas[area].name, &a), tone: self.tone, call: false });
                }
            }
        }
        jobs
    }

    pub fn area(&self, i: usize) -> &WeatherArea {
        &self.areas[i]
    }

    pub fn call_result(&mut self, r: &CallResult) {
        self.call_results.insert((r.area, r.call), (r.at_ms, r.result.clone()));
    }

    /// Active alerts per area, for the status page.
    pub fn status(&self) -> Value {
        Value::Array(
            self.areas
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let alerts: Vec<Value> = self.active_in(i).iter().map(|x| serde_json::json!({ "id": x.id, "event": x.event, "headline": x.headline, "severity": olu_config::WEATHER_SEVERITIES.get((x.severity as usize).wrapping_sub(1)).copied().unwrap_or("unknown"), "until": x.until })).collect();
                    let calls: Vec<Value> = a
                        .calls
                        .iter()
                        .enumerate()
                        .map(|(j, c)| {
                            let last = self.call_results.get(&(i, j)).map(|(at, r)| serde_json::json!({ "at_unix_ms": at, "result": r }));
                            serde_json::json!({ "exten": c.exten, "kind": c.kind, "last": last })
                        })
                        .collect();
                    serde_json::json!({ "area": a.name, "tg": a.tg, "ts": a.ts, "zones": a.zones, "alerts": alerts, "calls": calls })
                })
                .collect(),
        )
    }
}

/// Settings for the task, from the configuration.
pub struct Settings {
    pub radio_id: u32,
    pub tts: Vec<String>,
    pub tts_sample_rate: u32,
    pub poll: Duration,
    pub api: String,
    /// Pause between calls: repeaters hold a slot for the last talkgroup this long (group
    /// hangtime), and would refuse a call to another talkgroup within it.
    pub gap: Duration,
}

/// ureq's string reader enforces a 10 MiB response limit before JSON parsing.
fn bounded_json(response: ureq::Response) -> anyhow::Result<Value> {
    Ok(serde_json::from_str(&response.into_string()?)?)
}

fn fetch(api: &str, zones: &[String]) -> anyhow::Result<Vec<Alert>> {
    let url = format!("{}/alerts/active?zone={}", api.trim_end_matches('/'), zones.join(","));
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).user_agent(USER_AGENT).build();
    let response = agent.get(&url).set("Accept", "application/geo+json").call().map_err(|e| anyhow::anyhow!("{url}: {e}"))?;
    Ok(parse_alerts(&bounded_json(response)?))
}

/// A place found for "City, ST", with the NWS zones alerts for it are issued under.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Place {
    /// As the place search names it, e.g. "Springfield, Example County, Example State, United States".
    pub place: String,
    pub city: String,
    pub state: String,
    /// County zone, e.g. "XXC001", and its name ("Example").
    pub county_zone: String,
    pub county: String,
    /// Forecast zone, e.g. "XXZ001", and its name.
    pub forecast_zone: String,
    pub forecast: String,
}

/// At most this many places for one search.
const LOOKUP_MAX: usize = 5;

/// Finds places matching `query` ("City, ST" or a ZIP code) in the United States, and the NWS
/// county and forecast zones of each. Blocking: run it off the async workers.
pub fn lookup(api: &str, geocoder: &str, query: &str) -> anyhow::Result<Vec<Place>> {
    // The public Nominatim allows one request a second; a search here makes one.
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    {
        let mut last = LAST.lock().expect("lookup clock");
        if let Some(t) = *last {
            let wait = Duration::from_secs(1).saturating_sub(t.elapsed());
            std::thread::sleep(wait);
        }
        *last = Some(Instant::now());
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).user_agent(USER_AGENT).build();
    let url = format!("{}/search", geocoder.trim_end_matches('/'));
    let found = agent
        .get(&url)
        .query("q", query)
        .query("format", "jsonv2")
        .query("countrycodes", "us")
        .query("limit", &LOOKUP_MAX.to_string())
        .call()
        .map_err(|e| anyhow::anyhow!("place search: {e}"))?;
    let found = bounded_json(found)?;
    let mut out: Vec<Place> = vec![];
    for (name, lat, lon) in parse_places(&found) {
        let url = format!("{}/points/{lat:.4},{lon:.4}", api.trim_end_matches('/'));
        let Ok(r) = agent.get(&url).set("Accept", "application/geo+json").call() else { continue };
        let Some(mut p) = parse_point(&bounded_json(r)?) else { continue };
        if out.iter().any(|o| o.county_zone == p.county_zone && o.forecast_zone == p.forecast_zone) {
            continue;
        }
        p.place = name;
        let zone_name = |kind: &str, id: &str| -> Option<String> {
            let response = agent.get(&format!("{}/zones/{kind}/{id}", api.trim_end_matches('/'))).set("Accept", "application/geo+json").call().ok()?;
            bounded_json(response).ok()?["properties"]["name"].as_str().map(str::to_string)
        };
        p.county = zone_name("county", &p.county_zone).unwrap_or_default();
        p.forecast = zone_name("forecast", &p.forecast_zone).unwrap_or_default();
        out.push(p);
    }
    Ok(out)
}

/// Names and coordinates from a Nominatim search result.
fn parse_places(v: &Value) -> Vec<(String, f64, f64)> {
    let num = |x: &Value| x.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| x.as_f64());
    v.as_array()
        .map(|a| a.iter().filter_map(|p| Some((p["display_name"].as_str()?.to_string(), num(&p["lat"])?, num(&p["lon"])?))).take(LOOKUP_MAX).collect())
        .unwrap_or_default()
}

/// The zones of an NWS `/points` result (`place` and the zone names are filled in after).
fn parse_point(v: &Value) -> Option<Place> {
    let p = &v["properties"];
    let last = |u: &Value| u.as_str().and_then(|s| s.rsplit('/').next()).map(str::to_string);
    let rel = &p["relativeLocation"]["properties"];
    Some(Place {
        place: String::new(),
        city: rel["city"].as_str().unwrap_or_default().to_string(),
        state: rel["state"].as_str().unwrap_or_default().to_string(),
        county_zone: last(&p["county"])?,
        county: String::new(),
        forecast_zone: last(&p["forecastZone"])?,
        forecast: String::new(),
    })
}

/// The task making a call's audio; aborted when dropped.
struct MakeTask(Option<tokio::task::JoinHandle<()>>);

impl Drop for MakeTask {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

/// Keep distinct PBX alerts in order and coalesce radio-only jobs by area, within MAX_JOBS.
fn queue_jobs(jobs: &mut VecDeque<Job>, new: Vec<Job>) {
    for j in new {
        if !j.call && jobs.iter().any(|q| q.area == j.area && q.call) {
            continue;
        }
        jobs.retain(|q| q.area != j.area || q.call);
        if jobs.len() >= MAX_JOBS {
            if let Some(i) = jobs.iter().position(|q| !q.call) {
                jobs.remove(i);
            } else if j.call {
                jobs.pop_front();
            } else {
                continue;
            }
        }
        jobs.push_back(j);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn task(name: String, mut engine: Engine, set: Settings, registry: Registry, pages: crate::pages::Pages, mut rx: mpsc::Receiver<Dmrd>, to_router: mpsc::Sender<RouterMsg>, status: Shared, mut shutdown: watch::Receiver<bool>) {
    let enc = match registry.encoder(Profile::Ambe2) {
        Ok((e, provider)) => {
            tracing::info!(system = %name, provider, "weather alerts: AMBE+2 encoder ready");
            Some(std::sync::Arc::new(std::sync::Mutex::new(e)))
        }
        Err(e) => {
            tracing::error!(system = %name, error = %e, "weather alerts cannot be spoken on DMR without an AMBE+2 encoder (codecs.tcd_library or a DVSI device); calls to phones still go out");
            bump(&status, &name, |s| s.state = "no AMBE+2 encoder".into());
            None
        }
    };
    let (results_tx, mut results) = mpsc::channel::<CallResult>(32);
    let maker = Make { system: name.clone(), tts: set.tts.clone(), rate: set.tts_sample_rate, radio_id: set.radio_id, pages, results: results_tx };
    let zones = engine.zones();
    let mut poll = tokio::time::interval(set.poll);
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut jobs: VecDeque<Job> = VecDeque::new();
    let (made_tx, mut made_rx) = mpsc::channel::<anyhow::Result<(usize, Vec<Dmrd>)>>(2);
    // The call being made: aborted on every way out, so the text-to-speech process never
    // outlives the system (aborting drops it, and it is killed on drop).
    let mut making = MakeTask(None);
    let mut playing: Option<(VecDeque<Dmrd>, Instant)> = None;
    let mut last_end: Option<Instant> = None;
    let mut ready: VecDeque<(usize, Vec<Dmrd>, Instant)> = VecDeque::new();
    let mut seq: u8 = 0;
    let mut fetching: Option<tokio::task::JoinHandle<anyhow::Result<Vec<Alert>>>> = None;
    let mut failures = 0u32;
    loop {
        tokio::select! {
            _ = poll.tick(), if fetching.is_none() => {
                let (api, z) = (set.api.clone(), zones.clone());
                fetching = Some(tokio::task::spawn_blocking(move || fetch(&api, &z)));
            },
            r = async { fetching.as_mut().expect("guarded").await }, if fetching.is_some() => {
                fetching = None;
                match r.map_err(anyhow::Error::from).and_then(|r| r) {
                    Ok(alerts) => {
                        if failures > 0 {
                            tracing::info!(system = %name, "alerts service reachable again");
                        }
                        failures = 0;
                        let new = engine.fetched(alerts, Instant::now());
                        for j in &new {
                            tracing::info!(system = %name, area = %engine.area(j.area).name, tg = engine.area(j.area).tg, "reading a weather alert");
                        }
                        queue_jobs(&mut jobs, new);
                    }
                    Err(e) => {
                        engine.fetch_failed();
                        failures += 1;
                        if failures % 30 == 1 {
                            tracing::warn!(system = %name, error = %e, failures, "alerts service not reachable");
                        }
                    }
                }
                let n = engine.active.iter().filter(|a| !a.message_type.eq_ignore_ascii_case("cancel") && !engine.areas_of(a).is_empty()).count();
                let st = engine.status();
                let state = if enc.is_none() { "no AMBE+2 encoder".to_string() } else if failures > 0 { "alerts service unreachable".to_string() } else { format!("{n} active alert{}", if n == 1 { "" } else { "s" }) };
                bump(&status, &name, |s| { s.state = state; s.clients = st; });
            },
            d = rx.recv() => match d {
                Some(d) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    engine.heard(&d, Instant::now());
                }
                None => return,
            },
            Some(r) = results.recv() => {
                tracing::info!(system = %name, area = %engine.area(r.area).name, exten = %engine.area(r.area).calls.get(r.call).map(|c| c.exten.as_str()).unwrap_or(""), result = %r.result, "weather alert call ended");
                engine.call_result(&r);
                let st = engine.status();
                bump(&status, &name, |s| s.clients = st);
            },
            m = made_rx.recv() => {
                making.0 = None;
                match m {
                    Some(Ok((_, frames))) if frames.is_empty() => {}
                    Some(Ok((area, frames))) => {
                        // A newer call for the same area replaces one not yet played.
                        ready.retain(|(a, _, _)| *a != area);
                        if ready.len() >= MAX_READY {
                            ready.pop_front();
                            tracing::warn!(system = %name, "weather calls backed up: oldest dropped");
                        }
                        ready.push_back((area, frames, Instant::now()));
                    }
                    Some(Err(e)) => tracing::error!(system = %name, error = %e, "weather alert not spoken"),
                    None => {}
                }
            },
            _ = tick.tick() => {
                let now = Instant::now();
                queue_jobs(&mut jobs, engine.tick(now));
                ready.retain(|(_, _, at)| now.duration_since(*at) < READY_MAX_AGE);
                // Make the next call's audio (one at a time: text-to-speech is heavy).
                if making.0.is_none() {
                    // Without an encoder only a new alert for an area with phones is worth speaking.
                    let wanted = |j: &Job| enc.is_some() || j.call;
                    while jobs.front().is_some_and(|j| !wanted(j)) {
                        jobs.pop_front();
                    }
                    if let Some(job) = jobs.pop_front() {
                        let (e, m, tx, a) = (enc.clone(), maker.clone(), made_tx.clone(), engine.area(job.area).clone());
                        making.0 = Some(tokio::spawn(async move {
                            let r = make(&m, &job, &a, e).await;
                            let _ = tx.send(r.map(|c| (job.area, c))).await;
                        }));
                    }
                }
                // Play: one call at a time, when its talkgroup is quiet, 60 ms per burst.
                if playing.is_none() && last_end.is_none_or(|t| now >= t + set.gap) {
                    if let Some(i) = ready.iter().position(|(area, _, _)| engine.quiet(*area, now)) {
                        let (_, frames, _) = ready.remove(i).expect("found");
                        playing = Some((frames.into(), now));
                        seq = 0;
                    }
                }
                if let Some((frames, next)) = &mut playing {
                    while now >= *next {
                        let Some(mut f) = frames.pop_front() else { break };
                        f.seq = seq;
                        seq = seq.wrapping_add(1);
                        if to_router.try_send(RouterMsg { system: name.clone(), frame: f, bridge: None, rssi_dbm: None }).is_err() {
                            bump(&status, &name, |s| s.dropped_queue_full += 1);
                        } else {
                            bump(&status, &name, |s| s.tx_packets += 1);
                        }
                        *next += crate::echo::BURST;
                    }
                    if frames.is_empty() {
                        playing = None;
                        last_end = Some(now);
                    }
                }
            },
            _ = shutdown.changed() => return,
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    #[test]
    fn weather_json_limits_response_size() {
        let accepted = ureq::Response::new(200, "OK", r#"{"name":"Example"}"#).unwrap();
        assert_eq!(super::bounded_json(accepted).unwrap()["name"], "Example");

        let large = format!(r#"{{"name":"{}"}}"#, "x".repeat(10 * 1024 * 1024));
        let response = ureq::Response::new(200, "OK", &large).unwrap();
        let error = super::bounded_json(response).unwrap_err();
        assert!(error.to_string().contains("response too big"));
    }

    use super::*;
    use serde_json::json;

    /// The shapes of a Nominatim search and an NWS point, as the services return them
    /// (abridged; the place is made up).
    #[test]
    fn places_and_zones_are_read() {
        let found = json!([
            {"place_id": 1, "lat": "35.3849", "lon": "-77.9928", "display_name": "Exampleton, Sample County, North Carolina, United States", "type": "city"},
            {"place_id": 2, "lat": 40.1, "lon": -74.2, "display_name": "Exampleton, New Jersey, United States"},
            {"place_id": 3, "display_name": "no coordinates"}
        ]);
        let p = parse_places(&found);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], ("Exampleton, Sample County, North Carolina, United States".to_string(), 35.3849, -77.9928));
        assert_eq!(p[1].1, 40.1);
        let point = json!({"properties": {
            "county": "https://api.weather.gov/zones/county/NCC999",
            "forecastZone": "https://api.weather.gov/zones/forecast/NCZ999",
            "relativeLocation": {"properties": {"city": "Exampleton", "state": "NC"}}
        }});
        let z = parse_point(&point).unwrap();
        assert_eq!((z.county_zone.as_str(), z.forecast_zone.as_str(), z.city.as_str(), z.state.as_str()), ("NCC999", "NCZ999", "Exampleton", "NC"));
        assert!(parse_point(&json!({"properties": {}})).is_none());
        assert!(parse_places(&json!({"error": "x"})).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<Alert> {
        parse_alerts(&serde_json::from_str(include_str!("../tests/fixtures/nws_alerts.json")).unwrap())
    }

    fn area(name: &str, zones: &[&str], tg: u32) -> WeatherArea {
        WeatherArea { name: name.into(), zones: zones.iter().map(|z| z.to_string()).collect(), tg, ts: 1, calls: vec![] }
    }

    #[test]
    fn status_names_the_zones_and_each_alert() {
        let mut e = Engine::new(vec![area("King County", &["WAC033", "WAC045"], 10), area("Dry County", &["WAC999"], 11)], "minor", 0, false, false, false);
        e.fetched(fixture(), Instant::now());
        let s = e.status();
        assert_eq!(s[0]["zones"], serde_json::json!(["WAC033", "WAC045"]));
        let a = &s[0]["alerts"][0];
        assert_eq!(a["event"], "Flood Warning");
        assert_eq!(a["severity"], "severe");
        assert_eq!(a["id"], fixture()[0].id.as_str());
        assert_eq!(a["headline"], fixture()[0].headline.as_str());
        assert_eq!(s[1]["alerts"], serde_json::json!([]));
    }

    #[test]
    fn parses_real_alerts() {
        let a = fixture();
        assert_eq!(a.len(), 3);
        assert_eq!((a[0].event.as_str(), a[0].severity, a[0].message_type.as_str()), ("Flood Warning", 3, "Alert"));
        assert_eq!(a[0].zones, ["WAC045"]);
        assert_eq!((a[1].severity, a[2].severity), (2, 1));
        assert!(a[0].until.as_deref().unwrap().starts_with("2026-12-11T21:00"));
    }

    #[test]
    fn speaks_times_and_text() {
        assert_eq!(spoken_time("2026-12-11T21:00:00-08:00").unwrap(), "Friday at 9 PM");
        assert_eq!(spoken_time("2026-12-09T12:00:00-05:00").unwrap(), "Wednesday at noon");
        assert_eq!(spoken_time("2026-12-10T00:00:00-05:00").unwrap(), "Thursday at midnight");
        assert_eq!(spoken_time("2024-02-29T06:30:00-05:00").unwrap(), "Thursday at 6:30 AM");
        let s = speakable("...FLOOD WARNING IN EFFECT...\n\n* WHAT...Minor flooding is\nforecast.\n\n* WHERE...Skokomish River at Potlatch.\n\nWinds 40 mph.", 1000);
        assert_eq!(s, "Flood warning in effect. Minor flooding is forecast. Affected area: Skokomish River at Potlatch. Winds 40 miles per hour.");
        let long = speakable(&"This is a sentence. ".repeat(100), 100);
        assert!(long.len() <= 100 && long.ends_with('.'), "{long}");
        let a = fixture();
        let t = announcement("Mason County", &a[0]);
        assert!(t.starts_with("Weather alert for Mason County. The National Weather Service has issued a Flood Warning, in effect until Friday at 9 PM."), "{t}");
        assert!(t.len() < MAX_TEXT + 120 && t.ends_with("This concludes the weather alert for Mason County."), "{t}");
        assert!(!t.contains('*') && !t.contains("...") && !t.contains('\n'));
    }

    #[test]
    fn reads_new_alerts_once_and_answers_key_ups() {
        let t0 = Instant::now();
        let mut e = Engine::new(vec![area("Mason County", &["WAC045"], 10), area("Bay Area", &["CAZ151", "CAZ006"], 11)], "moderate", 0, true, true, false);
        assert_eq!(e.zones(), ["CAZ006", "CAZ151", "WAC045"]);
        // Already active at start: not read.
        assert!(e.fetched(fixture(), t0).is_empty());
        // A new one is read, once, on its area's talkgroup; a minor one is not.
        let mut a = fixture();
        a[0].id.push_str("-new");
        a[2].id.push_str("-new");
        let jobs = e.fetched(a.clone(), t0);
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].area, jobs[0].tone), (0, true));
        assert!(e.fetched(a.clone(), t0).is_empty());
        // A key-up on TG 11 reads what is in effect there.
        let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, 11, 3_100_001), 1, false, 99);
        e.heard(&b.header(), t0);
        e.heard(&b.voice(&[[0; 9]; 3]), t0 + Duration::from_millis(60));
        assert!(e.tick(t0 + Duration::from_millis(500)).is_empty());
        let jobs = e.tick(t0 + Duration::from_millis(1300));
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].text, "1 weather alert is in effect for Bay Area. Dense Fog Advisory, in effect until Thursday at noon.");
        assert!(!e.quiet(1, t0 + Duration::from_millis(1300)) && e.quiet(0, t0));
        // Not again within 30 s.
        e.heard(&b.voice(&[[0; 9]; 3]), t0 + Duration::from_secs(5));
        assert!(e.tick(t0 + Duration::from_secs(10)).is_empty());
        // Nothing in effect, and the service unreachable.
        let mut e = Engine::new(vec![area("Mason County", &["WAC045"], 10)], "severe", 0, true, true, false);
        let req = |e: &mut Engine, at: Duration| {
            let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, 10, 1), 1, false, at.as_millis() as u32);
            e.heard(&b.header(), t0 + at);
            e.tick(t0 + at + Duration::from_secs(2)).pop().unwrap().text
        };
        assert_eq!(req(&mut e, Duration::ZERO), "Weather alert information for Mason County is not available right now.");
        e.fetched(vec![], t0);
        assert_eq!(req(&mut e, Duration::from_secs(60)), "There are no weather alerts in effect for Mason County.");
    }

    #[test]
    fn only_new_alerts_call_phones() {
        let t0 = Instant::now();
        let mut a = area("Mason County", &["WAC045"], 10);
        a.calls.push(olu_config::WeatherCall {
            system: "PBX".into(), trunk: "office".into(), exten: "8000".into(),
            kind: olu_config::WeatherCallKind::Page, ring_secs: None, plays: None,
        });
        let mut e = Engine::new(vec![a], "moderate", 30, true, true, false);
        assert!(e.fetched(fixture(), t0).is_empty(), "nothing at start");
        let mut a = fixture();
        a[0].id.push_str("-new");
        let jobs = e.fetched(a, t0);
        assert!(!jobs.is_empty() && jobs.iter().all(|j| j.call), "a new alert calls");
        let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, 10, 3_100_001), 1, false, 7);
        e.heard(&b.header(), t0);
        let req = e.tick(t0 + Duration::from_secs(2));
        assert_eq!(req.len(), 1);
        assert!(!req[0].call, "a key-up summary does not call");
        let rep = e.tick(t0 + Duration::from_secs(31 * 60));
        assert!(!rep.is_empty() && rep.iter().all(|j| !j.call), "a repeat does not call");
    }

    #[test]
    fn status_shows_each_calls_last_result() {
        let mut a = area("Mason County", &["WAC045"], 10);
        a.calls.push(olu_config::WeatherCall { system: "PBX".into(), trunk: "office".into(), exten: "8000".into(), kind: olu_config::WeatherCallKind::Page, ring_secs: None, plays: None });
        let mut e = Engine::new(vec![a], "moderate", 0, true, true, false);
        assert_eq!(e.status()[0]["calls"], serde_json::json!([{ "exten": "8000", "kind": "page", "last": null }]));
        e.call_result(&CallResult { area: 0, call: 0, at_ms: 5, result: "answered".into() });
        assert_eq!(e.status()[0]["calls"][0]["last"], serde_json::json!({ "at_unix_ms": 5, "result": "answered" }));
        // An area without calls has none listed.
        let e = Engine::new(vec![area("Bay Area", &["CAZ006"], 11)], "moderate", 0, true, true, false);
        assert_eq!(e.status()[0]["calls"], serde_json::json!([]));
    }

    #[test]
    fn repeats_and_start_announcements() {
        let t0 = Instant::now();
        let mut e = Engine::new(vec![area("Mason County", &["WAC045"], 10)], "severe", 30, false, false, true);
        assert_eq!(e.fetched(fixture(), t0).len(), 1);
        assert!(e.tick(t0 + Duration::from_secs(29 * 60)).is_empty());
        let r = e.tick(t0 + Duration::from_secs(30 * 60));
        assert_eq!(r.len(), 1);
        assert!(!r[0].tone);
        assert!(e.tick(t0 + Duration::from_secs(31 * 60)).is_empty());
    }

    #[test]
    fn audio_helpers() {
        // 1 kHz at 22.05 kHz -> 8 kHz keeps the tone; 5 kHz (above the band) is removed.
        let tone = |f: f64| (0..22050).map(|i| ((2.0 * std::f64::consts::PI * f * i as f64 / 22050.0).sin() * 10000.0) as i16).collect::<Vec<_>>();
        let rms = |x: &[i16]| (x[200..x.len() - 200].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / (x.len() - 400) as f64).sqrt();
        let a = resample(&tone(1000.0), 22050);
        assert!((a.len() as i64 - 8000).abs() <= 1);
        assert!((rms(&a) - 7071.0).abs() < 400.0, "{}", rms(&a));
        assert!(rms(&resample(&tone(5000.0), 22050)) < 300.0);
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0".to_vec();
        wav.extend([1, 0, 2, 0]);
        assert_eq!(pcm_of(&wav, 22050).unwrap(), (8000, vec![1, 2]));
        assert_eq!(pcm_of(&[3, 0, 4, 0], 16000).unwrap(), (16000, vec![3, 4]));
        assert_eq!(attention_tone().len(), 10_400);
        assert_eq!(normalise(vec![100, -200]).iter().map(|v| v.abs()).max(), Some(13_000));
    }

    use super::tests_fake::Fake;

    #[test]
    fn a_call_is_a_header_whole_bursts_and_a_terminator() {
        let c = dmr_call(&mut Fake, &vec![0; 1000], 10, true, 3_134_191).unwrap();
        // 1000 samples -> 1440 + 480 silence = 4 bursts.
        assert_eq!(c.len(), 6);
        assert!(c[0].is_voice_header() && c[5].is_terminator());
        assert!(c.iter().all(|d| d.dst == 10 && d.src == 3_134_191 && d.slot() == olu_core::Slot::Two && d.stream_id == c[0].stream_id));
        assert_eq!(olu_dmr::burst::classify(&c[0]), olu_dmr::burst::Burst::Header(Some(Lc::new(LC_OPT_GROUP, 10, 3_134_191))));
    }
}

#[cfg(test)]
mod tests_fake {
    use olu_codec::{Encoder, Profile};

    pub struct Fake;
    impl Encoder for Fake {
        fn profile(&self) -> Profile {
            Profile::Ambe2
        }
        fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, olu_codec::CodecError> {
            assert_eq!(pcm.len(), 160);
            Ok(vec![0x55; 7])
        }
    }
}

#[cfg(test)]
mod tts_limit_tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into()]
    }

    fn wav(tag: u16, rate: u32) -> Vec<u8> {
        let data = vec![0u8; 2 * 16000];
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        b
    }

    #[test]
    fn wav_format_and_rate_are_checked() {
        assert!(pcm_of(&wav(1, 16000), 22050).is_ok());
        let e = pcm_of(&wav(3, 16000), 22050).unwrap_err().to_string();
        assert!(e.contains("PCM"), "{e}");
        let e = pcm_of(&wav(1, 10), 22050).unwrap_err().to_string();
        assert!(e.contains("outside"), "{e}");
    }

    fn job(call: bool) -> Job {
        Job { area: 0, text: "Test alert.".into(), tone: false, call }
    }

    fn wx_area() -> WeatherArea {
        let call = olu_config::WeatherCall { system: "PBX".into(), trunk: "office".into(), exten: "8000".into(), kind: olu_config::WeatherCallKind::Page, ring_secs: None, plays: None };
        WeatherArea { name: "Test County".into(), zones: vec!["WAC045".into()], tg: 10, ts: 1, calls: vec![call] }
    }

    /// Speech is a second of silence at 8 kHz.
    fn maker(pages: crate::pages::Pages) -> (Make, mpsc::Receiver<CallResult>) {
        let (tx, rx) = mpsc::channel(8);
        (Make { system: "WX".into(), tts: sh("head -c 16000 /dev/zero"), rate: 8000, radio_id: 3_100_001, pages, results: tx }, rx)
    }

    fn fake() -> Option<Enc> {
        Some(std::sync::Arc::new(std::sync::Mutex::new(Box::new(super::tests_fake::Fake) as Box<dyn Encoder>)))
    }

    #[tokio::test]
    async fn phones_get_alerts_without_an_encoder() {
        let pages = crate::pages::Pages::default();
        let (tx, mut rx) = mpsc::channel(4);
        pages.register("PBX", tx);
        let (m, _results) = maker(pages);
        let frames = make(&m, &job(true), &wx_area(), None).await.unwrap();
        assert!(frames.is_empty(), "no DMR without an encoder");
        let r = rx.try_recv().expect("a call asked for");
        assert_eq!((r.trunk.as_str(), r.exten.as_str(), r.label.as_str(), r.plays, r.kind), ("office", "8000", "Test County", 1, olu_config::WeatherCallKind::Page));
        assert_eq!((r.pcm.len(), r.ring), (8000, Duration::from_secs(45)));
    }

    #[tokio::test]
    async fn missing_pbx_system_does_not_stop_dmr() {
        let (m, mut results) = maker(crate::pages::Pages::default());
        let frames = make(&m, &job(true), &wx_area(), fake()).await.unwrap();
        assert!(frames[0].is_voice_header() && frames.last().unwrap().is_terminator());
        let r = results.try_recv().expect("the failure is reported");
        assert_eq!((r.area, r.call), (0, 0));
        assert!(r.result.contains("not running"), "{}", r.result);
    }

    #[tokio::test]
    async fn summaries_do_not_call_phones() {
        let pages = crate::pages::Pages::default();
        let (tx, mut rx) = mpsc::channel(4);
        pages.register("PBX", tx);
        let (m, _results) = maker(pages);
        assert!(!make(&m, &job(false), &wx_area(), fake()).await.unwrap().is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn command_that_does_not_read_the_text() {
        // More text than a pipe holds, so the write fails for certain.
        let cmd = ["sh", "-c", "exec <&-; head -c 44100 /dev/zero | tr '\\0' a"].map(String::from);
        assert!(!speak(&cmd, 22050, &"word ".repeat(40_000)).await.unwrap().is_empty());
        let cmd = ["sh", "-c", "exec <&-; exit 3"].map(String::from);
        assert!(speak(&cmd, 22050, &"word ".repeat(40_000)).await.is_err());
    }

    #[tokio::test]
    async fn empty_command_is_an_error_not_a_panic() {
        assert!(speak(&[], 22050, "hello").await.is_err());
    }

    #[tokio::test]
    async fn oversized_output_is_refused() {
        let e = speak(&sh("head -c 20000000 /dev/zero"), 22050, "hello").await.unwrap_err().to_string();
        assert!(e.contains("MiB"), "{e}");
    }

    #[tokio::test]
    async fn cancelling_the_job_kills_the_process() {
        // A unique duration marks this test's process (no shell in between to leave behind).
        let marker = format!("sleep 61.{}", std::process::id());
        let cmd: Vec<String> = marker.split(' ').map(String::from).collect();
        let job = MakeTask(Some(tokio::spawn(async move {
            let _ = speak(&cmd, 22050, "hello").await;
        })));
        let running = || std::process::Command::new("pgrep").args(["-f", &marker]).output().map(|o| o.status.success()).unwrap_or(false);
        for _ in 0..50 {
            if running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(running(), "the fake text-to-speech started");
        drop(job);
        let mut gone = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if !running() {
                gone = true;
                break;
            }
        }
        assert!(gone, "the text-to-speech process outlived its job");
    }

    #[test]
    fn distinct_pbx_alerts_are_kept_ahead_of_summaries() {
        let job = |text: &str, call| Job { area: 0, text: text.into(), tone: false, call };
        let mut q = VecDeque::new();
        queue_jobs(&mut q, vec![job("old summary", false), job("first alert", true), job("second alert", true)]);
        queue_jobs(&mut q, vec![job("new summary", false)]);
        assert_eq!(q.iter().map(|j| j.text.as_str()).collect::<Vec<_>>(), ["first alert", "second alert"]);
    }

    #[test]
    fn jobs_keep_the_newest_per_area_and_a_cap() {
        let j = |area, text: &str| Job { area, text: text.into(), tone: false, call: false };
        let mut q = VecDeque::new();
        queue_jobs(&mut q, vec![j(0, "old"), j(1, "b"), j(0, "new")]);
        assert_eq!(q.iter().map(|x| (x.area, x.text.as_str())).collect::<Vec<_>>(), vec![(1, "b"), (0, "new")]);
        queue_jobs(&mut q, (2..20).map(|a| j(a, "x")).collect());
        assert_eq!(q.len(), MAX_JOBS);
        assert_eq!(q.back().unwrap().area, 19);
    }
}
