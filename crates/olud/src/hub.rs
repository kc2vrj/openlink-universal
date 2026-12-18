//! AllStar hub pieces: mixing linked nodes' audio (each hears the others, never itself), the
//! link list sent to linked nodes, and the control handle the web page uses to link and unlink.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use tokio::sync::mpsc;

/// The mixer's name for the hub's bridge (audio from and to the rest of OLU).
pub(crate) const BRIDGE: &str = "@bridge";
const FRAME_BYTES: usize = olu_core::PCM_FRAME_BYTES;

/// One 20 ms tick of audio from each talking source. Each listener gets the sum of the other
/// sources; with one other source, its frame unchanged.
#[derive(Default)]
pub(crate) struct Mixer {
    frames: BTreeMap<String, Vec<u8>>,
}

impl Mixer {
    /// `src`'s frame for this tick (16-bit little-endian PCM, one frame); the last one counts.
    pub(crate) fn put(&mut self, src: &str, pcm: &[u8]) {
        if pcm.len() == FRAME_BYTES {
            self.frames.insert(src.to_string(), pcm.to_vec());
        }
    }

    /// What `dst` hears this tick, if anyone else spoke.
    pub(crate) fn take_for(&self, dst: &str) -> Option<Vec<u8>> {
        let mut others = self.frames.iter().filter(|(k, _)| k.as_str() != dst).map(|(_, v)| v);
        let first = others.next()?;
        let rest: Vec<&Vec<u8>> = others.collect();
        if rest.is_empty() {
            return Some(first.clone());
        }
        let mut sum: Vec<i32> = first.chunks_exact(2).map(|c| i32::from(i16::from_le_bytes([c[0], c[1]]))).collect();
        for f in rest {
            for (acc, c) in sum.iter_mut().zip(f.chunks_exact(2)) {
                *acc += i32::from(i16::from_le_bytes([c[0], c[1]]));
            }
        }
        Some(sum.into_iter().flat_map(|v| (v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16).to_le_bytes()).collect())
    }

    /// Who spoke this tick.
    pub(crate) fn talkers(&self) -> Vec<String> {
        self.frames.keys().cloned().collect()
    }

    pub(crate) fn end_tick(&mut self) {
        self.frames.clear();
    }
}

/// The `L` text for linked nodes: each of our nodes (`T` linked, `C` still connecting), each
/// followed by the nodes it reported linked to it (`nested`: its `L` text without the `L `),
/// leaving out us and nodes listed already.
pub(crate) fn link_list(me: &str, nodes: &[(String, bool)], nested: &BTreeMap<String, String>) -> String {
    let mut seen: HashSet<&str> = nodes.iter().map(|(n, _)| n.as_str()).collect();
    seen.insert(me);
    let mut out: Vec<String> = Vec::new();
    for (n, up) in nodes {
        out.push(format!("{}{n}", if *up { 'T' } else { 'C' }));
        for e in nested.get(n).map(|s| s.split(',')).into_iter().flatten().map(str::trim) {
            let num = e.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) || !seen.insert(num) {
                continue;
            }
            out.push(e.to_string());
        }
    }
    format!("L {}", out.join(","))
}

/// The answer to a key query from `src`: whether we are keyed, and seconds since we last were.
pub(crate) fn key_reply(src: &str, me: &str, keyed: bool, secs: u64) -> String {
    format!("K {src} {me} {} {secs}", u8::from(keyed))
}

/// The node asking, if `text` is a key query (`K? * <node> 0 0`).
pub(crate) fn key_query(text: &str) -> Option<String> {
    let mut w = text.split_whitespace();
    (w.next()? == "K?").then_some(())?;
    w.next()?;
    w.next().map(str::to_string)
}

/// A text the hub answers or keeps: a link list, or a key query.
pub(crate) fn is_hub_text(text: &str) -> bool {
    text == "L" || text.starts_with("L ") || key_query(text).is_some()
}

/// Asked of a running hub by the web page.
#[derive(Debug)]
pub(crate) enum HubCmd {
    Link(String),
    Unlink(String),
    /// The configuration's permanent links changed (applied without a restart).
    SetLinks(Vec<String>),
}

static CONTROLS: Mutex<Option<HashMap<String, mpsc::UnboundedSender<HubCmd>>>> = Mutex::new(None);

pub(crate) fn register_control(system: &str, tx: mpsc::UnboundedSender<HubCmd>) {
    CONTROLS.lock().expect("hub controls").get_or_insert_with(HashMap::new).insert(system.to_string(), tx);
}

/// Removes `system`'s control if it is still `tx` (a successor may have registered its own).
pub(crate) fn unregister_control(system: &str, tx: &mpsc::UnboundedSender<HubCmd>) {
    if let Some(m) = CONTROLS.lock().expect("hub controls").as_mut() {
        if m.get(system).is_some_and(|t| t.same_channel(tx)) {
            m.remove(system);
        }
    }
}

/// The running hub `system`'s control, if there is one.
pub(crate) fn control(system: &str) -> Option<mpsc::UnboundedSender<HubCmd>> {
    CONTROLS.lock().expect("hub controls").as_ref().and_then(|m| m.get(system)).filter(|t| !t.is_closed()).cloned()
}

// ----- The running hub -----

use olu_core::PcmFrame;
use olu_iax2::{CallState, Endpoint, Output};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// A source that sent nothing for this long has stopped talking (its end frame was lost).
const QUIET: Duration = Duration::from_millis(500);
/// Frames kept per source while waiting for the next tick; more means it runs fast.
const QUEUE_FRAMES: usize = 5;
/// The link list is sent on every change, and at least this often.
const LIST_EVERY: Duration = Duration::from_secs(30);
/// How often a permanent link that is down is looked up again (its address may have changed).
const RELOOK_EVERY: Duration = Duration::from_secs(60);
/// Callers checked at once; more are refused (they retry) rather than queued.
const MAX_LOOKUPS: usize = 16;
/// How often linked nodes are checked for a link through another AllStar system here.
const LOOP_CHECK_EVERY: Duration = Duration::from_secs(1);

/// A hub system's settings.
#[derive(Debug, Clone)]
pub(crate) struct Setup {
    pub node: String,
    pub deny: Vec<String>,
    pub verify_ip: bool,
    /// `NODE` or `NODE@host:port`.
    pub links: Vec<String>,
}

pub(crate) enum HubEvt {
    Verified { from: SocketAddr, src_call: u16, result: Result<(), String> },
    Located { node: String, result: Result<SocketAddr, String> },
}

pub(crate) enum HubIn {
    Evt(HubEvt),
    Cmd(HubCmd),
}

/// Where `link` (`NODE` or `NODE@host:port`) is.
async fn locate(link: &str) -> (String, Result<SocketAddr, String>) {
    match link.split_once('@') {
        Some((n, at)) => {
            let r = tokio::net::lookup_host(at).await.map_err(|e| format!("{at}: {e}")).and_then(|mut a| a.next().ok_or_else(|| format!("{at}: no address")));
            (n.to_string(), r)
        }
        None => (link.to_string(), crate::nodedns::lookup(link).await),
    }
}

/// The hub side of an AllStar system task: verification, mixing, link lists, and control.
pub(crate) struct HubRun {
    system: String,
    setup: Setup,
    evt_tx: mpsc::UnboundedSender<HubEvt>,
    evt_rx: mpsc::UnboundedReceiver<HubEvt>,
    cmd_rx: mpsc::UnboundedReceiver<HubCmd>,
    /// Ours in the control registry (to remove only ours when dropped).
    cmd_tx: mpsc::UnboundedSender<HubCmd>,
    /// Frames waiting per source (a node, or `BRIDGE`).
    queues: HashMap<String, VecDeque<Vec<u8>>>,
    /// Sources talking, and when they last sent.
    active: HashMap<String, Instant>,
    /// Sources that sent their end frame: done once their queue is empty.
    ending: HashSet<String>,
    mixer: Mixer,
    /// Destinations we are sending to: stream id, and who it is heard from.
    sending: HashMap<String, (u32, String)>,
    /// What each linked node reported linked to it (its `L` text, without the `L `).
    nested: BTreeMap<String, String>,
    /// The membership last announced, and when.
    announced: Vec<(String, bool)>,
    announced_at: Option<Instant>,
    /// Linked nodes since (unix ms).
    since: HashMap<String, u64>,
    /// When we last sent audio to any node.
    keyed_at: Option<Instant>,
    /// Permanent links by node, and when to look a down one up again.
    permanent: Vec<(String, String)>,
    /// Nodes asked for from the web page whose lookup has not come back (a disconnect
    /// meanwhile withdraws the request).
    wanted: HashSet<String>,
    relook_at: Instant,
    /// Status as last published.
    published: serde_json::Value,
    status: crate::status::Shared,
    lookups: std::sync::Arc<tokio::sync::Semaphore>,
    loop_check_at: Instant,
}

impl Drop for HubRun {
    fn drop(&mut self) {
        unregister_control(&self.system, &self.cmd_tx);
    }
}

impl HubRun {
    pub(crate) fn new(system: &str, setup: Setup, status: crate::status::Shared) -> HubRun {
        let (evt_tx, evt_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        register_control(system, cmd_tx.clone());
        let permanent = setup.links.iter().map(|l| (l.split('@').next().unwrap_or(l).to_string(), l.clone())).collect();
        let h = HubRun {
            system: system.to_string(),
            setup,
            evt_tx,
            evt_rx,
            cmd_rx,
            cmd_tx,
            queues: HashMap::new(),
            active: HashMap::new(),
            ending: HashSet::new(),
            mixer: Mixer::default(),
            sending: HashMap::new(),
            nested: BTreeMap::new(),
            announced: Vec::new(),
            announced_at: None,
            since: HashMap::new(),
            keyed_at: None,
            permanent,
            wanted: HashSet::new(),
            relook_at: Instant::now() + RELOOK_EVERY,
            published: serde_json::Value::Null,
            status,
            lookups: std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_LOOKUPS)),
            loop_check_at: Instant::now(),
        };
        for (_, l) in &h.permanent {
            h.look_up(l.clone());
        }
        h
    }

    fn look_up(&self, link: String) {
        let tx = self.evt_tx.clone();
        tokio::spawn(async move {
            let (node, result) = locate(&link).await;
            let _ = tx.send(HubEvt::Located { node, result });
        });
    }

    pub(crate) async fn next(&mut self) -> HubIn {
        tokio::select! {
            Some(e) = self.evt_rx.recv() => HubIn::Evt(e),
            Some(c) = self.cmd_rx.recv() => HubIn::Cmd(c),
            else => std::future::pending().await,
        }
    }

    /// A caller says it is `node`: refuse it, accept it, or check its address first.
    pub(crate) fn verify(&self, ep: &mut Endpoint, from: SocketAddr, src_call: u16, node: String, now: Instant) -> Vec<Output> {
        if self.setup.deny.contains(&node) {
            return ep.verified(from, src_call, Err(format!("node {node} is not allowed")), now);
        }
        if let Some(other) = linked_elsewhere(&self.status, &self.system, &node) {
            return ep.verified(from, src_call, Err(format!("node {node} is already linked through {other}")), now);
        }
        if !self.setup.verify_ip {
            return ep.verified(from, src_call, Ok(()), now);
        }
        let Ok(permit) = self.lookups.clone().try_acquire_owned() else {
            return ep.verified(from, src_call, Err("busy checking other nodes; try again".into()), now);
        };
        let tx = self.evt_tx.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result = match crate::nodedns::lookup(&node).await {
                Ok(a) if same_ip(a.ip(), from.ip()) => Ok(()),
                Ok(a) => Err(format!("node {node} calls from {}, but is registered at {}", from.ip(), a.ip())),
                Err(e) => Err(format!("node {node}: {e}")),
            };
            let _ = tx.send(HubEvt::Verified { from, src_call, result });
        });
        vec![]
    }

    pub(crate) fn input(&mut self, ep: &mut Endpoint, i: HubIn, now: Instant) -> Vec<Output> {
        match i {
            HubIn::Evt(HubEvt::Verified { from, src_call, result }) => ep.verified(from, src_call, result, now),
            HubIn::Evt(HubEvt::Located { node, result: Ok(addr) }) => {
                if self.wanted.remove(&node) || self.permanent.iter().any(|(p, _)| *p == node) {
                    ep.link(dial(&node, addr), now);
                } else {
                    tracing::debug!(system = %self.system, node = %node, "found, but disconnected meanwhile");
                }
                vec![]
            }
            HubIn::Evt(HubEvt::Located { node, result: Err(e) }) => {
                tracing::warn!(system = %self.system, node = %node, error = %e, "cannot find the node to link to");
                vec![]
            }
            HubIn::Cmd(HubCmd::Link(l)) => {
                tracing::info!(system = %self.system, node = %l, "linking");
                self.wanted.insert(l.split('@').next().unwrap_or(&l).to_string());
                self.look_up(l);
                vec![]
            }
            HubIn::Cmd(HubCmd::SetLinks(links)) => {
                let next: Vec<(String, String)> = links.iter().map(|l| (l.split('@').next().unwrap_or(l).to_string(), l.clone())).collect();
                for (n, l) in &next {
                    if !self.permanent.iter().any(|(p, pl)| p == n && pl == l) {
                        tracing::info!(system = %self.system, node = %n, "keeping linked");
                        self.look_up(l.clone());
                    }
                }
                self.permanent = next;
                self.setup.links = links;
                vec![]
            }
            HubIn::Cmd(HubCmd::Unlink(n)) => {
                tracing::info!(system = %self.system, node = %n, "unlinking");
                self.permanent.retain(|(p, _)| *p != n);
                self.wanted.remove(&n);
                ep.unlink(&n, now)
            }
        }
    }

    /// Voice (or its end) from a linked node, or from the bridge (`BRIDGE`).
    pub(crate) fn heard(&mut self, src: &str, f: &PcmFrame, now: Instant) {
        if f.last {
            self.ending.insert(src.to_string());
            return;
        }
        if f.pcm.len() != FRAME_BYTES {
            return;
        }
        self.ending.remove(src);
        self.active.insert(src.to_string(), now);
        let q = self.queues.entry(src.to_string()).or_default();
        if q.len() >= QUEUE_FRAMES {
            q.pop_front();
        }
        q.push_back(f.pcm.clone());
    }

    /// A text from linked node `remote`: Some(replies) if it was a hub text.
    pub(crate) fn text(&mut self, ep: &mut Endpoint, remote: &str, text: &str, now: Instant) -> Option<Vec<Output>> {
        if let Some(list) = text.strip_prefix("L ").or((text == "L").then_some("")) {
            if self.nested.get(remote).map(String::as_str) != Some(list) {
                self.nested.insert(remote.to_string(), list.to_string());
                self.announced_at = None;
            }
            if links_echolink_node(&self.status, list) {
                return Some(self.drop_looped(ep, remote, now));
            }
            return Some(vec![]);
        }
        let asker = key_query(text)?;
        let keyed = self.sending.contains_key(remote);
        let secs = self.keyed_at.map_or(0, |t| now.duration_since(t).as_secs());
        Some(ep.send_text(Some(remote), &key_reply(&asker, &self.setup.node, keyed, secs), now))
    }

    /// A linked node whose link list shows our EchoLink node would bring its audio back.
    fn drop_looped(&mut self, ep: &mut Endpoint, node: &str, now: Instant) -> Vec<Output> {
        tracing::warn!(system = %self.system, node = %node, reason = "links our EchoLink node", "dropping the link");
        self.permanent.retain(|(p, _)| p != node);
        self.nested.remove(node);
        ep.unlink(node, now)
    }

    /// Every 20 ms: mix one frame from each talking source for each listener. Returns what to
    /// send, the frames for the bridge, and the status if it changed.
    pub(crate) fn tick(&mut self, ep: &mut Endpoint, now: Instant) -> (Vec<Output>, Vec<PcmFrame>, Option<serde_json::Value>) {
        let mut out = Vec::new();
        let mut to_bridge = Vec::new();
        for (src, q) in self.queues.iter_mut() {
            if let Some(pcm) = q.pop_front() {
                self.mixer.put(src, &pcm);
            }
        }
        let quiet: Vec<String> = self.active.iter().filter(|(s, t)| now.duration_since(**t) >= QUIET || (self.ending.contains(*s) && self.queues.get(*s).is_none_or(VecDeque::is_empty))).map(|(s, _)| s.clone()).collect();
        for s in quiet {
            self.active.remove(&s);
            self.ending.remove(&s);
            self.queues.remove(&s);
        }
        let calls = ep.calls();
        let (up, members) = membership(&calls);
        let talkers = self.mixer.talkers();
        for dst in up.iter().map(String::as_str).chain(std::iter::once(BRIDGE)) {
            let label = talkers.iter().find(|t| t.as_str() != dst && t.as_str() != BRIDGE).cloned().unwrap_or_default();
            let mut emit = |f: PcmFrame, out: &mut Vec<Output>| {
                if dst == BRIDGE {
                    to_bridge.push(f);
                } else {
                    out.extend(ep.send_frame_to_remote(dst, &f, now));
                }
            };
            if let Some(pcm) = self.mixer.take_for(dst) {
                // The talker it was heard from stopped and another carries on: a new stream, so
                // it is credited to who is talking now.
                if let Some((id, from)) = self.sending.get(dst).cloned() {
                    if !label.is_empty() && from != label && !talkers.contains(&from) {
                        self.sending.remove(dst);
                        emit(PcmFrame { stream_id: id, pcm: vec![], last: true, src: from, dst: String::new(), dtmf: None }, &mut out);
                    }
                }
                let (id, from) = self.sending.entry(dst.to_string()).or_insert_with(|| (rand::random(), label.clone()));
                let f = PcmFrame { stream_id: *id, pcm, last: false, src: from.clone(), dst: String::new(), dtmf: None };
                emit(f, &mut out);
                if dst != BRIDGE {
                    self.keyed_at = Some(now);
                }
            } else if !self.active.keys().any(|s| s != dst) {
                if let Some((id, from)) = self.sending.remove(dst) {
                    emit(PcmFrame { stream_id: id, pcm: vec![], last: true, src: from, dst: String::new(), dtmf: None }, &mut out);
                }
            }
        }
        self.mixer.end_tick();
        self.sending.retain(|d, _| d == BRIDGE || up.contains(d));
        // A node linked here and through another AllStar system would hear itself back.
        if now >= self.loop_check_at {
            self.loop_check_at = now + LOOP_CHECK_EVERY;
            for n in &up {
                if let Some(other) = linked_elsewhere(&self.status, &self.system, n) {
                    tracing::warn!(system = %self.system, node = %n, through = %other, "dropping the link: the node is linked through another system here too");
                    self.permanent.retain(|(p, _)| p != n);
                    out.extend(ep.unlink(n, now));
                }
            }
            // Our EchoLink node may have become known after a node's list came in.
            let looped: Vec<String> = self.nested.iter().filter(|(n, l)| up.contains(n) && links_echolink_node(&self.status, l)).map(|(n, _)| n.clone()).collect();
            for n in looped {
                out.extend(self.drop_looped(ep, &n, now));
            }
        }
        self.nested.retain(|n, _| up.contains(n));
        for n in &up {
            self.since.entry(n.clone()).or_insert_with(|| crate::status::now_ms() as u64);
        }
        self.since.retain(|n, _| up.contains(n));
        if members != self.announced || self.announced_at.is_none_or(|t| now.duration_since(t) >= LIST_EVERY) {
            for n in &up {
                let others: Vec<(String, bool)> = members.iter().filter(|(m, _)| m != n).cloned().collect();
                let nested: BTreeMap<String, String> = self.nested.iter().filter(|(m, _)| *m != n).map(|(k, v)| (k.clone(), v.clone())).collect();
                out.extend(ep.send_text(Some(n), &link_list(&self.setup.node, &others, &nested), now));
            }
            self.announced = members.clone();
            self.announced_at = Some(now);
        }
        if now >= self.relook_at {
            self.relook_at = now + RELOOK_EVERY;
            for (n, l) in &self.permanent {
                if !up.contains(n) {
                    self.look_up(l.clone());
                }
            }
        }
        let status = serde_json::json!({
            "node": self.setup.node,
            "nodes": members.iter().map(|(n, linked)| serde_json::json!({
                "node": n,
                "linked": linked,
                "inbound": calls.iter().find(|c| &c.remote == n).is_some_and(|c| c.inbound),
                "since_unix_ms": self.since.get(n),
                "keyed": self.active.contains_key(n),
                "links": self.nested.get(n),
            })).collect::<Vec<_>>(),
            "bridge_keyed": self.active.contains_key(BRIDGE),
        });
        let changed = (status != self.published).then(|| {
            self.published = status.clone();
            status
        });
        (out, to_bridge, changed)
    }
}

/// The nodes with a call up (each once), and every node with a call: linked (true) or still
/// connecting, one entry per node, linked if any of its calls is.
fn membership(calls: &[olu_iax2::CallInfo]) -> (Vec<String>, Vec<(String, bool)>) {
    let mut members: Vec<(String, bool)> = calls.iter().map(|c| (c.remote.clone(), c.state == CallState::Up)).collect();
    members.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    members.dedup_by(|a, b| a.0 == b.0);
    let up = members.iter().filter(|(_, u)| *u).map(|(n, _)| n.clone()).collect();
    (up, members)
}

/// The same host, an IPv4 address and its IPv6-mapped form alike.
fn same_ip(a: std::net::IpAddr, b: std::net::IpAddr) -> bool {
    a.to_canonical() == b.to_canonical()
}

fn dial(node: &str, addr: SocketAddr) -> olu_iax2::Dial {
    olu_iax2::Dial { peer: olu_iax2::Target::Addr(addr), user: "radio".into(), secret: None, exten: node.to_string(), context: None, caller: None }
}

/// Whether a node's link list (its `L` text without the `L `) shows this server's EchoLink node.
fn links_echolink_node(status: &crate::status::Shared, list: &str) -> bool {
    !list.is_empty() && crate::echolink::own_node(status).is_some_and(|own| list.split(',').any(|e| crate::echolink::names_node(e, own)))
}

/// Another AllStar system on this server with a call up to `node`.
fn linked_elsewhere(status: &crate::status::Shared, me: &str, node: &str) -> Option<String> {
    let st = status.read().expect("status lock");
    st.systems.iter().filter(|(n, s)| n.as_str() != me && s.mode == "iax2").find(|(_, s)| {
        s.clients.as_array().is_some_and(|calls| calls.iter().any(|c| c["remote"] == node && c["state"] == "up"))
    }).map(|(n, _)| n.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(v: i16) -> Vec<u8> {
        std::iter::repeat_n(v.to_le_bytes(), 160).flatten().collect()
    }

    fn wave(seed: i16) -> Vec<u8> {
        (0..160i16).flat_map(|i| (i.wrapping_mul(seed)).to_le_bytes()).collect()
    }

    #[test]
    fn one_talker_passes_through() {
        let mut m = Mixer::default();
        m.put("41002", &wave(37));
        assert_eq!(m.take_for("2000"), Some(wave(37)));
        assert_eq!(m.take_for(BRIDGE), Some(wave(37)));
        assert_eq!(m.take_for("41002"), None, "a node never hears itself");
        m.end_tick();
        assert_eq!(m.take_for("2000"), None);
    }

    #[test]
    fn two_talkers_mix_minus() {
        let mut m = Mixer::default();
        m.put("A", &pcm(1000));
        m.put("B", &pcm(-300));
        assert_eq!(m.take_for("A"), Some(pcm(-300)));
        assert_eq!(m.take_for("B"), Some(pcm(1000)));
        assert_eq!(m.take_for("C"), Some(pcm(700)));
        assert_eq!(m.take_for(BRIDGE), Some(pcm(700)));
        assert_eq!(m.talkers(), vec!["A".to_string(), "B".to_string()]);
    }

    #[test]
    fn clipping_saturates() {
        let mut m = Mixer::default();
        m.put("A", &pcm(30000));
        m.put("B", &pcm(30000));
        m.put("C", &pcm(-30000));
        m.put("D", &pcm(-30000));
        assert_eq!(m.take_for("C"), Some(pcm(30000)));
        assert_eq!(m.take_for("E"), Some(pcm(0)));
        m.end_tick();
        m.put("A", &pcm(30000));
        m.put("B", &pcm(30000));
        assert_eq!(m.take_for("E"), Some(pcm(i16::MAX)));
    }

    #[test]
    fn short_frames_are_ignored() {
        let mut m = Mixer::default();
        m.put("A", &[1, 2, 3]);
        assert_eq!(m.take_for("B"), None);
    }

    #[test]
    fn link_list_format() {
        let nodes = vec![("41002".to_string(), true), ("2000".to_string(), false)];
        let mut nested = BTreeMap::new();
        nested.insert("41002".to_string(), "T1999,T41001,T2000".to_string());
        assert_eq!(link_list("41001", &nodes, &nested), "L T41002,T1999,C2000");
        assert_eq!(link_list("41001", &[], &BTreeMap::new()), "L ");
    }

    #[test]
    fn key_reply_format() {
        assert_eq!(key_reply("41002", "41001", true, 0), "K 41002 41001 1 0");
        assert_eq!(key_reply("41002", "41001", false, 42), "K 41002 41001 0 42");
    }

    #[test]
    fn key_query_is_recognised() {
        assert_eq!(key_query("K? * 41002 0 0"), Some("41002".to_string()));
        assert_eq!(key_query("K 41002 41001 1 0"), None);
        assert_eq!(key_query("L T1"), None);
    }

    #[test]
    fn control_registry() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        register_control("T-HUB", tx);
        control("T-HUB").unwrap().send(HubCmd::Link("2000".into())).unwrap();
        assert!(matches!(rx.try_recv(), Ok(HubCmd::Link(n)) if n == "2000"));
        // A successor registered first: the old one leaves it in place.
        let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
        let old = control("T-HUB").unwrap();
        register_control("T-HUB", tx2.clone());
        unregister_control("T-HUB", &old);
        assert!(control("T-HUB").is_some_and(|c| c.same_channel(&tx2)));
        unregister_control("T-HUB", &tx2);
        assert!(control("T-HUB").is_none());
    }

    fn call(remote: &str, state: CallState) -> olu_iax2::CallInfo {
        olu_iax2::CallInfo {
            call: 1,
            remote: remote.into(),
            peer: String::new(),
            inbound: true,
            state,
            format: "ulaw".into(),
            receiving: false,
            sending: false,
            jitter: Default::default(),
            local_node: "41001".into(),
        }
    }

    #[test]
    fn membership_puts_linked_first_and_dedups() {
        let calls = vec![call("4001", CallState::Dialing), call("4001", CallState::Up), call("4002", CallState::Up), call("4002", CallState::Up)];
        let (up, members) = membership(&calls);
        assert_eq!(up, vec!["4001".to_string(), "4002".to_string()]);
        assert_eq!(members, vec![("4001".to_string(), true), ("4002".to_string(), true)]);
    }

    #[test]
    fn same_ip_ignores_v4_mapped() {
        let v4: std::net::IpAddr = "203.0.113.4".parse().unwrap();
        let mapped: std::net::IpAddr = "::ffff:203.0.113.4".parse().unwrap();
        assert!(same_ip(v4, mapped) && same_ip(mapped, v4) && same_ip(v4, v4));
        assert!(!same_ip(v4, "203.0.113.5".parse().unwrap()));
    }

    fn shared() -> crate::status::Shared {
        std::sync::Arc::new(std::sync::RwLock::new(crate::status::Status::default()))
    }

    fn frame(id: u32, v: i16) -> PcmFrame {
        PcmFrame { stream_id: id, pcm: pcm(v), last: false, src: String::new(), dst: String::new(), dtmf: None }
    }

    #[test]
    fn bridge_credits_the_new_talker_after_a_handoff() {
        let now = Instant::now();
        let mut ep = Endpoint::new(olu_iax2::EndpointConfig::new(olu_iax2::Profile::Allstar, "41001"), now);
        let mut h = HubRun::new("T-HANDOFF", Setup { node: "41001".into(), deny: vec![], verify_ip: false, links: vec![] }, shared());
        let mut seen: Vec<PcmFrame> = Vec::new();
        let mut t = now;
        let step = |h: &mut HubRun, ep: &mut Endpoint, t: Instant, seen: &mut Vec<PcmFrame>| seen.extend(h.tick(ep, t).1);
        // A talks, B joins, A stops: B carries on with no gap.
        h.heard("4001", &frame(1, 100), t);
        step(&mut h, &mut ep, t, &mut seen);
        t += Duration::from_millis(20);
        h.heard("4001", &frame(1, 100), t);
        h.heard("4002", &frame(2, 50), t);
        step(&mut h, &mut ep, t, &mut seen);
        t += Duration::from_millis(20);
        h.heard("4001", &PcmFrame { last: true, ..frame(1, 0) }, t);
        h.heard("4002", &frame(2, 50), t);
        step(&mut h, &mut ep, t, &mut seen);
        t += Duration::from_millis(20);
        h.heard("4002", &frame(2, 50), t);
        step(&mut h, &mut ep, t, &mut seen);
        let voice: Vec<&PcmFrame> = seen.iter().filter(|f| !f.last).collect();
        assert_eq!(voice.first().unwrap().src, "4001");
        assert_eq!(voice.last().unwrap().src, "4002", "{seen:?}");
        // The old stream ended before the new one began.
        let first_b = seen.iter().position(|f| f.src == "4002").unwrap();
        assert!(seen[..first_b].iter().any(|f| f.last && f.src == "4001"));
        assert_ne!(voice.first().unwrap().stream_id, voice.last().unwrap().stream_id);
    }

    #[tokio::test]
    async fn a_late_lookup_does_not_undo_a_disconnect() {
        let now = Instant::now();
        let mut ep = Endpoint::new(olu_iax2::EndpointConfig::new(olu_iax2::Profile::Allstar, "41001"), now);
        let mut h = HubRun::new("T-LATE", Setup { node: "41001".into(), deny: vec![], verify_ip: false, links: vec![] }, shared());
        assert!(h.input(&mut ep, HubIn::Cmd(HubCmd::Link("4004@127.0.0.1:9".into())), now).is_empty());
        h.input(&mut ep, HubIn::Cmd(HubCmd::Unlink("4004".into())), now);
        let located = tokio::time::timeout(Duration::from_secs(5), h.next()).await.expect("the lookup answers");
        h.input(&mut ep, located, now);
        let out = ep.tick(now + Duration::from_millis(20));
        assert!(!out.iter().any(|o| matches!(o, Output::Send(a, _) if a.port() == 9)), "dialled after the disconnect: {out:?}");
    }

    #[test]
    fn hub_texts_are_recognised() {
        for t in ["L ", "L", "L T2000,T1999", "K? * 4001 0 0"] {
            assert!(is_hub_text(t), "{t}");
        }
        for t in ["LINK UP", "K?", "K? *", "T 4001 CONNECTED", ""] {
            assert!(!is_hub_text(t), "{t}");
        }
    }
}


