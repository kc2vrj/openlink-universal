//! YSF (Yaesu System Fusion) networking for OpenLink Universal: the FICH codec, the reflector
//! network frame and control packets, and sans-IO reflector and client state machines. Voice
//! payloads are passed through untouched.

pub mod client;
pub mod fec;
pub mod fich;
pub mod frame;
pub mod gps;
pub mod reflector;
pub mod voice;

pub use fich::Fich;
pub use frame::{Callsign, DataFrame, Packet};

use std::net::SocketAddr;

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
    Linked { reflector: String },
    Unlinked { reason: String },
}

/// Assigns stream IDs to YSF transmissions, which carry none on the wire. A new ID starts when
/// a source's previous transmission ended or went silent.
#[derive(Debug, Default)]
pub struct StreamIds {
    current: std::collections::HashMap<SocketAddr, (u32, std::time::Instant)>,
}

impl StreamIds {
    pub fn new() -> StreamIds {
        StreamIds { current: Default::default() }
    }

    pub fn assign(&mut self, from: SocketAddr, f: &mut DataFrame, now: std::time::Instant) {
        let gap = std::time::Duration::from_millis(1500);
        let id = match self.current.get(&from) {
            Some(&(id, last)) if now.duration_since(last) < gap => id,
            _ => {
                olu_core::new_stream_id()
            }
        };
        f.stream_id = id;
        if f.is_end() {
            self.current.remove(&from);
        } else {
            self.current.insert(from, (id, now));
        }
    }
}
