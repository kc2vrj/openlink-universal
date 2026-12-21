//! M17 IP frames: the 54-byte stream frame and the reflector control messages.
//!
//! Stream frame: "M17 " | stream ID (2) | DST (6) | SRC (6) | TYPE (2) | META (14) | FN (2) |
//! payload (16) | CRC (2, over the preceding 52 bytes). The LSF CRC is not carried over IP.

use crate::address::Address;
use crate::crc::crc16;

pub const STREAM_FRAME_LEN: usize = 54;
/// Frame-number bit that marks the last frame of a stream.
pub const FN_LAST: u16 = 0x8000;

/// LSF TYPE field (16 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeField(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataType {
    Reserved,
    Data,
    /// Codec 2 at 3200 bit/s: 16 bytes of speech per 40 ms frame.
    Voice3200,
    /// Codec 2 at 1600 bit/s plus 8 bytes of data.
    VoiceData1600,
}

impl TypeField {
    pub const VOICE_3200: TypeField = TypeField(0x0005);
    pub const VOICE_DATA_1600: TypeField = TypeField(0x0007);

    pub fn is_stream(self) -> bool {
        self.0 & 1 != 0
    }
    pub fn data_type(self) -> DataType {
        match (self.0 >> 1) & 3 {
            1 => DataType::Data,
            2 => DataType::Voice3200,
            3 => DataType::VoiceData1600,
            _ => DataType::Reserved,
        }
    }
    /// 0 = none, 1 = scrambler, 2 = AES, 3 = other.
    pub fn encryption(self) -> u8 {
        ((self.0 >> 3) & 3) as u8
    }
    pub fn can(self) -> u8 {
        ((self.0 >> 7) & 0xF) as u8
    }
    pub fn signed(self) -> bool {
        self.0 & (1 << 11) != 0
    }
}

/// The 28 LSF bytes carried in an IP stream frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lsf {
    pub dst: Address,
    pub src: Address,
    pub type_field: TypeField,
    pub meta: [u8; 14],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFrame {
    pub stream_id: u16,
    pub lsf: Lsf,
    /// Frame number including the last-frame bit.
    pub fn_: u16,
    pub payload: [u8; 16],
}

impl StreamFrame {
    pub fn is_last(&self) -> bool {
        self.fn_ & FN_LAST != 0
    }
    pub fn frame_number(&self) -> u16 {
        self.fn_ & !FN_LAST
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(STREAM_FRAME_LEN);
        b.extend_from_slice(b"M17 ");
        b.extend_from_slice(&self.stream_id.to_be_bytes());
        b.extend_from_slice(&self.lsf.dst.to_bytes());
        b.extend_from_slice(&self.lsf.src.to_bytes());
        b.extend_from_slice(&self.lsf.type_field.0.to_be_bytes());
        b.extend_from_slice(&self.lsf.meta);
        b.extend_from_slice(&self.fn_.to_be_bytes());
        b.extend_from_slice(&self.payload);
        let crc = crc16(&b);
        b.extend_from_slice(&crc.to_be_bytes());
        b
    }

    pub fn parse(b: &[u8]) -> Result<StreamFrame, FrameError> {
        if b.len() != STREAM_FRAME_LEN || &b[..4] != b"M17 " {
            return Err(FrameError::Length(b.len()));
        }
        // MMDVM-Host and M17Gateway send 0x0000 here ("dummy CRC"; the gateway also rewrites
        // the destination after it), so a zero field means "not given", as other reflectors take it.
        let want = u16::from_be_bytes([b[52], b[53]]);
        if want != 0 && crc16(&b[..52]) != want {
            return Err(FrameError::Crc);
        }
        let mut meta = [0u8; 14];
        meta.copy_from_slice(&b[20..34]);
        let mut payload = [0u8; 16];
        payload.copy_from_slice(&b[36..52]);
        Ok(StreamFrame {
            stream_id: u16::from_be_bytes([b[4], b[5]]),
            lsf: Lsf {
                dst: Address::from_bytes(&b[6..12]),
                src: Address::from_bytes(&b[12..18]),
                type_field: TypeField(u16::from_be_bytes([b[18], b[19]])),
                meta,
            },
            fn_: u16::from_be_bytes([b[34], b[35]]),
            payload,
        })
    }
}

impl olu_core::BridgeFrame for StreamFrame {
    fn stream_id(&self) -> u32 {
        u32::from(self.stream_id)
    }
    fn is_last(&self) -> bool {
        StreamFrame::is_last(self)
    }
    fn src(&self) -> String {
        self.lsf.src.to_string()
    }
    fn dst(&self) -> String {
        self.lsf.dst.to_string()
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("bad length or magic ({0} bytes)")]
    Length(usize),
    #[error("CRC mismatch")]
    Crc,
    #[error("unknown message")]
    Unknown,
}

/// Every message on an M17 reflector link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// Client → reflector: link `callsign` to `module`.
    Conn { callsign: Address, module: char },
    /// Client → reflector: link listen-only.
    Lstn { callsign: Address, module: char },
    Ackn,
    Nack,
    /// Reflector → client keepalive (carries the reflector's callsign).
    Ping { callsign: Address },
    /// Client → reflector keepalive answer.
    Pong { callsign: Address },
    /// Unlink request (with callsign) or acknowledgement (bare).
    Disc { callsign: Option<Address> },
    Stream(StreamFrame),
}

impl Packet {
    pub fn parse(b: &[u8]) -> Result<Packet, FrameError> {
        if b.len() < 4 {
            return Err(FrameError::Length(b.len()));
        }
        let call = || Address::from_bytes(&b[4..10]);
        let module = |m: u8| (m as char).is_ascii_uppercase().then_some(m as char).ok_or(FrameError::Unknown);
        match (&b[..4], b.len()) {
            (b"M17 ", _) => StreamFrame::parse(b).map(Packet::Stream),
            (b"CONN", 11) => Ok(Packet::Conn { callsign: call(), module: module(b[10])? }),
            (b"LSTN", 11) => Ok(Packet::Lstn { callsign: call(), module: module(b[10])? }),
            (b"ACKN", 4) => Ok(Packet::Ackn),
            (b"NACK", 4) => Ok(Packet::Nack),
            (b"PING", 10) => Ok(Packet::Ping { callsign: call() }),
            (b"PONG", 10) => Ok(Packet::Pong { callsign: call() }),
            (b"DISC", 10) => Ok(Packet::Disc { callsign: Some(call()) }),
            (b"DISC", 4) => Ok(Packet::Disc { callsign: None }),
            _ => Err(FrameError::Unknown),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let with = |tag: &[u8], a: &Address| [tag, &a.to_bytes()[..]].concat();
        match self {
            Packet::Conn { callsign, module } => [with(b"CONN", callsign), vec![*module as u8]].concat(),
            Packet::Lstn { callsign, module } => [with(b"LSTN", callsign), vec![*module as u8]].concat(),
            Packet::Ackn => b"ACKN".to_vec(),
            Packet::Nack => b"NACK".to_vec(),
            Packet::Ping { callsign } => with(b"PING", callsign),
            Packet::Pong { callsign } => with(b"PONG", callsign),
            Packet::Disc { callsign: Some(c) } => with(b"DISC", c),
            Packet::Disc { callsign: None } => b"DISC".to_vec(),
            Packet::Stream(f) => f.encode(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> StreamFrame {
        StreamFrame {
            stream_id: 0xBEEF,
            lsf: Lsf { dst: Address::parse("M17-OLU C").unwrap(), src: Address::parse("N0CALL").unwrap(), type_field: TypeField::VOICE_3200, meta: [0; 14] },
            fn_: 3,
            payload: [0x42; 16],
        }
    }

    #[test]
    fn stream_frame_layout_and_crc() {
        let f = frame();
        let b = f.encode();
        assert_eq!(b.len(), 54);
        assert_eq!(&b[..6], &[b'M', b'1', b'7', b' ', 0xBE, 0xEF]);
        assert_eq!(&b[18..20], &[0x00, 0x05]);
        assert_eq!(&b[34..36], &[0x00, 0x03]);
        // A CRC over the whole frame including its CRC field is zero (spec property).
        assert_eq!(crc16(&b), 0);
        assert_eq!(StreamFrame::parse(&b).unwrap(), f);
        let mut bad = b.clone();
        bad[40] ^= 1;
        assert_eq!(StreamFrame::parse(&bad), Err(FrameError::Crc));
        // A hotspot's frame: no CRC (zero), destination rewritten by its gateway.
        let mut hotspot = b.clone();
        hotspot[6] ^= 1;
        hotspot[52] = 0;
        hotspot[53] = 0;
        assert_eq!(StreamFrame::parse(&hotspot).unwrap().payload, f.payload);
    }

    #[test]
    fn type_field_bits() {
        let t = TypeField::VOICE_3200;
        assert!(t.is_stream());
        assert_eq!((t.data_type(), t.encryption(), t.can(), t.signed()), (DataType::Voice3200, 0, 0, false));
        let t = TypeField(0x0007 | (2 << 3) | (9 << 7) | (1 << 11));
        assert_eq!((t.data_type(), t.encryption(), t.can(), t.signed()), (DataType::VoiceData1600, 2, 9, true));
    }

    #[test]
    fn control_round_trips() {
        let c = Address::parse("N0CALL").unwrap();
        for p in [
            Packet::Conn { callsign: c, module: 'C' },
            Packet::Lstn { callsign: c, module: 'A' },
            Packet::Ackn,
            Packet::Nack,
            Packet::Ping { callsign: c },
            Packet::Pong { callsign: c },
            Packet::Disc { callsign: Some(c) },
            Packet::Disc { callsign: None },
            Packet::Stream(frame()),
        ] {
            assert_eq!(Packet::parse(&p.encode()).unwrap(), p);
        }
        assert_eq!(Packet::Conn { callsign: c, module: 'C' }.encode().len(), 11);
        assert!(Packet::parse(b"CONNxxxxxx1").is_err(), "module must be A-Z");
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 1;
        for len in 0..80 {
            for tag in [&b"M17 "[..], b"CONN", b"LSTN", b"PING", b"PONG", b"DISC", b"ACKN", b"zz"] {
                let mut v = tag.to_vec();
                while v.len() < len {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    v.push((x >> 16) as u8);
                }
                v.truncate(len);
                let _ = Packet::parse(&v);
            }
        }
    }
}
