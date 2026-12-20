//! DMR conference-bridge router with talkgroup/slot rewriting and duplicate-stream protection.
//!
//! Sans-IO: [`Router::route`] takes a frame received by a system and returns frames to send to other
//! systems; [`Router::tick`] runs rule timers and stale-stream trimming.

pub mod bridge;

use olu_core::{CallType, Slot};
use olu_dmr::hbp::Dmrd;
use olu_dmr::lc::{read_full, Lc, LcKind, LcRewriter, LC_OPT_GROUP};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// A slot is busy for this long after its last frame.
pub const STREAM_TIMEOUT: Duration = Duration::from_millis(360);
/// Streams silent this long are closed.
pub const STALE_STREAM: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemKind {
    /// Homebrew master or peer: one call per slot.
    Hbp,
    /// OpenBridge: many concurrent streams, tracked by stream ID.
    /// Built into the daemon (echo, weather): many concurrent streams like OpenBridge, but on
    /// the slot each bridge rule names.
    Internal,
    OpenBridge,
}

impl SystemKind {
    /// Many streams at once, tracked by stream ID (no per-slot contention).
    pub fn multi_stream(self) -> bool {
        matches!(self, SystemKind::OpenBridge | SystemKind::Internal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSpec {
    pub name: String,
    pub kind: SystemKind,
    pub group_hangtime: Duration,
    /// Participates in unit (private) call routing.
    pub unit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TimerType {
    /// Rule switches itself OFF after `timeout` without matching traffic.
    On,
    /// Rule switches itself back ON after `timeout`.
    Off,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub system: String,
    pub ts: u8,
    pub tgid: u32,
    pub active: bool,
    /// Seconds.
    pub timeout_secs: u64,
    pub timer_type: TimerType,
    #[serde(default)]
    pub on: Vec<u32>,
    #[serde(default)]
    pub off: Vec<u32>,
    #[serde(default)]
    pub reset: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSpec {
    pub name: String,
    pub rules: Vec<RuleSpec>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleState {
    pub system: String,
    pub ts: Slot,
    pub tgid: u32,
    pub active: bool,
    pub timer_type: TimerType,
    #[serde(skip)]
    timeout: Duration,
    #[serde(skip)]
    timer: Instant,
    on: Vec<u32>,
    off: Vec<u32>,
    reset: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BridgeState {
    pub name: String,
    pub rules: Vec<RuleState>,
}

#[derive(Debug, Clone, Default)]
struct SlotStatus {
    rx_stream_id: u32,
    rx_terminated: bool,
    rx_time: Option<Instant>,
    rx_start: Option<Instant>,
    rx_rfs: u32,
    rx_tgid: u32,
    rx_lc: Option<Lc>,
    tx_stream_id: u32,
    tx_time: Option<Instant>,
    tx_tgid: u32,
    tx_rfs: u32,
    tx_rewriter: Option<LcRewriter>,
    unit_targets: Vec<String>,
}

impl SlotStatus {
    fn end_rx(&mut self, system: &str, slot: Slot, end: Instant) -> Option<RouterEvent> {
        let start = self.rx_start.take()?;
        Some(RouterEvent::CallEnd {
            system: system.to_owned(),
            stream_id: self.rx_stream_id,
            src: self.rx_rfs,
            dst: self.rx_tgid,
            slot: slot.number(),
            duration_ms: end.duration_since(start).as_millis() as u64,
        })
    }
}

#[derive(Debug, Clone)]
struct ObStream {
    last: Instant,
    rewriter: Option<LcRewriter>,
}

#[derive(Debug, Clone, Copy)]
struct ObRx {
    start: Instant,
    last: Instant,
    lc: Lc,
    slot: Slot,
    terminated: bool,
}

#[derive(Debug)]
struct SystemState {
    spec: SystemSpec,
    slots: [SlotStatus; 2],
    /// OpenBridge targets: state per stream ID (many concurrent streams).
    ob_tx: HashMap<u32, ObStream>,
    /// OpenBridge sources: per-stream state.
    ob_rx: HashMap<u32, ObRx>,
}

/// A frame the router wants sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub system: String,
    pub frame: Dmrd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RouterEvent {
    CallStart { system: String, stream_id: u32, src: u32, dst: u32, slot: u8, call_type: CallType },
    CallEnd { system: String, stream_id: u32, src: u32, dst: u32, slot: u8, duration_ms: u64 },
    Collision { system: String, stream_id: u32, src: u32, dst: u32 },
    /// A stream already being handled from another system arrived again: either a loop back through
    /// another network, or the same call reaching OLU over two paths. The first arrival wins.
    DuplicateDropped { system: String, stream_id: u32, first_seen_on: String },
    RuleChanged { bridge: String, system: String, ts: u8, tgid: u32, active: bool, reason: String },
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    origin: usize,
    last: Instant,
}

pub struct Router {
    systems: Vec<SystemState>,
    index: HashMap<String, usize>,
    bridges: Vec<BridgeState>,
    /// The bridges as configured (`bridges` holds their running state).
    specs: Vec<BridgeSpec>,
    unit_map: HashMap<u32, (usize, Instant)>,
    unit_map_ttl: Duration,
    /// Loop guard: stream ID → system it first arrived from.
    seen: HashMap<u32, Seen>,
    seen_order: VecDeque<u32>,
    seen_window: Duration,
    seen_cap: usize,
    events: Vec<RouterEvent>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BuildError {
    UnknownSystem { bridge: String, system: String },
    BadSlot { bridge: String, ts: u8 },
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::UnknownSystem { bridge, system } => write!(f, "bridge {bridge:?} references unknown system {system:?}"),
            BuildError::BadSlot { bridge, ts } => write!(f, "bridge {bridge:?} has invalid timeslot {ts}"),
        }
    }
}
impl std::error::Error for BuildError {}

impl Router {
    pub fn new(systems: Vec<SystemSpec>, bridges: Vec<BridgeSpec>, now: Instant) -> Result<Router, BuildError> {
        let index: HashMap<String, usize> = systems.iter().enumerate().map(|(i, s)| (s.name.clone(), i)).collect();
        let specs = bridges.clone();
        let mut bstates = Vec::new();
        for b in bridges {
            let mut rules = Vec::new();
            for r in b.rules {
                if !index.contains_key(&r.system) {
                    return Err(BuildError::UnknownSystem { bridge: b.name.clone(), system: r.system });
                }
                let ts = Slot::from_number(r.ts).ok_or(BuildError::BadSlot { bridge: b.name.clone(), ts: r.ts })?;
                let timeout = Duration::from_secs(r.timeout_secs);
                rules.push(RuleState {
                    system: r.system,
                    ts,
                    tgid: r.tgid,
                    active: r.active,
                    timer_type: r.timer_type,
                    timeout,
                    timer: if r.active { now + timeout } else { now },
                    on: r.on,
                    off: r.off,
                    reset: r.reset,
                });
            }
            bstates.push(BridgeState { name: b.name, rules });
        }
        Ok(Router {
            systems: systems
                .into_iter()
                .map(|spec| SystemState { spec, slots: Default::default(), ob_tx: HashMap::new(), ob_rx: HashMap::new() })
                .collect(),
            index,
            bridges: bstates,
            specs,
            unit_map: HashMap::new(),
            unit_map_ttl: Duration::from_secs(60),
            seen: HashMap::new(),
            seen_order: VecDeque::new(),
            seen_window: Duration::from_secs(5),
            seen_cap: 4096,
            events: Vec::new(),
        })
    }

    /// Take new systems and bridges while running. State carries over for whatever did not
    /// change: a system with the same spec keeps its calls in progress, and a rule with the same
    /// settings keeps its activation and timer (a changed rule starts as configured). Calls
    /// heard and the loop guard follow systems by name.
    pub fn reconfigure(&mut self, systems: Vec<SystemSpec>, bridges: Vec<BridgeSpec>, now: Instant) -> Result<(), BuildError> {
        let mut next = Router::new(systems, bridges, now)?;
        let old_names: Vec<String> = self.systems.iter().map(|s| s.spec.name.clone()).collect();
        for old in std::mem::take(&mut self.systems) {
            if let Some(&j) = next.index.get(&old.spec.name) {
                let n = &mut next.systems[j];
                if n.spec == old.spec {
                    n.slots = old.slots;
                    n.ob_tx = old.ob_tx;
                    n.ob_rx = old.ob_rx;
                }
            }
        }
        for (nb, nspec) in next.bridges.iter_mut().zip(&next.specs) {
            let Some((ob, ospec)) = self.bridges.iter().zip(&self.specs).find(|(b, _)| b.name == nb.name) else { continue };
            let mut used = vec![false; ospec.rules.len()];
            for (k, r) in nspec.rules.iter().enumerate() {
                if let Some(m) = (0..ospec.rules.len()).find(|&m| !used[m] && ospec.rules[m] == *r) {
                    used[m] = true;
                    nb.rules[k].active = ob.rules[m].active;
                    nb.rules[k].timer = ob.rules[m].timer;
                }
            }
        }
        let remap = |i: usize| old_names.get(i).and_then(|n| next.index.get(n)).copied();
        for (id, s) in std::mem::take(&mut self.seen) {
            if let Some(origin) = remap(s.origin) {
                next.seen.insert(id, Seen { origin, last: s.last });
            }
        }
        next.seen_order = self.seen_order.iter().filter(|id| next.seen.contains_key(id)).copied().collect();
        for (id, (i, at)) in std::mem::take(&mut self.unit_map) {
            if let Some(j) = remap(i) {
                next.unit_map.insert(id, (j, at));
            }
        }
        next.events = std::mem::take(&mut self.events);
        *self = next;
        Ok(())
    }

    pub fn bridges(&self) -> &[BridgeState] {
        &self.bridges
    }

    /// Events produced since the last call (call start/end, rule changes, drops).
    pub fn take_events(&mut self) -> Vec<RouterEvent> {
        std::mem::take(&mut self.events)
    }

    /// Route one frame received on `from`.
    pub fn route(&mut self, from: &str, d: &Dmrd, now: Instant) -> Vec<Routed> {
        let Some(&si) = self.index.get(from) else {
            return vec![];
        };
        // Traffic that goes nowhere from here leaves the stream ID to a system that carries it.
        let carried = match d.call_type() {
            CallType::Group | CallType::Vcsbk => self.bridges.iter().any(|b| b.rules.iter().any(|r| r.active && r.tgid == d.dst && r.ts == d.slot() && self.index[&r.system] == si)),
            CallType::Private => self.systems[si].spec.unit,
        };
        if !self.loop_guard(si, d, carried, now) {
            return vec![];
        }
        match d.call_type() {
            CallType::Group | CallType::Vcsbk => self.group(si, d, now, None),
            CallType::Private if self.systems[si].spec.unit => self.unit(si, d, now),
            CallType::Private => vec![],
        }
    }

    /// OLU addition: a built-in system's group call into one bridge, heard by every active
    /// member as if a member had sent it on its own talkgroup and slot, without the built-in
    /// system being a member (announcements choose their bridges at run time). Members busy
    /// with other traffic are skipped by the usual contention rules. Only `Internal` systems
    /// may do this.
    pub fn route_into(&mut self, from: &str, bridge: &str, d: &Dmrd, now: Instant) -> Vec<Routed> {
        let Some(&si) = self.index.get(from) else {
            return vec![];
        };
        let Some(bi) = self.bridges.iter().position(|b| b.name == bridge) else {
            return vec![];
        };
        if self.systems[si].spec.kind != SystemKind::Internal || !matches!(d.call_type(), CallType::Group) || !self.loop_guard(si, d, true, now) {
            return vec![];
        }
        self.group(si, d, now, Some(bi))
    }

    /// Whether no active member of `bridge` has sent or been sent anything on the bridge's
    /// talkgroup and slot for `quiet` (nor any other talkgroup on that slot within its group
    /// hangtime, which would refuse a new call). False for an unknown bridge.
    pub fn bridge_idle(&self, bridge: &str, quiet: Duration, now: Instant) -> bool {
        let Some(b) = self.bridges.iter().find(|b| b.name == bridge) else {
            return false;
        };
        let recent = |t: Option<Instant>, w: Duration| t.is_some_and(|t| now.duration_since(t) < w);
        b.rules.iter().filter(|r| r.active).all(|r| {
            let sys = &self.systems[self.index[&r.system]];
            if sys.spec.kind.multi_stream() {
                return sys.ob_rx.values().all(|e| e.lc.dst() != r.tgid || now.duration_since(e.last) >= quiet);
            }
            let st = &sys.slots[r.ts.index()];
            let hang = sys.spec.group_hangtime.max(quiet);
            !(recent(st.rx_time, if st.rx_tgid == r.tgid { quiet } else { hang }) || recent(st.tx_time, if st.tx_tgid == r.tgid { quiet } else { hang }))
        })
    }

    /// OLU addition: a stream ID that first arrived from system A is dropped if it later arrives from
    /// system B within `seen_window` (looped back, or duplicated over two paths). Only a system
    /// whose traffic is `carried` claims a stream ID. Bounded memory.
    fn loop_guard(&mut self, si: usize, d: &Dmrd, carried: bool, now: Instant) -> bool {
        match self.seen.get_mut(&d.stream_id) {
            Some(s) if now.duration_since(s.last) <= self.seen_window => {
                if s.origin != si {
                    if d.is_voice_header() || d.is_terminator() {
                        self.events.push(RouterEvent::DuplicateDropped {
                            system: self.systems[si].spec.name.clone(),
                            stream_id: d.stream_id,
                            first_seen_on: self.systems[s.origin].spec.name.clone(),
                        });
                    }
                    return false;
                }
                s.last = now;
            }
            _ if !carried => {}
            _ => {
                if self.seen.insert(d.stream_id, Seen { origin: si, last: now }).is_none() {
                    self.seen_order.push_back(d.stream_id);
                }
                while self.seen_order.len() > self.seen_cap {
                    if let Some(old) = self.seen_order.pop_front() {
                        self.seen.remove(&old);
                    }
                }
            }
        }
        true
    }

    fn stream_lc(d: &Dmrd) -> Lc {
        if d.is_voice_header() {
            if let Some(lc) = read_full(&d.payload, LcKind::Header) {
                return lc;
            }
        }
        Lc::new(LC_OPT_GROUP, d.dst, d.src)
    }

    /// `into`: a bridge every active member of which is a target (`route_into`), instead of
    /// the bridges with a rule matching the source.
    fn group(&mut self, si: usize, d: &Dmrd, now: Instant, into: Option<usize>) -> Vec<Routed> {
        let slot = d.slot();
        let src_is_ob = self.systems[si].spec.kind.multi_stream();

        // RX bookkeeping and collision check (HBP sources: one call per slot).
        let (new_stream, rx_lc) = if src_is_ob {
            let entry = self.systems[si].ob_rx.get(&d.stream_id).copied();
            match entry {
                Some(e) => (false, e.lc),
                None => {
                    let lc = Self::stream_lc(d);
                    self.systems[si].ob_rx.insert(d.stream_id, ObRx { start: now, last: now, lc, slot, terminated: false });
                    self.call_start(si, d);
                    (true, lc)
                }
            }
        } else {
            let st = &self.systems[si].slots[slot.index()];
            if d.stream_id != st.rx_stream_id {
                let busy = !st.rx_terminated && st.rx_time.is_some_and(|t| now < t + STREAM_TIMEOUT) && d.src != st.rx_rfs;
                if busy {
                    self.events.push(RouterEvent::Collision { system: self.systems[si].spec.name.clone(), stream_id: d.stream_id, src: d.src, dst: d.dst });
                    return vec![];
                }
                let lc = Self::stream_lc(d);
                let sys = &mut self.systems[si];
                let st = &mut sys.slots[slot.index()];
                if let Some(last) = st.rx_time {
                    self.events.extend(st.end_rx(&sys.spec.name, slot, last));
                }
                st.rx_start = Some(now);
                st.rx_lc = Some(lc);
                self.call_start(si, d);
                (true, lc)
            } else {
                (false, st.rx_lc.unwrap_or_else(|| Self::stream_lc(d)))
            }
        };

        let mut out = Vec::new();
        // Matching source rules → every other active rule on the same bridge is a target.
        let mut targets: Vec<(String, usize, Slot, u32)> = Vec::new(); // bridge, target sys, ts, tgid
        for (bi, b) in self.bridges.iter().enumerate() {
            let src_match = match into {
                Some(i) => i == bi,
                None => b.rules.iter().any(|r| self.index[&r.system] == si && r.tgid == d.dst && r.ts == slot && r.active),
            };
            if !src_match {
                continue;
            }
            for t in &b.rules {
                let ti = self.index[&t.system];
                if (ti != si || t.ts != slot) && t.active {
                    targets.push((b.name.clone(), ti, t.ts, t.tgid));
                }
            }
        }
        // Without an explicit per-target dedup, a system on two bridges could get a frame twice.
        targets.sort_by_key(|t| (t.1, t.2.index(), t.3));
        targets.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2 && a.3 == b.3);

        for (_bridge, ti, tts, ttg) in targets {
            if let Some(f) = self.forward_group(ti, tts, ttg, d, rx_lc, new_stream, now) {
                out.push(Routed { system: self.systems[ti].spec.name.clone(), frame: f });
            }
        }

        // Terminator: in-band rule signalling and call end.
        let first_term = d.is_terminator() && if src_is_ob {
            self.systems[si].ob_rx.get(&d.stream_id).is_some_and(|e| !e.terminated)
        } else {
            !self.systems[si].slots[slot.index()].rx_terminated
        };
        if first_term {
            self.call_end(si, d, now);
            self.signal(si, slot, d.dst, now);
            if src_is_ob {
                if let Some(e) = self.systems[si].ob_rx.get_mut(&d.stream_id) {
                    e.terminated = true;
                }
            }
        }
        if src_is_ob {
            if let Some(e) = self.systems[si].ob_rx.get_mut(&d.stream_id) {
                e.last = now;
            }
        } else {
            let st = &mut self.systems[si].slots[slot.index()];
            st.rx_rfs = d.src;
            st.rx_terminated = d.is_terminator();
            st.rx_tgid = d.dst;
            st.rx_time = Some(now);
            st.rx_stream_id = d.stream_id;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_group(&mut self, ti: usize, tts: Slot, ttg: u32, d: &Dmrd, rx_lc: Lc, new_stream: bool, now: Instant) -> Option<Dmrd> {
        let mut f = d.clone();
        f.dst = ttg;
        let opts = rx_lc.opts();
        let target = &mut self.systems[ti];
        if target.spec.kind.multi_stream() {
            let s = target.ob_tx.entry(d.stream_id).or_insert_with(|| ObStream { last: now, rewriter: None });
            s.last = now;
            let rw = s.rewriter.get_or_insert_with(|| LcRewriter::new(Lc::new(opts, ttg, d.src)));
            // OpenBridge group calls are carried on slot 1; built-in systems take the rule's.
            f.set_slot(if target.spec.kind == SystemKind::Internal { tts } else { Slot::One });
            rw.apply(d.frame_type(), d.dtype_vseq(), &mut f.payload);
            if d.is_terminator() {
                target.ob_tx.remove(&d.stream_id);
            }
            return Some(f);
        }

        // HBP target: four contention rules.
        let hang = target.spec.group_hangtime;
        let ts = &mut target.slots[tts.index()];
        let within = |t: Option<Instant>, w: Duration| t.is_some_and(|t| now.duration_since(t) < w);
        if ttg != ts.rx_tgid && within(ts.rx_time, hang) {
            return None; // target busy receiving another TG, or in its hangtime
        }
        if ttg != ts.tx_tgid && within(ts.tx_time, hang) {
            return None; // we recently sent another TG to the target
        }
        if ttg == ts.rx_tgid && within(ts.rx_time, STREAM_TIMEOUT) {
            return None; // same TG is live from the target itself
        }
        if ttg == ts.tx_tgid && d.src != ts.tx_rfs && within(ts.tx_time, STREAM_TIMEOUT) {
            return None; // another subscriber's call on this TG is already going to the target
        }
        if new_stream || ts.tx_stream_id != d.stream_id || ts.tx_rewriter.is_none() {
            ts.tx_stream_id = d.stream_id;
            ts.tx_tgid = ttg;
            ts.tx_rfs = d.src;
            ts.tx_rewriter = Some(LcRewriter::new(Lc::new(opts, ttg, d.src)));
        }
        ts.tx_time = Some(now);
        f.set_slot(tts);
        ts.tx_rewriter.as_ref().expect("set above").apply(d.frame_type(), d.dtype_vseq(), &mut f.payload);
        Some(f)
    }

    /// In-band signalling on a terminator: ON/OFF/RESET triggers and timer resets.
    fn signal(&mut self, si: usize, slot: Slot, dst: u32, now: Instant) {
        let sys_name = self.systems[si].spec.name.clone();
        for b in &mut self.bridges {
            for r in b.rules.iter_mut().filter(|r| r.system == sys_name && r.ts == slot) {
                let mut changed: Option<&str> = None;
                if dst == r.tgid && ((r.timer_type == TimerType::On && r.active) || (r.timer_type == TimerType::Off && !r.active)) {
                    r.timer = now + r.timeout;
                }
                if r.on.contains(&dst) || r.reset.contains(&dst) {
                    if r.on.contains(&dst) && !r.active {
                        r.active = true;
                        r.timer = now + r.timeout;
                        changed = Some("ON trigger");
                        if r.timer_type == TimerType::Off {
                            r.timer = now;
                        }
                    }
                    if r.active && r.timer_type == TimerType::On {
                        r.timer = now + r.timeout;
                    }
                }
                if r.off.contains(&dst) || r.reset.contains(&dst) {
                    if r.off.contains(&dst) && r.active {
                        r.active = false;
                        changed = Some("OFF trigger");
                        if r.timer_type == TimerType::On {
                            r.timer = now;
                        }
                    }
                    if !r.active && r.timer_type == TimerType::Off {
                        r.timer = now + r.timeout;
                    }
                }
                if let Some(reason) = changed {
                    self.events.push(RouterEvent::RuleChanged {
                        bridge: b.name.clone(),
                        system: r.system.clone(),
                        ts: r.ts.number(),
                        tgid: r.tgid,
                        active: r.active,
                        reason: reason.into(),
                    });
                }
            }
        }
    }

    fn unit(&mut self, si: usize, d: &Dmrd, now: Instant) -> Vec<Routed> {
        let slot = d.slot();
        self.unit_map.insert(d.src, (si, now));
        let src_is_ob = self.systems[si].spec.kind.multi_stream();
        let st = &self.systems[si].slots[slot.index()];
        let new_stream = d.stream_id != st.rx_stream_id;
        if new_stream && !src_is_ob {
            let busy = !st.rx_terminated && st.rx_time.is_some_and(|t| now < t + STREAM_TIMEOUT) && d.src != st.rx_rfs;
            if busy {
                self.events.push(RouterEvent::Collision { system: self.systems[si].spec.name.clone(), stream_id: d.stream_id, src: d.src, dst: d.dst });
                return vec![];
            }
        }
        if new_stream {
            let targets: Vec<String> = match self.unit_map.get(&d.dst) {
                Some(&(ti, _)) if ti != si => vec![self.systems[ti].spec.name.clone()],
                Some(_) => vec![],
                None => self.systems.iter().enumerate().filter(|(i, s)| *i != si && s.spec.unit).map(|(_, s)| s.spec.name.clone()).collect(),
            };
            let sys = &mut self.systems[si];
            let st = &mut sys.slots[slot.index()];
            if let Some(last) = st.rx_time {
                self.events.extend(st.end_rx(&sys.spec.name, slot, last));
            }
            st.unit_targets = targets;
            st.rx_start = Some(now);
            self.call_start(si, d);
        }
        let targets = self.systems[si].slots[slot.index()].unit_targets.clone();
        let mut out = Vec::new();
        for name in targets {
            let ti = self.index[&name];
            let target = &mut self.systems[ti];
            let mut f = d.clone();
            if target.spec.kind.multi_stream() {
                // Private calls keep their slot on OpenBridge; the adapter clears it without BOTH_SLOTS.
                target.ob_tx.entry(d.stream_id).or_insert(ObStream { last: now, rewriter: None }).last = now;
                if d.is_terminator() {
                    target.ob_tx.remove(&d.stream_id);
                }
            } else {
                let ts = &mut target.slots[slot.index()];
                let within = |t: Option<Instant>| t.is_some_and(|t| now.duration_since(t) < STREAM_TIMEOUT);
                if d.dst == ts.rx_tgid && within(ts.rx_time) {
                    continue;
                }
                if d.dst == ts.tx_tgid && d.src != ts.tx_rfs && within(ts.tx_time) {
                    continue;
                }
                if new_stream {
                    ts.tx_tgid = d.dst;
                    ts.tx_stream_id = d.stream_id;
                    ts.tx_rfs = d.src;
                    ts.tx_rewriter = None;
                }
                ts.tx_time = Some(now);
            }
            f.peer_id = d.peer_id;
            out.push(Routed { system: name, frame: f });
        }
        let st = &mut self.systems[si].slots[slot.index()];
        if d.is_terminator() && !st.rx_terminated {
            st.unit_targets.clear();
            self.call_end(si, d, now);
        }
        let st = &mut self.systems[si].slots[slot.index()];
        st.rx_rfs = d.src;
        st.rx_terminated = d.is_terminator();
        st.rx_tgid = d.dst;
        st.rx_time = Some(now);
        st.rx_stream_id = d.stream_id;
        out
    }

    fn call_start(&mut self, si: usize, d: &Dmrd) {
        self.events.push(RouterEvent::CallStart {
            system: self.systems[si].spec.name.clone(),
            stream_id: d.stream_id,
            src: d.src,
            dst: d.dst,
            slot: d.slot().number(),
            call_type: d.call_type(),
        });
    }

    fn call_end(&mut self, si: usize, d: &Dmrd, now: Instant) {
        let sys = &mut self.systems[si];
        let start = if sys.spec.kind.multi_stream() && d.call_type() != CallType::Private {
            sys.ob_rx.get(&d.stream_id).map(|e| e.start)
        } else {
            sys.slots[d.slot().index()].rx_start.take()
        };
        let Some(start) = start else { return };
        self.events.push(RouterEvent::CallEnd {
            system: self.systems[si].spec.name.clone(),
            stream_id: d.stream_id,
            src: d.src,
            dst: d.dst,
            slot: d.slot().number(),
            duration_ms: now.duration_since(start).as_millis() as u64,
        });
    }

    /// Rule timers and stale-stream trimming. Any call period works; once a second is typical.
    pub fn tick(&mut self, now: Instant) {
        for b in &mut self.bridges {
            for r in &mut b.rules {
                let fire = match r.timer_type {
                    TimerType::On => r.active && r.timer < now,
                    TimerType::Off => !r.active && r.timer < now,
                    TimerType::None => false,
                };
                if fire {
                    r.active = !r.active;
                    self.events.push(RouterEvent::RuleChanged {
                        bridge: b.name.clone(),
                        system: r.system.clone(),
                        ts: r.ts.number(),
                        tgid: r.tgid,
                        active: r.active,
                        reason: "timeout".into(),
                    });
                }
            }
        }
        for s in &mut self.systems {
            for slot in [Slot::One, Slot::Two] {
                let st = &mut s.slots[slot.index()];
                if let Some(last) = st.rx_time.filter(|last| now.duration_since(*last) > STALE_STREAM) {
                    st.rx_terminated = true;
                    self.events.extend(st.end_rx(&s.spec.name, slot, last));
                }
            }
            s.ob_tx.retain(|_, v| now.duration_since(v.last) <= STALE_STREAM);
            s.ob_rx.retain(|&stream_id, v| {
                if now.duration_since(v.last) <= STALE_STREAM {
                    return true;
                }
                if !v.terminated {
                    self.events.push(RouterEvent::CallEnd {
                        system: s.spec.name.clone(),
                        stream_id,
                        src: v.lc.src(),
                        dst: v.lc.dst(),
                        slot: v.slot.number(),
                        duration_ms: v.last.duration_since(v.start).as_millis() as u64,
                    });
                }
                false
            });
        }
        self.unit_map.retain(|_, v| now.duration_since(v.1) <= self.unit_map_ttl);
        self.seen.retain(|_, s| now.duration_since(s.last) <= self.seen_window);
        let seen = &self.seen;
        self.seen_order.retain(|id| seen.contains_key(id));
    }
}
