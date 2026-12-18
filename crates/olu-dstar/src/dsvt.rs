//! "DSVT" voice packets used by DExtra (and, wrapped, by DPlus):
//! header 56 bytes: "DSVT" 0x10 00 00 00 0x20 | 3 band bytes | stream ID (2, low byte first) |
//! 0x80 | 41-byte header. Voice 27 bytes: "DSVT" 0x20 00 00 00 0x20 | 3 band bytes | stream ID |
//! sequence (0..20, 0x40 on the last frame) | 9 bytes AMBE | 3 bytes slow data.

use crate::header::Header;

pub const DSVT_HEADER_LEN: usize = 56;
pub const DSVT_VOICE_LEN: usize = 27;
/// Sequence bit that marks the last voice frame.
pub const SEQ_LAST: u8 = 0x40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DvFrame {
    Header { stream_id: u16, header: Box<Header> },
    Voice { stream_id: u16, seq: u8, ambe: [u8; 9], data: [u8; 3] },
}

impl DvFrame {
    pub fn stream_id(&self) -> u16 {
        match self {
            DvFrame::Header { stream_id, .. } | DvFrame::Voice { stream_id, .. } => *stream_id,
        }
    }

    pub fn is_last(&self) -> bool {
        matches!(self, DvFrame::Voice { seq, .. } if seq & SEQ_LAST != 0)
    }

    pub fn parse(b: &[u8]) -> Option<DvFrame> {
        if b.len() < 15 || &b[..4] != b"DSVT" || b[8] != 0x20 {
            return None;
        }
        let stream_id = u16::from_le_bytes([b[12], b[13]]);
        match (b[4], b.len()) {
            (0x10, DSVT_HEADER_LEN) => Some(DvFrame::Header { stream_id, header: Box::new(Header::parse(&b[15..56])?) }),
            (0x20, DSVT_VOICE_LEN) => {
                let mut ambe = [0u8; 9];
                ambe.copy_from_slice(&b[15..24]);
                Some(DvFrame::Voice { stream_id, seq: b[14], ambe, data: [b[24], b[25], b[26]] })
            }
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(DSVT_HEADER_LEN);
        v.extend_from_slice(b"DSVT");
        match self {
            DvFrame::Header { stream_id, header } => {
                v.extend_from_slice(&[0x10, 0, 0, 0, 0x20, 0, 0x01, 0x02]);
                v.extend_from_slice(&stream_id.to_le_bytes());
                v.push(0x80);
                let mut h = header.as_ref().clone();
                if h.crc != [0xFF, 0xFF] {
                    h.fix_crc();
                }
                let mut enc = h.encode();
                enc[39..41].copy_from_slice(&h.crc);
                v.extend_from_slice(&enc);
            }
            DvFrame::Voice { stream_id, seq, ambe, data } => {
                v.extend_from_slice(&[0x20, 0, 0, 0, 0x20, 0, 0x01, 0x02]);
                v.extend_from_slice(&stream_id.to_le_bytes());
                v.push(*seq);
                v.extend_from_slice(ambe);
                v.extend_from_slice(data);
            }
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::Call;

    #[test]
    fn dsvt_layouts() {
        let h = Header { flags: [0; 3], rpt2: Call::new("XRF999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new("W1AW"), suffix: *b"    ", crc: [0, 0] };
        let f = DvFrame::Header { stream_id: 0x1234, header: Box::new(h) };
        let b = f.encode();
        assert_eq!(b.len(), 56);
        assert_eq!(&b[12..15], &[0x34, 0x12, 0x80]);
        let DvFrame::Header { header, .. } = DvFrame::parse(&b).unwrap() else { panic!() };
        assert!(header.crc_ok(), "encode computes the CRC");
        let v = DvFrame::Voice { stream_id: 0x1234, seq: 20 | SEQ_LAST, ambe: [7; 9], data: [0x55, 0x2D, 0x16] };
        let b = v.encode();
        assert_eq!(b.len(), 27);
        assert_eq!(DvFrame::parse(&b), Some(v.clone()));
        assert!(v.is_last());
    }
}
