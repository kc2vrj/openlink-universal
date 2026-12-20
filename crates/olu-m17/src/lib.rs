//! M17 for OpenLink Universal: address encoding, CRC, LSF TYPE handling, the IP frame and control
//! messages, and sans-IO reflector (server) and client state machines.

pub mod address;
pub mod client;
pub mod crc;
pub mod frame;
pub mod gnss;
pub mod reflector;

pub use address::Address;
pub use frame::{Lsf, Packet, StreamFrame, TypeField};

use std::net::SocketAddr;

/// What a state machine asks its I/O driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    /// A voice stream frame accepted from the network, tagged with the module it belongs to.
    Received { module: char, frame: StreamFrame },
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ClientLinked { callsign: String, module: char, listen_only: bool },
    ClientUnlinked { callsign: String, reason: String },
    LinkRejected { callsign: String, reason: String },
    Linked,
    Unlinked { reason: String },
    Dropped { reason: String },
}
