//! Live state shared between the protocol tasks and the API.

use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;
use tokio::sync::broadcast;

pub const LAST_HEARD_CAP: usize = 200;

#[derive(Debug, Clone, Serialize, Default)]
pub struct PeerSummary {
    pub peer_id: u32,
    pub callsign: String,
    pub address: String,
    pub state: String,
    pub pings_received: u64,
    /// When it finished logging in, on a DMR master.
    #[serde(skip)]
    pub connected_at: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SystemStatus {
    pub mode: String,
    pub listen: String,
    pub state: String,
    pub peers: Vec<PeerSummary>,
    pub rx_packets: u64,
    pub tx_packets: u64,
    /// Packets that did not parse or authenticate.
    pub dropped_malformed: u64,
    /// OpenBridge frames refused by the talkgroup, subscriber or slot rules.
    pub dropped_filtered: u64,
    pub dropped_queue_full: u64,
    /// Frames for a receiver that had gone (stopping or failed).
    pub dropped_queue_closed: u64,
    /// Cross bridges: audio that waited too long in the queue to be worth playing.
    pub dropped_late: u64,
    /// Packets from addresses the system's allow/deny lists refuse.
    pub dropped_denied: u64,
    /// Packets over the per-source rate limit.
    pub dropped_rate_limited: u64,
    /// Linked clients of an M17, YSF, D-STAR, NXDN or P25 reflector, or the calls of an IAX2 system.
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub clients: serde_json::Value,
    /// An AllStar hub: its node and the nodes linked to it.
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub hub: serde_json::Value,
    /// An EchoLink node: its directory login, stations and counters.
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub echolink: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LastHeard {
    pub time_unix_ms: u128,
    /// "dmr", "m17", "ysf", "dstar", "nxdn", "p25", "analog" (USRP and IAX2) or "echolink".
    pub protocol: &'static str,
    pub system: String,
    /// DMR IDs (0 for M17).
    pub src: u32,
    pub dst: u32,
    /// M17 callsigns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src_callsign: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dst_callsign: Option<String>,
    /// The caller's first name, where the callsign list knows the radio ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<char>,
    pub slot: u8,
    pub call_type: String,
    pub stream_id: u32,
    pub duration_ms: Option<u64>,
    /// How strongly the repeater or hotspot received the caller, in dBm: the last second while the
    /// call is on air, then its average. Only DMR repeaters and hotspots that measure it send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi_dbm: Option<i16>,
}

/// Something that happened, for the API's event stream.
#[derive(Debug, Clone, Serialize)]
pub struct ApiEvent {
    /// Increasing; a gap means the listener fell behind and missed events.
    pub seq: u64,
    pub time_unix_ms: u128,
    /// "call_start", "call_signal", "call_end", "log", "audit", "config", "systems".
    pub kind: &'static str,
    pub data: serde_json::Value,
}

/// Fan-out of [`ApiEvent`]s. Slow listeners lose the oldest events, never block the sender.
#[derive(Debug, Clone)]
pub struct Bus {
    tx: broadcast::Sender<Arc<ApiEvent>>,
    seq: Arc<AtomicU64>,
}

impl Default for Bus {
    fn default() -> Bus {
        Bus { tx: broadcast::channel(1024).0, seq: Arc::new(AtomicU64::new(0)) }
    }
}

impl Bus {
    pub fn emit(&self, kind: &'static str, data: serde_json::Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.tx.send(Arc::new(ApiEvent { seq, time_unix_ms: now_ms(), kind, data }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<ApiEvent>> {
        self.tx.subscribe()
    }
}

/// Where a station last said it was.
#[derive(Debug, Clone, Serialize)]
pub struct Heard {
    pub callsign: String,
    pub mode: &'static str,
    pub latitude: f64,
    pub longitude: f64,
    /// From the APRS symbol tables.
    pub symbol: char,
    pub time_unix_ms: u128,
}

#[derive(Debug, Default, Serialize)]
pub struct Status {
    pub systems: BTreeMap<String, SystemStatus>,
    pub last_heard: VecDeque<LastHeard>,
    /// Stations for the map (global.dprs.show_on_map); only logged-in users see them.
    #[serde(skip)]
    pub positions: Vec<Heard>,
    pub bridges: serde_json::Value,
    /// Same-mode bridges by protocol ("m17", "ysf", "dstar", "nxdn", "p25", "analog").
    pub pass_bridges: BTreeMap<&'static str, serde_json::Value>,
    #[serde(skip)]
    pub bus: Bus,
    /// Callsigns for radio IDs (empty unless global.callsign_lookup).
    #[serde(skip)]
    pub callsigns: Arc<crate::callsigns::Directory>,
    /// Callsigns for NXDN radio IDs (loaded only for NXDN position sources).
    #[serde(skip)]
    pub nxdn_callsigns: Arc<crate::callsigns::Directory>,
    /// Per cross bridge ("xc:NAME"): (output stream ID, real speaker) for calls sent under the
    /// bridge's identity, so last heard shows who is really talking.
    #[serde(skip)]
    pub xc_labels: BTreeMap<String, Vec<(u32, String)>>,
    /// Announcements (kept in data_dir; empty and unsaveable without one).
    #[serde(skip)]
    pub announce: Arc<crate::announce::Store>,
    /// Sockets and protocol state handed from stopping systems to their successors.
    #[serde(skip)]
    pub handover: Arc<crate::handover::Handover>,
    /// The running `iax2` systems that place calls to a PBX on request.
    #[serde(skip)]
    pub pages: crate::pages::Pages,
}

pub type Shared = Arc<RwLock<Status>>;

pub fn now_ms() -> u128 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

impl Status {
    pub fn push_heard(&mut self, mut h: LastHeard) {
        let label = self.xc_labels.get(&h.system).and_then(|v| v.iter().find(|(s, _)| *s == h.stream_id)).map(|(_, l)| l.clone());
        if let Some(l) = label {
            h.src_callsign = Some(l);
            h.src_name = None;
        } else {
            self.name_caller(&mut h);
        }
        if self.last_heard.len() >= LAST_HEARD_CAP {
            self.last_heard.pop_back();
        }
        self.bus.emit("call_start", serde_json::to_value(&h).unwrap_or_default());
        self.last_heard.push_front(h);
    }

    /// The caller's callsign and name from the radio ID lists.
    fn name_caller(&self, h: &mut LastHeard) {
        if h.src_callsign.is_none() && h.src != 0 && matches!(h.protocol, "dmr" | "p25") {
            if let Some((call, name)) = self.callsigns.lookup(h.src) {
                h.src_callsign = Some(call);
                h.src_name = Some(name).filter(|n| !n.is_empty());
            }
        }
        // NXDN IDs have their own list; the ID comes as `src` or as a number in place of a callsign.
        if h.protocol == "nxdn" {
            let id = if h.src != 0 { Some(h.src) } else { h.src_callsign.as_deref().and_then(|c| c.trim().parse().ok()) };
            if let Some((call, name)) = id.filter(|&id| id != 0).and_then(|id| self.nxdn_callsigns.lookup(id).map(|v| (id, v))).map(|(id, (c, n))| {
                h.src = id;
                (c, n)
            }) {
                h.src_callsign = Some(call);
                h.src_name = Some(name).filter(|n| !n.is_empty());
            }
        }
    }

    /// How strongly a DMR call on air is being received.
    pub fn signal(&mut self, system: &str, stream_id: u32, rssi_dbm: i16) {
        if let Some(h) = self.last_heard.iter_mut().find(|h| h.protocol == "dmr" && h.stream_id == stream_id && h.system == system && h.duration_ms.is_none()) {
            if h.rssi_dbm != Some(rssi_dbm) {
                h.rssi_dbm = Some(rssi_dbm);
                self.bus.emit("call_signal", serde_json::json!({ "protocol": "dmr", "system": system, "stream_id": stream_id, "rssi_dbm": rssi_dbm }));
            }
        }
    }

    /// A call ended: record its length.
    pub fn end_heard(&mut self, protocol: &str, system: &str, stream_id: u32, duration_ms: u64) {
        if let Some(h) = self.last_heard.iter_mut().find(|h| h.protocol == protocol && h.stream_id == stream_id && h.system == system) {
            h.duration_ms = Some(duration_ms);
            let v = serde_json::to_value(&*h).unwrap_or_default();
            self.bus.emit("call_end", v);
        }
    }
}

/// Recent calls kept across restarts, as JSON in `global.data_dir`.
pub mod persist {
    use super::{LastHeard, Shared};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const FILE: &str = "lastheard.json";
    const EVERY: Duration = Duration::from_secs(15);
    const PROTOCOLS: [&str; 8] = ["dmr", "m17", "ysf", "dstar", "nxdn", "p25", "analog", "echolink"];

    pub fn path(dir: &Path) -> PathBuf {
        dir.join(FILE)
    }

    /// The kept calls, newest first. Calls that were on air when olud stopped are marked ended.
    pub fn load(p: &Path) -> Vec<LastHeard> {
        let Ok(text) = std::fs::read_to_string(p) else { return vec![] };
        let Ok(serde_json::Value::Array(v)) = serde_json::from_str(&text) else { return vec![] };
        let s = |x: &serde_json::Value, k: &str| x[k].as_str().map(str::to_string);
        let n = |x: &serde_json::Value, k: &str| x[k].as_u64().unwrap_or(0);
        v.iter()
            .filter_map(|x| {
                let protocol = PROTOCOLS.iter().find(|p| Some(**p) == x["protocol"].as_str())?;
                Some(LastHeard {
                    time_unix_ms: u128::from(n(x, "time_unix_ms")),
                    protocol,
                    system: s(x, "system")?,
                    src: n(x, "src") as u32,
                    dst: n(x, "dst") as u32,
                    src_callsign: s(x, "src_callsign"),
                    dst_callsign: s(x, "dst_callsign"),
                    src_name: s(x, "src_name"),
                    module: s(x, "module").and_then(|m| m.chars().next()),
                    slot: n(x, "slot") as u8,
                    call_type: s(x, "call_type").unwrap_or_default(),
                    stream_id: n(x, "stream_id") as u32,
                    duration_ms: Some(x["duration_ms"].as_u64().unwrap_or(0)),
                    rssi_dbm: x["rssi_dbm"].as_i64().and_then(|r| i16::try_from(r).ok()),
                })
            })
            .take(super::LAST_HEARD_CAP)
            .collect()
    }

    fn save(p: &Path, text: &str) {
        let tmp = p.with_extension("json.part");
        if let Err(e) = crate::callsigns::write_private(&tmp, text.as_bytes()).and_then(|_| std::fs::rename(&tmp, p)) {
            tracing::warn!(file = %p.display(), error = %e, "recent calls not saved");
        }
    }

    /// Saves the recent calls when they change (checked every 15 s) and once more on stop.
    pub fn task(p: PathBuf, status: Shared, mut stop: tokio::sync::watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut last = String::new();
            let mut tick = tokio::time::interval(EVERY);
            loop {
                let stopping = tokio::select! {
                    _ = tick.tick() => false,
                    _ = stop.changed() => true,
                };
                let text = serde_json::to_string(&status.read().expect("status lock").last_heard).unwrap_or_default();
                if text != last {
                    let (p2, t2) = (p.clone(), text.clone());
                    let _ = tokio::task::spawn_blocking(move || save(&p2, &t2)).await;
                    last = text;
                }
                if stopping {
                    return;
                }
            }
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// NXDN callers are named from the NXDN ID list (not the DMR one), whether the ID comes
    /// as `src` or as a number in place of a callsign; unknown IDs stay as they are.
    #[test]
    fn nxdn_callers_are_named_from_the_nxdn_list() {
        let mut st = Status::default();
        st.callsigns.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n34086,W0DMR,Dee\n"));
        st.nxdn_callsigns.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n34086,KC2VRJ,Paul\n"));
        let call = |src: u32, cs: Option<&str>| LastHeard { protocol: "nxdn", system: "xc:NC440".into(), src, src_callsign: cs.map(str::to_string), ..Default::default() };
        st.push_heard(call(0, Some("34086")));
        st.push_heard(call(34086, None));
        st.push_heard(call(0, Some("40000")));
        let h: Vec<_> = st.last_heard.iter().rev().map(|h| (h.src, h.src_callsign.clone(), h.src_name.clone())).collect();
        let paul = (34086, Some("KC2VRJ".to_string()), Some("Paul".to_string()));
        assert_eq!(h, [paul.clone(), paul, (0, Some("40000".to_string()), None)]);
    }

    /// A cross bridge's call sent under the bridge's own IDs shows the real speaker.
    #[test]
    fn cross_bridge_calls_show_the_real_speaker() {
        let mut st = Status::default();
        st.callsigns.replace(crate::callsigns::parse("RADIO_ID,CALLSIGN,FIRST_NAME\n3134086,KC2VRJ,Paul\n"));
        st.xc_labels.insert("xc:NC440".into(), vec![(7, "AllStar 42235".into())]);
        let call = |stream_id: u32| LastHeard { protocol: "dmr", system: "xc:NC440".into(), src: 3134086, stream_id, ..Default::default() };
        st.push_heard(call(7));
        st.push_heard(call(8));
        let h: Vec<_> = st.last_heard.iter().rev().map(|h| (h.src_callsign.clone(), h.src_name.clone())).collect();
        assert_eq!(h, [(Some("AllStar 42235".to_string()), None), (Some("KC2VRJ".to_string()), Some("Paul".to_string()))]);
    }
}
