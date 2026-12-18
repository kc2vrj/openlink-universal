//! IP Site Connect (IPSC): the protocol Motorola repeaters and c-Bridges link with.
//!
//! An IPSC network has one master and up to about fifteen peers. The master only admits members
//! and hands out the member list; every member then registers with and keeps alive every other
//! member and sends its own voice to all of them, so nothing is relayed. With authentication on,
//! every packet carries a truncated HMAC-SHA1 made with a key shared by all members.
//!
//! [`packet`] encodes and decodes packets, [`voice`] turns IPSC voice into DMR frames and back,
//! [`peer`] and [`master`] are the two roles as sans-IO state machines.

pub mod master;
pub mod packet;
pub mod peer;
pub mod template;
pub mod voice;

use std::net::SocketAddr;

/// One other member of the IPSC network, as status shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Member {
    pub peer_id: u32,
    pub addr: SocketAddr,
    /// This end has a registration with it (peer role) or it has registered (master role).
    pub registered: bool,
    /// Keepalives in a row it has not answered.
    pub missed: u32,
}

/// What an IPSC system reports for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct IpscStatus {
    pub state: String,
    /// The master's peer ID once registered (peer role).
    pub master_id: Option<u32>,
    pub members: Vec<Member>,
}
