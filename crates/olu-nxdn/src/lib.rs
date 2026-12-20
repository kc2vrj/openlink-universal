//! NXDN networking for OpenLink Universal: the reflector network packets and sans-IO reflector
//! and client state machines. Voice frames are passed through untouched.

pub mod client;
pub mod frame;
pub mod gps;
pub mod reflector;
pub mod voice;

pub use frame::{Callsign, DataFrame, Packet};

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    /// A data frame accepted from the network, with its stream ID assigned.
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
}

/// Assigns stream IDs to NXDN calls, which carry none on the wire. A new ID starts at a call
/// header, a change of source ID, or after silence.
#[derive(Debug, Default)]
pub struct StreamIds {
    current: HashMap<SocketAddr, (u32, u16, Instant)>,
}

impl StreamIds {
    pub fn new() -> StreamIds {
        StreamIds { current: HashMap::new() }
    }

    pub fn assign(&mut self, from: SocketAddr, f: &mut DataFrame, now: Instant) {
        let gap = Duration::from_millis(1500);
        let id = match self.current.get(&from) {
            Some(&(id, src, last)) if !f.is_start() && src == f.src && now.duration_since(last) < gap => id,
            _ => {
                olu_core::new_stream_id()
            }
        };
        f.stream_id = id;
        if f.is_end() {
            self.current.remove(&from);
        } else {
            self.current.insert(from, (id, f.src, now));
        }
    }
}
