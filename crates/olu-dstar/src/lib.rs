//! D-STAR networking for OpenLink Universal: the radio header and its CRC, DSVT voice packets,
//! and the DExtra, DCS and DPlus link protocols with sans-IO reflector and client state machines. AMBE voice is
//! passed through untouched.

pub mod client;
pub mod dcs;
pub mod dextra;
pub mod dplus;
pub mod dprs;
pub mod dsvt;
pub mod header;
pub mod link;
pub mod reflector;

pub use dsvt::DvFrame;
pub use header::{Call, Header};
pub use link::Proto;

use std::net::SocketAddr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    Received { module: u8, frame: DvFrame },
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ClientLinked { callsign: String, module: char },
    ClientUnlinked { callsign: String, reason: String },
    LinkRejected { callsign: String, reason: String },
    Linked,
    Unlinked { reason: String },
    Dropped { reason: String },
}

impl olu_core::BridgeFrame for DvFrame {
    fn stream_id(&self) -> u32 {
        u32::from(DvFrame::stream_id(self))
    }
    fn is_last(&self) -> bool {
        DvFrame::is_last(self)
    }
    fn src(&self) -> String {
        match self {
            DvFrame::Header { header, .. } => header.my.text(),
            DvFrame::Voice { .. } => String::new(),
        }
    }
    fn dst(&self) -> String {
        match self {
            DvFrame::Header { header, .. } => header.ur.text(),
            DvFrame::Voice { .. } => String::new(),
        }
    }
}
