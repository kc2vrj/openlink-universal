//! NXDN reflector network packets.
//!
//! Data, 43 bytes: "NXDND" | source ID (2, big-endian) | destination ID (2) | flags | 33-byte
//! NXDN frame. Flags: 0x01 group call, 0x02 data (not voice), 0x04 start of call, 0x08 end of
//! call.
//!
//! Poll and unlink, 17 bytes: "NXDNP" or "NXDNU" | callsign (10, space padded) | talkgroup (2).
//! A reflector answers a poll by echoing it.
//!
//! The 33-byte frame starts with the LICH byte. A voice call's header and trailer have LICH 0x81
//! or 0x83 and carry the layer-3 message from byte 5: message type (0x01 VCALL, 0x08 TX_REL),
//! call options, flags (0x20 group), source ID (bytes 8-9) and destination ID (bytes 10-11).

pub const DATA_LEN: usize = 43;
pub const POLL_LEN: usize = 17;
pub const FRAME_LEN: usize = 33;

pub const FLAG_GROUP: u8 = 0x01;
pub const FLAG_DATA: u8 = 0x02;
pub const FLAG_START: u8 = 0x04;
pub const FLAG_END: u8 = 0x08;

pub const MSG_VCALL: u8 = 0x01;
pub const MSG_TX_REL: u8 = 0x08;

/// A 10-byte, space-padded callsign field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Callsign(pub [u8; 10]);

impl Callsign {
    pub fn new(s: &str) -> Callsign {
        let mut b = [b' '; 10];
        for (d, s) in b.iter_mut().zip(s.bytes()) {
            *d = s.to_ascii_uppercase();
        }
        Callsign(b)
    }
    pub fn text(&self) -> String {
        let s: String = self.0.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '?' }).collect();
        s.trim_end().to_string()
    }
}

impl std::fmt::Debug for Callsign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.text())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFrame {
    pub src: u16,
    pub dst: u16,
    pub flags: u8,
    pub frame: [u8; FRAME_LEN],
    /// Assigned locally (NXDN carries no stream ID); not encoded.
    pub stream_id: u32,
}

impl DataFrame {
    pub fn is_group(&self) -> bool {
        self.flags & FLAG_GROUP != 0
    }
    pub fn is_start(&self) -> bool {
        self.flags & FLAG_START != 0
    }
    pub fn is_end(&self) -> bool {
        self.flags & FLAG_END != 0
    }

    /// Header or trailer carrying a layer-3 VCALL / TX_REL message.
    fn has_call_message(&self) -> bool {
        matches!(self.frame[0], 0x81 | 0x83) && matches!(self.frame[5], MSG_VCALL | MSG_TX_REL)
    }

    /// Re-address to a group: the packet's destination and, in a header or trailer, the layer-3
    /// destination too.
    pub fn set_group_destination(&mut self, tg: u16) {
        self.dst = tg;
        self.flags |= FLAG_GROUP;
        if self.has_call_message() {
            crate::voice::readdress(&mut self.frame, tg);
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(DATA_LEN);
        v.extend_from_slice(b"NXDND");
        v.extend_from_slice(&self.src.to_be_bytes());
        v.extend_from_slice(&self.dst.to_be_bytes());
        v.push(self.flags);
        v.extend_from_slice(&self.frame);
        v
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    Poll { callsign: Callsign, tg: u16 },
    Unlink { callsign: Callsign, tg: u16 },
    Data(Box<DataFrame>),
}

impl Packet {
    pub fn parse(b: &[u8]) -> Option<Packet> {
        if b.len() < 5 {
            return None;
        }
        match (&b[..5], b.len()) {
            (b"NXDND", DATA_LEN) => {
                let mut frame = [0u8; FRAME_LEN];
                frame.copy_from_slice(&b[10..]);
                Some(Packet::Data(Box::new(DataFrame {
                    src: u16::from_be_bytes([b[5], b[6]]),
                    dst: u16::from_be_bytes([b[7], b[8]]),
                    flags: b[9],
                    frame,
                    stream_id: 0,
                })))
            }
            (b"NXDNP" | b"NXDNU", POLL_LEN) => {
                let mut c = [0u8; 10];
                c.copy_from_slice(&b[5..15]);
                let callsign = Callsign(c);
                let tg = u16::from_be_bytes([b[15], b[16]]);
                Some(if b[4] == b'P' { Packet::Poll { callsign, tg } } else { Packet::Unlink { callsign, tg } })
            }
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Poll { callsign, tg } | Packet::Unlink { callsign, tg } => {
                let tag: &[u8] = if matches!(self, Packet::Poll { .. }) { b"NXDNP" } else { b"NXDNU" };
                [tag, &callsign.0, &tg.to_be_bytes()].concat()
            }
            Packet::Data(f) => f.encode(),
        }
    }
}

impl olu_core::BridgeFrame for DataFrame {
    fn stream_id(&self) -> u32 {
        self.stream_id
    }
    fn is_last(&self) -> bool {
        self.is_end()
    }
    fn src(&self) -> String {
        self.src.to_string()
    }
    fn dst(&self) -> String {
        self.dst.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn header(src: u16, dst: u16, msg: u8) -> DataFrame {
        let mut frame = [0u8; FRAME_LEN];
        frame[0] = 0x81;
        frame[5] = msg;
        frame[7] = 0x20;
        frame[8..10].copy_from_slice(&src.to_be_bytes());
        frame[10..12].copy_from_slice(&dst.to_be_bytes());
        let end = if msg == MSG_TX_REL { FLAG_END } else { FLAG_START };
        DataFrame { src, dst, flags: FLAG_GROUP | end, frame, stream_id: 0 }
    }

    #[test]
    fn layouts() {
        let p = Packet::Poll { callsign: Callsign::new("N0CALL"), tg: 10200 };
        let b = p.encode();
        assert_eq!(b, [&b"NXDNPN0CALL    "[..], &[0x27, 0xD8]].concat());
        assert_eq!(Packet::parse(&b), Some(p));
        let u = Packet::Unlink { callsign: Callsign::new("N0CALL"), tg: 1 };
        assert_eq!(Packet::parse(&u.encode()), Some(u));
        let d = Packet::Data(Box::new(header(1234, 10200, MSG_VCALL)));
        let b = d.encode();
        assert_eq!(b.len(), 43);
        assert_eq!(&b[5..10], &[0x04, 0xD2, 0x27, 0xD8, 0x05]);
        assert_eq!(Packet::parse(&b), Some(d));
        assert!(Packet::parse(&b[..42]).is_none());
        assert!(Packet::parse(b"NXD").is_none());
    }

    #[test]
    fn readdress_header() {
        let mut h = header(1234, 10200, MSG_VCALL);
        h.set_group_destination(65000);
        assert_eq!((h.dst, &h.frame[10..12]), (65000, &[0xFD, 0xE8][..]));
        // Voice frames: only the packet destination changes.
        let mut v = DataFrame { src: 1, dst: 2, flags: FLAG_GROUP, frame: [0xAE; FRAME_LEN], stream_id: 0 };
        v.set_group_destination(65000);
        assert_eq!((v.dst, v.frame), (65000, [0xAE; FRAME_LEN]));
    }
}
