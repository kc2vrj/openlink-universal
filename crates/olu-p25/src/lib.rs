//! P25 Phase 1 networking for OpenLink Universal: reflector network records and sans-IO
//! reflector and client state machines. IMBE voice is passed through untouched; encrypted calls
//! are not carried.

pub mod client;
pub mod frame;
pub mod reflector;

pub use frame::{Callsign, DataFrame, Packet};

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    /// A record accepted from the network, with its stream ID assigned.
    Received(Box<DataFrame>),
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    GatewayLinked { callsign: String, address: String },
    GatewayUnlinked { callsign: String, reason: String },
    LinkRejected { callsign: String, reason: String },
    Linked,
    Unlinked { reason: String },
    /// A call was blocked from this point on.
    CallBlocked { src: u32, dst: u32, reason: String },
}

/// Most records held for one undecided call: one superframe. Older ones are dropped first.
const HOLD_MAX: usize = 18;
/// Most calls tracked at once; beyond this the oldest state is forgotten.
const CALLS_MAX: usize = 256;

/// What [`EncryptionGuard::check`] decided for a record.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Carry these records, in order: held ones of the call first.
    Pass(Vec<DataFrame>),
    /// The call's encryption status is not known yet: the record is held.
    Hold,
    /// Not carried. The first refused record of an encrypted call yields an event.
    Blocked(Option<Event>),
}

/// Blocks encrypted calls without letting any of their audio through. A call is held from its
/// first record until its encryption status is known: blocked as soon as a protected link control
/// or an algorithm ID other than "unencrypted" shows, released (held records first) at the first
/// clear algorithm ID, in the first LDU2. So every call starts up to 15 records (300 ms) late; a
/// call that ends before its status is known is dropped.
#[derive(Debug, Default)]
pub struct EncryptionGuard {
    blocked: std::collections::HashSet<u32>,
    clear: std::collections::HashSet<u32>,
    held: HashMap<u32, Vec<DataFrame>>,
}

impl EncryptionGuard {
    pub fn check(&mut self, f: DataFrame) -> Verdict {
        let id = f.stream_id;
        if self.blocked.contains(&id) {
            if f.is_end() {
                self.blocked.remove(&id);
            }
            return Verdict::Blocked(None);
        }
        if self.clear.contains(&id) {
            if f.is_end() {
                self.clear.remove(&id);
            }
            return Verdict::Pass(vec![f]);
        }
        if f.shows_encryption() {
            self.held.remove(&id);
            if self.blocked.len() >= CALLS_MAX {
                self.blocked.clear();
            }
            if !f.is_end() {
                self.blocked.insert(id);
            }
            return Verdict::Blocked(Some(Event::CallBlocked { src: f.src, dst: f.dst, reason: "encrypted".into() }));
        }
        if f.kind() == frame::REC_ALGID {
            if self.clear.len() >= CALLS_MAX {
                self.clear.clear();
            }
            self.clear.insert(id);
            let mut v = self.held.remove(&id).unwrap_or_default();
            v.push(f);
            return Verdict::Pass(v);
        }
        if f.is_end() {
            // Ended before its status was known: nothing of it is carried.
            self.held.remove(&id);
            return Verdict::Blocked(None);
        }
        if self.held.len() >= CALLS_MAX && !self.held.contains_key(&id) {
            self.held.clear();
        }
        let h = self.held.entry(id).or_default();
        if h.len() >= HOLD_MAX {
            h.remove(0);
        }
        h.push(f);
        Verdict::Hold
    }
}

#[derive(Debug, Clone, Copy)]
struct Current {
    id: u32,
    src: u32,
    dst: u32,
    last: Instant,
}

/// Assigns stream IDs to P25 calls, which carry none on the wire. A new ID starts after an end
/// record, after silence, or when an LDU1's source ID differs from the current call's. The call's
/// source and destination are filled in as records reveal them.
#[derive(Debug, Default)]
pub struct StreamIds {
    current: HashMap<SocketAddr, Current>,
}

impl StreamIds {
    pub fn new() -> StreamIds {
        StreamIds { current: HashMap::new() }
    }

    pub fn assign(&mut self, from: SocketAddr, f: &mut DataFrame, now: Instant) {
        let gap = Duration::from_millis(1500);
        let src_changed = |c: &Current| f.record_src().is_some_and(|s| c.src != 0 && s != c.src);
        let mut cur = match self.current.get(&from) {
            Some(c) if now.duration_since(c.last) < gap && !src_changed(c) => *c,
            _ => {
                Current { id: olu_core::new_stream_id(), src: 0, dst: 0, last: now }
            }
        };
        if let Some(s) = f.record_src() {
            cur.src = s;
        }
        if let Some(d) = f.record_dst() {
            cur.dst = d;
        }
        cur.last = now;
        f.stream_id = cur.id;
        f.src = cur.src;
        f.dst = cur.dst;
        if f.is_end() {
            self.current.remove(&from);
        } else {
            self.current.insert(from, cur);
        }
    }
}
