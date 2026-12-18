//! USRP networking for OpenLink Universal: the packet format and a sans-IO endpoint. USRP is a
//! point-to-point link carrying 8 kHz 16-bit PCM in 20 ms frames, with key and unkey, as used by
//! AllStar nodes and analog/digital gateways.

pub mod endpoint;
pub mod packet;

pub use endpoint::{Endpoint, EndpointConfig, Stats};
pub use packet::{Kind, Packet};

use std::net::SocketAddr;

/// USRP audio is the common 8 kHz PCM frame; `dst` carries the talkgroup.
pub use olu_core::PcmFrame as AudioFrame;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send(SocketAddr, Vec<u8>),
    Received(AudioFrame),
    Event(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Text {
        text: String,
    },
    Dtmf {
        digit: char,
    },
    /// A transmission ended without an unkey.
    RxTimeout,
}

