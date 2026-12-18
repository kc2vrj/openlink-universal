//! YSF network packets.
//!
//! Data frame, 155 bytes: "YSFD" | gateway callsign (10) | source callsign (10) | destination
//! callsign (10) | byte 34: frame counter << 1 | end-of-transmission bit | 120-byte radio frame
//! (5-byte sync, 25-byte FICH, 90-byte payload).
//!
//! Control: "YSFP"+callsign (poll, 14), "YSFU"+callsign (unlink, 14), "YSFS" status request (4)
//! and reply (42), "YSFO" options, "YSFI" info, "YSFV" registry acknowledgement.

use crate::fich::Fich;

pub const DATA_LEN: usize = 155;
pub const POLL_LEN: usize = 14;
pub const STATUS_REPLY_LEN: usize = 42;
pub const CALLSIGN_LEN: usize = 10;
pub const SYNC: [u8; 5] = [0xD4, 0x71, 0xC9, 0x63, 0x4D];

/// A 10-byte, space-padded callsign field.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Callsign(pub [u8; CALLSIGN_LEN]);

impl Callsign {
    pub fn new(s: &str) -> Callsign {
        let mut b = [b' '; CALLSIGN_LEN];
        for (d, s) in b.iter_mut().zip(s.bytes()) {
            *d = s;
        }
        Callsign(b)
    }
    pub fn from_slice(s: &[u8]) -> Callsign {
        let mut b = [b' '; CALLSIGN_LEN];
        b.copy_from_slice(&s[..CALLSIGN_LEN]);
        Callsign(b)
    }
    /// Printable text with trailing spaces and NULs removed; other non-printables become '?'.
    pub fn text(&self) -> String {
        let s: String = self.0.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else if c == 0 { ' ' } else { '?' }).collect();
        s.trim_end().to_string()
    }
    /// The base callsign: up to the first '-', '/' or space (gateways often append suffixes).
    pub fn base(&self) -> String {
        self.text().split(['-', '/', ' ']).next().unwrap_or("").to_string()
    }
}

impl std::fmt::Debug for Callsign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.text())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFrame {
    pub gateway: Callsign,
    pub src: Callsign,
    pub dst: Callsign,
    /// 7-bit frame counter.
    pub counter: u8,
    pub eot: bool,
    /// Sync, FICH and payload, passed through untouched.
    pub radio: [u8; 120],
    /// Stream ID assigned by the receiving adapter (YSF carries none on the wire). Not encoded.
    pub stream_id: u32,
}

impl DataFrame {
    pub fn parse(b: &[u8]) -> Option<DataFrame> {
        if b.len() != DATA_LEN || &b[..4] != b"YSFD" {
            return None;
        }
        let mut radio = [0u8; 120];
        radio.copy_from_slice(&b[35..155]);
        Some(DataFrame {
            gateway: Callsign::from_slice(&b[4..14]),
            src: Callsign::from_slice(&b[14..24]),
            dst: Callsign::from_slice(&b[24..34]),
            counter: b[34] >> 1,
            eot: b[34] & 1 != 0,
            radio,
            stream_id: 0,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(DATA_LEN);
        b.extend_from_slice(b"YSFD");
        b.extend_from_slice(&self.gateway.0);
        b.extend_from_slice(&self.src.0);
        b.extend_from_slice(&self.dst.0);
        b.push((self.counter << 1) | u8::from(self.eot));
        b.extend_from_slice(&self.radio);
        b
    }

    pub fn has_sync(&self) -> bool {
        self.radio[..5] == SYNC
    }

    pub fn fich(&self) -> Option<Fich> {
        Fich::decode(&self.radio[5..30])
    }

    /// Ends a transmission: EOT bit, or a terminator FICH.
    pub fn is_end(&self) -> bool {
        self.eot || self.fich().is_some_and(|f| f.fi == crate::fich::FI_TERMINATOR)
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
        self.src.text()
    }
    fn dst(&self) -> String {
        self.dst.text()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// 5-digit ID.
    pub id: u32,
    pub name: String,
    pub description: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    Poll(Callsign),
    Unlink(Callsign),
    Data(Box<DataFrame>),
    StatusRequest,
    StatusReply(Status),
    Options { callsign: Callsign, options: String },
    /// Info, registry acknowledgements and other recognised packets that need no action.
    Ignored([u8; 4]),
}

impl Packet {
    pub fn parse(b: &[u8]) -> Option<Packet> {
        if b.len() < 4 {
            return None;
        }
        let tag: [u8; 4] = b[..4].try_into().ok()?;
        match (&tag, b.len()) {
            (b"YSFD", DATA_LEN) => DataFrame::parse(b).map(|d| Packet::Data(Box::new(d))),
            (b"YSFP", n) if n >= POLL_LEN => Some(Packet::Poll(Callsign::from_slice(&b[4..14]))),
            (b"YSFU", n) if n >= POLL_LEN => Some(Packet::Unlink(Callsign::from_slice(&b[4..14]))),
            (b"YSFS", STATUS_REPLY_LEN) => {
                let s = std::str::from_utf8(&b[4..]).ok()?;
                Some(Packet::StatusReply(Status {
                    id: s.get(0..5)?.trim().parse().ok()?,
                    name: s.get(5..21)?.trim_end().into(),
                    description: s.get(21..35)?.trim_end().into(),
                    count: s.get(35..38)?.trim().parse().ok()?,
                }))
            }
            (b"YSFS", _) => Some(Packet::StatusRequest),
            (b"YSFO", n) if n >= POLL_LEN => Some(Packet::Options {
                callsign: Callsign::from_slice(&b[4..14]),
                options: String::from_utf8_lossy(&b[14..]).trim_end().to_string(),
            }),
            (b"YSFI" | b"YSFV", _) => Some(Packet::Ignored(tag)),
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Poll(c) => [&b"YSFP"[..], &c.0].concat(),
            Packet::Unlink(c) => [&b"YSFU"[..], &c.0].concat(),
            Packet::Data(d) => d.encode(),
            Packet::StatusRequest => b"YSFS".to_vec(),
            Packet::StatusReply(s) => {
                let t = format!("YSFS{:05}{:<16.16}{:<14.14}{:03}", s.id % 100_000, s.name, s.description, s.count.min(999));
                t.into_bytes()
            }
            Packet::Options { callsign, options } => {
                let mut v = [&b"YSFO"[..], &callsign.0].concat();
                let mut o = options.clone().into_bytes();
                o.resize(36, b' ');
                v.extend_from_slice(&o);
                v
            }
            Packet::Ignored(t) => t.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fich::{Fich, DT_VD_MODE2, FI_COMMUNICATIONS};

    pub fn sample(counter: u8, eot: bool) -> DataFrame {
        let mut radio = [0u8; 120];
        radio[..5].copy_from_slice(&SYNC);
        radio[5..30].copy_from_slice(&Fich { fi: FI_COMMUNICATIONS, dt: DT_VD_MODE2, fn_: 1, ft: 6, ..Default::default() }.encode());
        radio[30] = counter;
        DataFrame { gateway: Callsign::new("G0GW"), src: Callsign::new("N0CALL"), dst: Callsign::new("ALL"), counter, eot, radio, stream_id: 0 }
    }

    #[test]
    fn data_frame_layout() {
        let d = sample(5, true);
        let b = d.encode();
        assert_eq!(b.len(), 155);
        assert_eq!(&b[4..14], b"G0GW      ");
        assert_eq!(&b[14..24], b"N0CALL    ");
        assert_eq!(b[34], (5 << 1) | 1);
        assert_eq!(&b[35..40], &SYNC);
        assert_eq!(DataFrame::parse(&b).unwrap(), d);
        assert!(d.has_sync() && d.is_end());
        assert_eq!(d.fich().unwrap().dt, DT_VD_MODE2);
    }

    #[test]
    fn control_packets() {
        let c = Callsign::new("N0OLU");
        for p in [Packet::Poll(c), Packet::Unlink(c), Packet::StatusRequest, Packet::Options { callsign: c, options: "10".into() }] {
            assert_eq!(Packet::parse(&p.encode()), Some(p));
        }
        let st = Packet::StatusReply(Status { id: 12345, name: "OLU TEST".into(), description: "Loopback".into(), count: 3 });
        let b = st.encode();
        assert_eq!(b.len(), 42);
        assert_eq!(&b[..9], b"YSFS12345");
        assert_eq!(Packet::parse(&b), Some(st));
        assert_eq!(Packet::Poll(c).encode().len(), 14);
        assert_eq!(Callsign::new("G0ABC-RPT").base(), "G0ABC");
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 7;
        for len in 0..200 {
            for tag in [&b"YSFD"[..], b"YSFP", b"YSFU", b"YSFS", b"YSFO", b"YSFI", b"Q"] {
                let mut v = tag.to_vec();
                while v.len() < len {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    v.push((x >> 16) as u8);
                }
                v.truncate(len);
                if let Some(Packet::Data(d)) = Packet::parse(&v) {
                    let _ = d.fich();
                    let _ = d.is_end();
                }
            }
        }
    }
}
