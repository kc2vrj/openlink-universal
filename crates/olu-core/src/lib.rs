//! Shared types for OpenLink Universal: identifiers, ACLs, slots and call types.

pub mod acl;
pub mod net;

pub use acl::{Acl, AclError};
pub use net::IpNet;

use serde::{Deserialize, Serialize};

/// Smallest valid DMR subscriber/talkgroup ID (24-bit field).
pub const DMR_ID_MIN: u32 = 1;
/// Largest DMR ID accepted in ACLs (16776415, below the reserved 0xFFFCxx block).
pub const DMR_ID_MAX: u32 = 16_776_415;
/// Largest Homebrew peer (repeater) ID: the full 32-bit field.
pub const PEER_ID_MAX: u32 = u32::MAX;

/// DMR TDMA timeslot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Slot {
    #[serde(rename = "1")]
    One,
    #[serde(rename = "2")]
    Two,
}

impl Slot {
    pub fn from_number(n: u8) -> Option<Slot> {
        match n {
            1 => Some(Slot::One),
            2 => Some(Slot::Two),
            _ => None,
        }
    }
    pub fn number(self) -> u8 {
        match self {
            Slot::One => 1,
            Slot::Two => 2,
        }
    }
    pub fn index(self) -> usize {
        (self.number() - 1) as usize
    }
}

/// Call addressing type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallType {
    Group,
    /// Unit-to-unit (private) call.
    Private,
    /// Voice CSBK (bits 0x23 set on a data frame).
    Vcsbk,
}

/// Read a big-endian 24-bit integer.
pub fn be24(b: &[u8]) -> u32 {
    (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])
}

/// Write a big-endian 24-bit integer (the top byte of `v` is discarded).
pub fn put_be24(out: &mut [u8], v: u32) {
    out[0] = (v >> 16) as u8;
    out[1] = (v >> 8) as u8;
    out[2] = v as u8;
}

/// What a same-mode bridge router needs to know about a voice frame.
/// A stream id for a call whose protocol carries none on the wire. Ids are unique across the
/// whole process, so two systems of the same kind in one bridge never share one.
pub fn new_stream_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// 20 ms of 8 kHz audio, or the end of a transmission: the common frame of the analog
/// protocols (USRP, IAX2/AllStar).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcmFrame {
    pub stream_id: u32,
    /// 160 samples of little-endian signed 16-bit PCM (320 bytes); empty on the last frame.
    pub pcm: Vec<u8>,
    pub last: bool,
    /// Who is talking, when the protocol says (e.g. an AllStar node number).
    pub src: String,
    /// Where to, when the protocol says (e.g. a USRP talkgroup).
    pub dst: String,
    /// A DTMF digit (0-9, *, #, A-D) instead of audio: `pcm` is empty. It belongs to the
    /// transmission `stream_id` names; a digit outside any transmission comes as a stream of
    /// its own, ended at once.
    pub dtmf: Option<char>,
}

/// A DTMF digit: 0-9, *, #, A-D.
pub fn is_dtmf(c: char) -> bool {
    matches!(c, '0'..='9' | '*' | '#' | 'A'..='D')
}

/// Bytes in one [`PcmFrame`] of audio.
pub const PCM_FRAME_BYTES: usize = 320;

impl BridgeFrame for PcmFrame {
    fn stream_id(&self) -> u32 {
        self.stream_id
    }
    fn is_last(&self) -> bool {
        self.last
    }
    fn src(&self) -> String {
        self.src.clone()
    }
    fn dst(&self) -> String {
        self.dst.clone()
    }
}

pub trait BridgeFrame: Clone {
    /// Identifies the stream: from the wire where the protocol carries one, otherwise assigned by
    /// the adapter that received it.
    fn stream_id(&self) -> u32;
    fn is_last(&self) -> bool;
    /// Source as shown to people (callsign or ID).
    fn src(&self) -> String;
    fn dst(&self) -> String;
}
