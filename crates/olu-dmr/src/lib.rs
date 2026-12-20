//! DMR networking for OpenLink Universal: Homebrew (HBP) master and peer, OpenBridge, IPSC, and the
//! Link Control FEC needed to rewrite talkgroups and sources in transit.
//!
//! The state machines here are sans-IO: they take bytes plus the current time and return
//! [`Output`] actions. `olud` binds them to UDP sockets; tests drive them directly.

pub mod acl;
pub mod burst;
pub mod fec;
pub mod gps;
pub mod hbp;
pub mod ipsc;
pub mod lc;
pub mod master;
pub mod openbridge;
pub mod peer;

pub use acl::{AclSet, DropReason};
pub use hbp::{Dmrd, Packet, PeerConfig};

use std::net::SocketAddr;

/// What a state machine asks its I/O driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Send a datagram.
    Send(SocketAddr, Vec<u8>),
    /// A DMRD frame passed authentication and ACLs: hand it to the router.
    Received(Dmrd),
    /// State change worth logging or showing in the dashboard.
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    PeerConnected { peer_id: u32, callsign: String },
    PeerRemoved { peer_id: u32, reason: String },
    LoginRejected { peer_id: u32, reason: String },
    UplinkConnected,
    UplinkLost { reason: String },
    Dropped { peer_id: u32, stream_id: u32, reason: DropReason },
}
