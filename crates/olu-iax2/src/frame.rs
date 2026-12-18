//! IAX2 frames (RFC 5456): full frames with a 12-byte header, mini voice frames with a 4-byte
//! header, and information elements.

pub const FULL_HEADER: usize = 12;
pub const MINI_HEADER: usize = 4;
const FLAG_FULL: u16 = 0x8000;
const FLAG_RETRANS: u16 = 0x8000;

/// Frame types (the byte after the sequence numbers).
pub mod ftype {
    pub const DTMF: u8 = 1;
    pub const VOICE: u8 = 2;
    pub const VIDEO: u8 = 3;
    pub const CONTROL: u8 = 4;
    pub const NULL: u8 = 5;
    pub const IAX: u8 = 6;
    pub const TEXT: u8 = 7;
    pub const CNG: u8 = 10;
    pub const DTMF_BEGIN: u8 = 12;
}

/// IAX command subclasses.
pub mod cmd {
    pub const NEW: u32 = 1;
    pub const PING: u32 = 2;
    pub const PONG: u32 = 3;
    pub const ACK: u32 = 4;
    pub const HANGUP: u32 = 5;
    pub const REJECT: u32 = 6;
    pub const ACCEPT: u32 = 7;
    pub const AUTHREQ: u32 = 8;
    pub const AUTHREP: u32 = 9;
    pub const INVAL: u32 = 10;
    pub const LAGRQ: u32 = 11;
    pub const LAGRP: u32 = 12;
    pub const REGREQ: u32 = 13;
    pub const REGAUTH: u32 = 14;
    pub const REGACK: u32 = 15;
    pub const REGREJ: u32 = 16;
    pub const REGREL: u32 = 17;
    pub const VNAK: u32 = 18;
    pub const TXCNT: u32 = 23;
    pub const TXACC: u32 = 24;
    pub const QUELCH: u32 = 28;
    pub const UNQUELCH: u32 = 29;
    pub const POKE: u32 = 30;
    pub const UNSUPPORT: u32 = 33;
    pub const CALLTOKEN: u32 = 40;
}

/// Control subclasses.
pub mod control {
    pub const HANGUP: u32 = 1;
    pub const RINGING: u32 = 3;
    pub const ANSWER: u32 = 4;
    pub const BUSY: u32 = 5;
    pub const CONGESTION: u32 = 8;
    pub const KEY: u32 = 12;
    pub const UNKEY: u32 = 13;
}

/// Media format bits (CAPABILITY / FORMAT IEs, and voice subclasses).
pub mod format {
    pub const GSM: u64 = 1 << 1;
    pub const ULAW: u64 = 1 << 2;
    pub const ALAW: u64 = 1 << 3;
    pub const ADPCM: u64 = 1 << 5;
    pub const SLIN: u64 = 1 << 6;
}

/// Information element numbers.
pub mod ie {
    pub const CALLED_NUMBER: u8 = 1;
    pub const CALLING_NUMBER: u8 = 2;
    pub const CALLING_NAME: u8 = 4;
    pub const CALLED_CONTEXT: u8 = 5;
    pub const USERNAME: u8 = 6;
    pub const PASSWORD: u8 = 7;
    pub const CAPABILITY: u8 = 8;
    pub const FORMAT: u8 = 9;
    pub const VERSION: u8 = 11;
    pub const AUTHMETHODS: u8 = 14;
    pub const CHALLENGE: u8 = 15;
    pub const MD5_RESULT: u8 = 16;
    pub const APPARENT_ADDR: u8 = 18;
    pub const REFRESH: u8 = 19;
    pub const CAUSE: u8 = 22;
    pub const IAX_UNKNOWN: u8 = 23;
    pub const MSGCOUNT: u8 = 24;
    pub const DATETIME: u8 = 31;
    pub const CAUSECODE: u8 = 42;
    pub const CALLTOKEN: u8 = 54;
    pub const CAPABILITY2: u8 = 55;
    pub const FORMAT2: u8 = 56;
}

pub const AUTH_PLAINTEXT: u16 = 1;
pub const AUTH_MD5: u16 = 2;
pub const AUTH_RSA: u16 = 4;

/// Subclass byte: values below 0x80 as they are, powers of two as 0x80 | log2.
pub fn compress_subclass(v: u64) -> Option<u8> {
    if v < 0x80 {
        Some(v as u8)
    } else if v.is_power_of_two() {
        Some(0x80 | v.trailing_zeros() as u8)
    } else {
        None
    }
}

pub fn uncompress_subclass(c: u8) -> u64 {
    if c & 0x80 != 0 {
        let shift = c & 0x7F;
        if shift < 64 { 1u64 << shift } else { 0 }
    } else {
        u64::from(c)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullFrame {
    pub src_call: u16,
    pub dst_call: u16,
    pub retransmit: bool,
    pub ts: u32,
    pub oseq: u8,
    pub iseq: u8,
    pub ftype: u8,
    pub subclass: u64,
    pub payload: Vec<u8>,
}

impl FullFrame {
    pub fn is_iax(&self, c: u32) -> bool {
        self.ftype == ftype::IAX && self.subclass == u64::from(c)
    }

    /// Frames that do not advance the receiver's inbound sequence number and are never ACKed.
    pub fn is_unsequenced(&self) -> bool {
        self.ftype == ftype::IAX
            && [cmd::ACK, cmd::INVAL, cmd::VNAK, cmd::TXCNT, cmd::TXACC].contains(&(self.subclass as u32))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(FULL_HEADER + self.payload.len());
        v.extend_from_slice(&(FLAG_FULL | (self.src_call & 0x7FFF)).to_be_bytes());
        let dst = (self.dst_call & 0x7FFF) | if self.retransmit { FLAG_RETRANS } else { 0 };
        v.extend_from_slice(&dst.to_be_bytes());
        v.extend_from_slice(&self.ts.to_be_bytes());
        v.push(self.oseq);
        v.push(self.iseq);
        v.push(self.ftype);
        v.push(compress_subclass(self.subclass).unwrap_or(0));
        v.extend_from_slice(&self.payload);
        v
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MiniFrame {
    pub src_call: u16,
    pub ts: u16,
    pub payload: Vec<u8>,
}

impl MiniFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(MINI_HEADER + self.payload.len());
        v.extend_from_slice(&(self.src_call & 0x7FFF).to_be_bytes());
        v.extend_from_slice(&self.ts.to_be_bytes());
        v.extend_from_slice(&self.payload);
        v
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Full(FullFrame),
    Mini(MiniFrame),
}

impl Frame {
    /// Parse a datagram. Meta frames (trunking, video mini frames) are not supported and return
    /// None.
    pub fn parse(b: &[u8]) -> Option<Frame> {
        if b.len() < MINI_HEADER {
            return None;
        }
        let first = u16::from_be_bytes([b[0], b[1]]);
        if first & FLAG_FULL != 0 {
            if b.len() < FULL_HEADER {
                return None;
            }
            let dst = u16::from_be_bytes([b[2], b[3]]);
            Some(Frame::Full(FullFrame {
                src_call: first & 0x7FFF,
                dst_call: dst & 0x7FFF,
                retransmit: dst & FLAG_RETRANS != 0,
                ts: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
                oseq: b[8],
                iseq: b[9],
                ftype: b[10],
                subclass: uncompress_subclass(b[11]),
                payload: b[FULL_HEADER..].to_vec(),
            }))
        } else if first == 0 {
            None
        } else {
            Some(Frame::Mini(MiniFrame { src_call: first, ts: u16::from_be_bytes([b[2], b[3]]), payload: b[MINI_HEADER..].to_vec() }))
        }
    }
}

/// Information elements, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ies(pub Vec<(u8, Vec<u8>)>);

impl Ies {
    pub fn parse(b: &[u8]) -> Option<Ies> {
        let mut v = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if i + 2 > b.len() {
                return None;
            }
            let (id, len) = (b[i], b[i + 1] as usize);
            if i + 2 + len > b.len() {
                return None;
            }
            v.push((id, b[i + 2..i + 2 + len].to_vec()));
            i += 2 + len;
        }
        Some(Ies(v))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (id, data) in &self.0 {
            out.push(*id);
            out.push(data.len().min(255) as u8);
            out.extend_from_slice(&data[..data.len().min(255)]);
        }
        out
    }

    pub fn str(mut self, id: u8, s: &str) -> Ies {
        self.0.push((id, s.as_bytes().to_vec()));
        self
    }
    pub fn u16(mut self, id: u8, v: u16) -> Ies {
        self.0.push((id, v.to_be_bytes().to_vec()));
        self
    }
    pub fn u32(mut self, id: u8, v: u32) -> Ies {
        self.0.push((id, v.to_be_bytes().to_vec()));
        self
    }
    pub fn u8(mut self, id: u8, v: u8) -> Ies {
        self.0.push((id, vec![v]));
        self
    }
    pub fn empty(mut self, id: u8) -> Ies {
        self.0.push((id, vec![]));
        self
    }

    pub fn get(&self, id: u8) -> Option<&[u8]> {
        self.0.iter().find(|(i, _)| *i == id).map(|(_, d)| d.as_slice())
    }
    pub fn get_str(&self, id: u8) -> Option<String> {
        self.get(id).map(|d| String::from_utf8_lossy(d).trim_end_matches('\0').to_string())
    }
    pub fn get_u16(&self, id: u8) -> Option<u16> {
        self.get(id).filter(|d| d.len() == 2).map(|d| u16::from_be_bytes([d[0], d[1]]))
    }
    pub fn get_u32(&self, id: u8) -> Option<u32> {
        self.get(id).filter(|d| d.len() == 4).map(|d| u32::from_be_bytes([d[0], d[1], d[2], d[3]]))
    }
    /// A format bitfield from the 64-bit IE (version byte 0, then u64) or the 32-bit one.
    pub fn get_format(&self, wide: u8, narrow: u8) -> Option<u64> {
        if let Some(d) = self.get(wide).filter(|d| d.len() == 9 && d[0] == 0) {
            return Some(u64::from_be_bytes(d[1..9].try_into().expect("8 bytes")));
        }
        self.get_u32(narrow).map(u64::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subclass_compression() {
        assert_eq!(compress_subclass(4), Some(4));
        assert_eq!(compress_subclass(0x100), Some(0x88));
        assert_eq!(compress_subclass(0x101), None);
        assert_eq!(uncompress_subclass(0x88), 0x100);
        assert_eq!(uncompress_subclass(0x06), 6);
    }

    #[test]
    fn full_frame_layout() {
        let f = FullFrame {
            src_call: 2,
            dst_call: 0x1234,
            retransmit: true,
            ts: 0x01020304,
            oseq: 5,
            iseq: 6,
            ftype: ftype::IAX,
            subclass: u64::from(cmd::NEW),
            payload: Ies::default().u16(ie::VERSION, 2).str(ie::USERNAME, "radio").encode(),
        };
        let b = f.encode();
        assert_eq!(&b[..12], &[0x80, 0x02, 0x92, 0x34, 1, 2, 3, 4, 5, 6, 6, 1]);
        assert_eq!(&b[12..], &[11, 2, 0, 2, 6, 5, b'r', b'a', b'd', b'i', b'o']);
        assert_eq!(Frame::parse(&b), Some(Frame::Full(f)));
        let ies = Ies::parse(&b[12..]).unwrap();
        assert_eq!((ies.get_u16(ie::VERSION), ies.get_str(ie::USERNAME)), (Some(2), Some("radio".into())));
        assert!(Ies::parse(&[6, 5, b'r']).is_none());
    }

    #[test]
    fn mini_frame_layout() {
        let m = MiniFrame { src_call: 7, ts: 0xABCD, payload: vec![0xFF; 160] };
        let b = m.encode();
        assert_eq!(&b[..4], &[0, 7, 0xAB, 0xCD]);
        assert_eq!(Frame::parse(&b), Some(Frame::Mini(m)));
        assert_eq!(Frame::parse(&[0, 0, 1, 2, 3]), None);
    }

    #[test]
    fn wide_format_ie() {
        let mut d = vec![0];
        d.extend_from_slice(&format::ULAW.to_be_bytes());
        let ies = Ies(vec![(ie::FORMAT2, d)]).u32(ie::FORMAT, 8);
        assert_eq!(ies.get_format(ie::FORMAT2, ie::FORMAT), Some(format::ULAW));
        assert_eq!(Ies::default().u32(ie::FORMAT, 8).get_format(ie::FORMAT2, ie::FORMAT), Some(format::ALAW));
    }
}
