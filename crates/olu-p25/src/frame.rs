//! P25 Phase 1 reflector network packets.
//!
//! Voice travels as one UDP packet per record, each carrying one 11-byte IMBE frame. LDU1 is
//! records 0x62-0x6A and LDU2 records 0x6B-0x73, nine each, 20 ms per record. Record 0x64 carries
//! the link-control format (byte 1; 0x00 is a group call), 0x65 the destination talkgroup and
//! 0x66 the source ID (bytes 1-3, big-endian). Record 0x70 carries the encryption algorithm ID
//! (byte 1; 0x80 is unencrypted) and key ID. Record 0x80 ends a call.
//!
//! Poll and unlink, 11 bytes: 0xF0 or 0xF1, then a 10-byte space-padded callsign. A reflector
//! answers a poll by echoing it.

pub const POLL_LEN: usize = 11;
pub const IMBE_LEN: usize = 11;
pub const END: u8 = 0x80;
pub const LDU1_FIRST: u8 = 0x62;
pub const REC_LCF: u8 = 0x64;
pub const REC_DST: u8 = 0x65;
pub const REC_SRC: u8 = 0x66;
pub const REC_ALGID: u8 = 0x70;
/// Algorithm ID of an unencrypted call.
pub const ALGID_CLEAR: u8 = 0x80;
/// Protected (encrypted link control) bit of the LCF.
pub const LCF_PROTECTED: u8 = 0x80;

/// Length of a record of type `kind`, if it is one.
pub fn record_len(kind: u8) -> Option<usize> {
    match kind {
        0x62 | 0x6B => Some(22),
        0x63 | 0x6C => Some(14),
        0x6A | 0x73 => Some(16),
        0x64..=0x69 | 0x6D..=0x72 | END => Some(17),
        _ => None,
    }
}

/// Offset of the IMBE frame in a voice record.
pub fn imbe_offset(kind: u8) -> Option<usize> {
    match kind {
        0x62 | 0x6B => Some(10),
        0x63 | 0x6C => Some(1),
        0x6A | 0x73 => Some(4),
        0x64..=0x69 | 0x6D..=0x72 => Some(5),
        _ => None,
    }
}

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

fn id24(b: &[u8]) -> u32 {
    u32::from(b[1]) << 16 | u32::from(b[2]) << 8 | u32::from(b[3])
}

/// One voice or end record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFrame {
    pub rec: Vec<u8>,
    /// Assigned locally (P25 carries no stream ID); not encoded.
    pub stream_id: u32,
    /// Call source and destination as last seen in this stream; not encoded.
    pub src: u32,
    pub dst: u32,
}

impl DataFrame {
    pub fn new(rec: Vec<u8>) -> Option<DataFrame> {
        (record_len(*rec.first()?) == Some(rec.len())).then_some(DataFrame { rec, stream_id: 0, src: 0, dst: 0 })
    }
    pub fn encode(&self) -> Vec<u8> {
        self.rec.clone()
    }
    pub fn kind(&self) -> u8 {
        self.rec[0]
    }
    pub fn is_end(&self) -> bool {
        self.kind() == END
    }
    pub fn imbe(&self) -> Option<&[u8]> {
        imbe_offset(self.kind()).map(|o| &self.rec[o..o + IMBE_LEN])
    }
    /// Destination talkgroup, in a 0x65 record.
    pub fn record_dst(&self) -> Option<u32> {
        (self.kind() == REC_DST).then(|| id24(&self.rec))
    }
    /// Source ID, in a 0x66 record.
    pub fn record_src(&self) -> Option<u32> {
        (self.kind() == REC_SRC).then(|| id24(&self.rec))
    }
    /// The record says the call is encrypted: a protected LCF, or an algorithm ID other than
    /// "unencrypted".
    pub fn shows_encryption(&self) -> bool {
        match self.kind() {
            REC_LCF => self.rec[1] & LCF_PROTECTED != 0,
            REC_ALGID => self.rec[1] != ALGID_CLEAR,
            _ => false,
        }
    }
    /// Re-address to a talkgroup: the 0x65 destination, and a group-call LCF in 0x64.
    pub fn set_group_destination(&mut self, tg: u32) {
        match self.kind() {
            REC_DST => self.rec[1..4].copy_from_slice(&tg.to_be_bytes()[1..]),
            REC_LCF => self.rec[1] = 0x00,
            _ => {}
        }
        self.dst = tg;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    Poll(Callsign),
    Unlink(Callsign),
    Data(Box<DataFrame>),
}

impl Packet {
    pub fn parse(b: &[u8]) -> Option<Packet> {
        match (b.first()?, b.len()) {
            (0xF0, POLL_LEN) => Some(Packet::Poll(Callsign(b[1..11].try_into().ok()?))),
            (0xF1, POLL_LEN) => Some(Packet::Unlink(Callsign(b[1..11].try_into().ok()?))),
            _ => DataFrame::new(b.to_vec()).map(|f| Packet::Data(Box::new(f))),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Poll(c) => [&[0xF0][..], &c.0].concat(),
            Packet::Unlink(c) => [&[0xF1][..], &c.0].concat(),
            Packet::Data(f) => f.rec.clone(),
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

    #[test]
    fn records() {
        let mut lens = vec![];
        for k in 0x62..=0x73u8 {
            let n = record_len(k).unwrap();
            lens.push(n);
            let o = imbe_offset(k).unwrap();
            assert!(o + IMBE_LEN <= n, "{k:#x}");
        }
        assert_eq!(lens.iter().sum::<usize>(), 2 * (22 + 14 + 6 * 17 + 16));
        assert!(record_len(0x61).is_none() && record_len(0x74).is_none());
        let mut d = DataFrame::new(vec![0x65, 0, 0x27, 0xD8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]).unwrap();
        assert_eq!(d.record_dst(), Some(10200));
        d.set_group_destination(0x01_0203);
        assert_eq!(&d.rec[1..4], &[1, 2, 3]);
        assert!(DataFrame::new(vec![0x65; 16]).is_none());
    }

    #[test]
    fn control() {
        let p = Packet::Poll(Callsign::new("N0CALL"));
        assert_eq!(p.encode(), b"\xF0N0CALL    ");
        assert_eq!(Packet::parse(&p.encode()), Some(p));
        let u = Packet::Unlink(Callsign::new("N0CALL"));
        assert_eq!(Packet::parse(&u.encode()), Some(u));
        assert!(Packet::parse(&[]).is_none());
        assert!(Packet::parse(&[0xF0; 5]).is_none());
        for len in 0..30 {
            for k in [0x62u8, 0x80, 0xF0, 0x00] {
                let _ = Packet::parse(&[vec![k], vec![0; len]].concat());
            }
        }
    }
}
