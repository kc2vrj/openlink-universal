//! Same-mode bridge router, shared by every passthrough protocol (M17, YSF, ...). A bridge is a
//! set of (system, room) members; a stream arriving on one member is sent unchanged to every
//! other member. Each bridge carries one stream at a time. A stream ID already seen from one
//! system is dropped if it arrives from another (loop guard).
//!
//! A room is whatever the protocol subdivides a system into: an M17 module letter, or empty for
//! protocols whose systems are a single room.
//!
//! A stream on a room that is on no bridge goes nowhere, but it is still a call: it gets
//! `CallStart`/`CallEnd` events with an empty bridge name, so it is heard like any other.

use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

const SEEN_WINDOW: Duration = Duration::from_secs(5);
const SEEN_CAP: usize = 4096;

pub use olu_core::BridgeFrame;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Member {
    pub system: String,
    /// Empty for single-room systems.
    pub room: String,
}

impl Member {
    pub fn new(system: impl Into<String>, room: impl Into<String>) -> Member {
        Member { system: system.into(), room: room.into() }
    }
}

impl fmt::Display for Member {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.room.is_empty() {
            write!(f, "{}", self.system)
        } else {
            write!(f, "{}:{}", self.system, self.room)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeSpec {
    pub name: String,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeEvent {
    CallStart { bridge: String, system: String, room: String, stream_id: u32, src: String, dst: String },
    CallEnd { bridge: String, system: String, room: String, stream_id: u32, src: String, duration_ms: u64 },
    Collision { bridge: String, system: String, stream_id: u32, src: String },
    DuplicateDropped { system: String, stream_id: u32, first_seen_on: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery<F> {
    pub system: String,
    pub room: String,
    pub frame: F,
}

#[derive(Debug, Clone)]
struct Active {
    origin: Member,
    stream_id: u32,
    src: String,
    started: Instant,
    last: Instant,
}

struct Bridge {
    spec: BridgeSpec,
    active: Option<Active>,
}

pub struct BridgeRouter {
    bridges: Vec<Bridge>,
    /// Calls on rooms that are on no bridge, one per room.
    local: HashMap<Member, Active>,
    stream_timeout: Duration,
    seen: HashMap<u32, (String, Instant)>,
    seen_order: VecDeque<u32>,
    events: Vec<BridgeEvent>,
}

fn end_event(bridge: &str, a: Active, end: Instant) -> BridgeEvent {
    BridgeEvent::CallEnd {
        bridge: bridge.into(),
        system: a.origin.system,
        room: a.origin.room,
        stream_id: a.stream_id,
        src: a.src,
        duration_ms: end.duration_since(a.started).as_millis() as u64,
    }
}

impl BridgeRouter {
    /// `stream_timeout`: a bridge is free again this long after its active stream's last frame.
    pub fn new(specs: Vec<BridgeSpec>, stream_timeout: Duration) -> BridgeRouter {
        BridgeRouter {
            bridges: specs.into_iter().map(|spec| Bridge { spec, active: None }).collect(),
            local: HashMap::new(),
            stream_timeout,
            seen: HashMap::new(),
            seen_order: VecDeque::new(),
            events: Vec::new(),
        }
    }

    /// Replace the bridges while running. A bridge with the same name and members as before
    /// keeps its call in progress; a call on a bridge that changed or went is ended.
    pub fn set_specs(&mut self, specs: Vec<BridgeSpec>, now: Instant) {
        let mut old = std::mem::take(&mut self.bridges);
        self.bridges = specs
            .into_iter()
            .map(|spec| {
                let active = old.iter_mut().find(|b| b.spec == spec).and_then(|b| b.active.take());
                Bridge { spec, active }
            })
            .collect();
        for b in old {
            if let Some(a) = b.active {
                self.events.push(end_event(&b.spec.name, a, now));
            }
        }
        // A room that is now on a bridge ends its call here; the bridge carries the next one.
        let bridged: Vec<Member> = self.local.keys().filter(|m| self.bridges.iter().any(|b| b.spec.members.contains(m))).cloned().collect();
        for m in bridged {
            let a = self.local.remove(&m).expect("listed");
            self.events.push(end_event("", a, now));
        }
    }

    pub fn take_events(&mut self) -> Vec<BridgeEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn bridges(&self) -> Vec<&BridgeSpec> {
        self.bridges.iter().map(|b| &b.spec).collect()
    }

    fn duplicate(&mut self, system: &str, id: u32, now: Instant) -> bool {
        match self.seen.get_mut(&id) {
            Some((first, last)) if now.duration_since(*last) < SEEN_WINDOW => {
                if first != system {
                    self.events.push(BridgeEvent::DuplicateDropped { system: system.into(), stream_id: id, first_seen_on: first.clone() });
                    return true;
                }
                *last = now;
                false
            }
            _ => {
                if self.seen.insert(id, (system.into(), now)).is_none() {
                    self.seen_order.push_back(id);
                }
                while self.seen_order.len() > SEEN_CAP {
                    if let Some(old) = self.seen_order.pop_front() {
                        self.seen.remove(&old);
                    }
                }
                false
            }
        }
    }

    pub fn route<F: BridgeFrame>(&mut self, system: &str, room: &str, f: &F, now: Instant) -> Vec<Delivery<F>> {
        let id = f.stream_id();
        if self.duplicate(system, id, now) {
            return vec![];
        }
        let from = Member::new(system, room);
        let mut out = Vec::new();
        let mut delivered: HashSet<&Member> = HashSet::new();
        let timeout = self.stream_timeout;
        if !self.bridges.iter().any(|b| b.spec.members.contains(&from)) {
            self.route_local(from, f, now);
            return out;
        }
        for b in self.bridges.iter_mut().filter(|b| b.spec.members.contains(&from)) {
            if b.active.as_ref().is_some_and(|a| now.duration_since(a.last) >= timeout) {
                let a = b.active.take().expect("checked");
                let end = a.last;
                self.events.push(end_event(&b.spec.name, a, end));
            }
            match &mut b.active {
                Some(a) if a.origin == from && a.stream_id == id => a.last = now,
                Some(_) => {
                    self.events.push(BridgeEvent::Collision { bridge: b.spec.name.clone(), system: system.into(), stream_id: id, src: f.src() });
                    continue;
                }
                None => {
                    // A late tail of a stream that already ended does not open a new call.
                    if f.is_last() {
                        continue;
                    }
                    b.active = Some(Active { origin: from.clone(), stream_id: id, src: f.src(), started: now, last: now });
                    self.events.push(BridgeEvent::CallStart { bridge: b.spec.name.clone(), system: system.into(), room: room.into(), stream_id: id, src: f.src(), dst: f.dst() });
                }
            }
            for m in b.spec.members.iter().filter(|m| m.system != system) {
                if delivered.insert(m) {
                    out.push(Delivery { system: m.system.clone(), room: m.room.clone(), frame: f.clone() });
                }
            }
            if f.is_last() {
                let a = b.active.take().expect("set above");
                self.events.push(end_event(&b.spec.name, a, now));
            }
        }
        out
    }

    /// Keeps track of a call on a room no bridge carries; nothing is delivered.
    fn route_local<F: BridgeFrame>(&mut self, from: Member, f: &F, now: Instant) {
        let id = f.stream_id();
        let timeout = self.stream_timeout;
        if let Some(a) = self.local.get(&from) {
            if a.stream_id != id || now.duration_since(a.last) >= timeout {
                let a = self.local.remove(&from).expect("checked");
                let end = a.last;
                self.events.push(end_event("", a, end));
            }
        }
        match self.local.get_mut(&from) {
            Some(a) => a.last = now,
            None => {
                // A late tail of a stream that already ended does not open a new call.
                if f.is_last() {
                    return;
                }
                self.events.push(BridgeEvent::CallStart { bridge: String::new(), system: from.system.clone(), room: from.room.clone(), stream_id: id, src: f.src(), dst: f.dst() });
                self.local.insert(from.clone(), Active { origin: from.clone(), stream_id: id, src: f.src(), started: now, last: now });
            }
        }
        if f.is_last() {
            let a = self.local.remove(&from).expect("set above");
            self.events.push(end_event("", a, now));
        }
    }

    /// Call about once a second: closes streams that stopped without a last frame.
    pub fn tick(&mut self, now: Instant) {
        let timeout = self.stream_timeout;
        let stale: Vec<Member> = self.local.iter().filter(|(_, a)| now.duration_since(a.last) >= timeout).map(|(m, _)| m.clone()).collect();
        for m in stale {
            let a = self.local.remove(&m).expect("listed");
            let end = a.last;
            self.events.push(end_event("", a, end));
        }
        for b in &mut self.bridges {
            if b.active.as_ref().is_some_and(|a| now.duration_since(a.last) >= self.stream_timeout) {
                let a = b.active.take().expect("checked");
                let end = a.last;
                self.events.push(end_event(&b.spec.name, a, end));
            }
        }
        self.seen.retain(|_, (_, last)| now.duration_since(*last) < SEEN_WINDOW);
        let seen = &self.seen;
        self.seen_order.retain(|id| seen.contains_key(id));
    }
}

impl<F> fmt::Display for Delivery<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", Member::new(self.system.clone(), self.room.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct F {
        id: u32,
        last: bool,
    }
    impl BridgeFrame for F {
        fn stream_id(&self) -> u32 {
            self.id
        }
        fn is_last(&self) -> bool {
            self.last
        }
        fn src(&self) -> String {
            "N0CALL".into()
        }
        fn dst(&self) -> String {
            "ALL".into()
        }
    }
    fn f(id: u32, last: bool) -> F {
        F { id, last }
    }
    fn router() -> BridgeRouter {
        BridgeRouter::new(
            vec![
                BridgeSpec { name: "B1".into(), members: vec![Member::new("REF", "A"), Member::new("UP", "C"), Member::new("UP2", "")] },
                BridgeSpec { name: "B2".into(), members: vec![Member::new("REF", "B"), Member::new("UP2", "")] },
            ],
            Duration::from_secs(1),
        )
    }

    #[test]
    fn fans_out_to_other_members_once() {
        let mut r = router();
        let t = Instant::now();
        let out = r.route("REF", "A", &f(1, false), t);
        let targets: Vec<_> = out.iter().map(|d| d.to_string()).collect();
        assert_eq!(targets, vec!["UP:C", "UP2"]);
        // UP2 is on two bridges: a stream from it reaches REF:A and REF:B, each once.
        let out = r.route("UP2", "", &f(2, false), t + Duration::from_secs(2));
        let mut targets: Vec<_> = out.iter().map(|d| d.to_string()).collect();
        targets.sort();
        assert_eq!(targets, vec!["REF:A", "REF:B", "UP:C"]);
        assert!(r.route("REF", "Z", &f(3, false), t + Duration::from_secs(4)).is_empty());
    }

    #[test]
    fn unbridged_room_calls_are_heard_but_go_nowhere() {
        let mut r = router();
        let t = Instant::now();
        assert!(r.route("REF", "E", &f(5, false), t).is_empty());
        assert!(r.route("REF", "E", &f(5, false), t + Duration::from_millis(40)).is_empty());
        let ev = r.take_events();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert!(matches!(&ev[0], BridgeEvent::CallStart { bridge, room, stream_id: 5, .. } if bridge.is_empty() && room == "E"));
        assert!(r.route("REF", "E", &f(5, true), t + Duration::from_millis(80)).is_empty());
        assert!(matches!(r.take_events().as_slice(), [BridgeEvent::CallEnd { stream_id: 5, duration_ms: 80, .. }]));
        // A late tail opens nothing; a stream that stops without one is closed by tick.
        r.route("REF", "E", &f(5, true), t + Duration::from_millis(100));
        assert!(r.take_events().is_empty());
        r.route("REF", "E", &f(6, false), t + Duration::from_millis(200));
        r.tick(t + Duration::from_millis(1300));
        let ev = r.take_events();
        assert!(matches!(ev.as_slice(), [BridgeEvent::CallStart { stream_id: 6, .. }, BridgeEvent::CallEnd { stream_id: 6, duration_ms: 0, .. }]), "{ev:?}");
        // A bridged room still raises its bridge's events, not a local call.
        r.route("REF", "A", &f(7, false), t + Duration::from_millis(1400));
        assert!(matches!(r.take_events().as_slice(), [BridgeEvent::CallStart { bridge, .. }] if bridge == "B1"));
    }

    #[test]
    fn contention_timeout_and_end() {
        let mut r = router();
        let t = Instant::now();
        r.route("REF", "A", &f(1, false), t);
        assert!(r.route("UP", "C", &f(2, false), t + Duration::from_millis(100)).is_empty());
        assert!(r.take_events().iter().any(|e| matches!(e, BridgeEvent::Collision { .. })));
        assert_eq!(r.route("REF", "A", &f(1, true), t + Duration::from_millis(140)).len(), 2);
        assert!(r.take_events().iter().any(|e| matches!(e, BridgeEvent::CallEnd { .. })));
        assert_eq!(r.route("UP", "C", &f(2, false), t + Duration::from_millis(200)).len(), 2);
        r.tick(t + Duration::from_millis(1300));
        assert!(r.take_events().iter().any(|e| matches!(e, BridgeEvent::CallEnd { stream_id: 2, .. })));
        assert_eq!(r.route("REF", "A", &f(3, false), t + Duration::from_millis(1400)).len(), 2);
    }

    #[test]
    fn loop_guard_drops_stream_returning_on_another_system() {
        let mut r = router();
        let t = Instant::now();
        r.route("REF", "A", &f(9, false), t);
        assert!(r.route("UP", "C", &f(9, false), t + Duration::from_millis(40)).is_empty());
        assert!(matches!(r.take_events().last(), Some(BridgeEvent::DuplicateDropped { .. })));
        assert_eq!(r.route("REF", "A", &f(9, false), t + Duration::from_millis(80)).len(), 2);
    }

    #[test]
    fn echo_with_rewritten_stream_id_is_blocked_by_contention() {
        // Some reflectors relay a stream with its ID rewritten, so the ID guard cannot match it;
        // the bridge is still busy with the original stream, so the echo is dropped.
        let mut r = router();
        let t = Instant::now();
        r.route("REF", "A", &f(0x1a2b, false), t);
        assert!(r.route("UP", "C", &f(0x2b1a, false), t + Duration::from_millis(60)).is_empty());
        assert!(r.take_events().iter().any(|e| matches!(e, BridgeEvent::Collision { .. })));
    }

    #[test]
    fn new_specs_keep_unchanged_bridges_calls() {
        let spec = |name: &str, a: &str, b: &str| BridgeSpec { name: name.into(), members: vec![Member::new(a, "A"), Member::new(b, "B")] };
        let mut r = BridgeRouter::new(vec![spec("KEEP", "X", "Y"), spec("MOVE", "P", "Q")], Duration::from_secs(1));
        let t = Instant::now();
        let f = |id| f(id, false);
        assert_eq!(r.route("X", "A", &f(1), t).len(), 1);
        assert_eq!(r.route("P", "A", &f(2), t).len(), 1);
        r.take_events();
        r.set_specs(vec![spec("KEEP", "X", "Y"), BridgeSpec { name: "MOVE".into(), members: vec![Member::new("P", "A"), Member::new("Q", "C")] }], t);
        let ev = r.take_events();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert!(matches!(&ev[0], BridgeEvent::CallEnd { bridge, .. } if bridge == "MOVE"));
        // The kept call still owns its bridge: another source is not let in.
        assert!(r.route("Y", "B", &f(3), t).is_empty());
        let d = r.route("P", "A", &f(2), t);
        assert_eq!(d.iter().map(|d| (d.system.as_str(), d.room.as_str())).collect::<Vec<_>>(), vec![("Q", "C")]);
    }
}
