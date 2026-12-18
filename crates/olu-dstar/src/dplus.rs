//! DPlus packets. Each starts with a 2-byte little-endian word: the packet length in the low 13
//! bits and a type in the high bits (0x8000 for voice data). Voice is a DSVT packet after the
//! prefix: 58 bytes for a header, 29 for a voice frame. A 32-byte voice frame also marks the end
//! of a stream.
//!
//! Linking is two steps: connect (05 00 18 00 01), echoed by the reflector, then login (28 bytes:
//! 1C C0 04 00 | callsign, zero-padded to 16 bytes | "DV019999"), answered with 08 C0 04 00 and
//! "OKRW" (accepted) or another 4-character word (refused). Unlink is 05 00 18 00 00, echoed.
//! Keepalive is 03 60 00 both ways. A station does not pick a module when it links: it names one
//! in RPT2 when it talks, and receives every module's streams, keeping those addressed to its
//! module.

use crate::dsvt::{DvFrame, SEQ_LAST};
use crate::header::Call;

pub const CONNECT: [u8; 5] = [0x05, 0x00, 0x18, 0x00, 0x01];
pub const DISCONNECT: [u8; 5] = [0x05, 0x00, 0x18, 0x00, 0x00];
pub const KEEPALIVE: [u8; 3] = [0x03, 0x60, 0x00];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    Connect,
    Disconnect,
    Login { call: Call },
    LoginOk,
    LoginRefused,
    Keepalive,
    Dv(DvFrame),
}

impl Packet {
    pub fn parse(b: &[u8]) -> Option<Packet> {
        // The 32-byte end-of-stream frame is seen with a length byte of 0x20 or 0x1D.
        let len_ok = usize::from(b.first().copied().unwrap_or(0)) == b.len() || (b.len() == 32 && b[0] == 0x1D);
        if b.len() >= 6 && &b[2..6] == b"DSVT" && b[1] == 0x80 && len_ok {
            return match b.len() {
                29 => DvFrame::parse(&b[2..]).map(Packet::Dv),
                32 => match DvFrame::parse(&b[2..29])? {
                    DvFrame::Voice { stream_id, seq, ambe, data } => Some(Packet::Dv(DvFrame::Voice { stream_id, seq: seq | SEQ_LAST, ambe, data })),
                    DvFrame::Header { .. } => None,
                },
                _ => DvFrame::parse(&b[2..]).map(Packet::Dv),
            };
        }
        match b {
            _ if b == CONNECT => Some(Packet::Connect),
            _ if b == DISCONNECT => Some(Packet::Disconnect),
            _ if b == KEEPALIVE => Some(Packet::Keepalive),
            [0x1C, 0xC0, 0x04, 0x00, ..] if b.len() == 28 => {
                let raw: Vec<u8> = b[4..12].iter().map(|&c| if c == 0 { b' ' } else { c }).collect();
                Some(Packet::Login { call: Call::from_slice(&raw) })
            }
            [0x08, 0xC0, 0x04, 0x00, rest @ ..] if rest.len() == 4 => Some(if rest == b"OKRW" { Packet::LoginOk } else { Packet::LoginRefused }),
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Connect => CONNECT.to_vec(),
            Packet::Disconnect => DISCONNECT.to_vec(),
            Packet::Keepalive => KEEPALIVE.to_vec(),
            Packet::Login { call } => {
                let mut v = vec![0x1C, 0xC0, 0x04, 0x00];
                let mut cs = [0u8; 16];
                for (d, s) in cs.iter_mut().zip(call.text().bytes()) {
                    *d = s;
                }
                v.extend_from_slice(&cs);
                v.extend_from_slice(b"DV019999");
                v
            }
            Packet::LoginOk => [&[0x08, 0xC0, 0x04, 0x00][..], b"OKRW"].concat(),
            Packet::LoginRefused => [&[0x08, 0xC0, 0x04, 0x00][..], b"BUSY"].concat(),
            Packet::Dv(f) => {
                let d = f.encode();
                [&[(d.len() + 2) as u8, 0x80][..], &d].concat()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::Header;

    #[test]
    fn layouts() {
        let login = Packet::Login { call: Call::new("N0CALL") };
        let b = login.encode();
        assert_eq!(b.len(), 28);
        assert_eq!(&b[..10], &[0x1C, 0xC0, 0x04, 0x00, b'N', b'0', b'C', b'A', b'L', b'L']);
        assert_eq!(&b[10..20], &[0; 10]);
        assert_eq!(&b[20..], b"DV019999");
        for p in [Packet::Connect, Packet::Disconnect, Packet::Keepalive, login, Packet::LoginOk, Packet::LoginRefused] {
            assert_eq!(Packet::parse(&p.encode()), Some(p));
        }
        let mut h = Header { flags: [0; 3], rpt2: Call::new("REF999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new("W1AW"), suffix: *b"    ", crc: [0, 0] };
        h.fix_crc();
        let hf = Packet::Dv(DvFrame::Header { stream_id: 7, header: Box::new(h) });
        assert_eq!(&hf.encode()[..2], &[0x3A, 0x80]);
        let vf = Packet::Dv(DvFrame::Voice { stream_id: 7, seq: 3, ambe: [1; 9], data: [2; 3] });
        assert_eq!(&vf.encode()[..2], &[0x1D, 0x80]);
        for p in [hf, vf] {
            assert_eq!(Packet::parse(&p.encode()), Some(p));
        }
        // 32-byte end-of-stream form.
        let mut end = Packet::Dv(DvFrame::Voice { stream_id: 7, seq: 4, ambe: [0x55; 9], data: [0; 3] }).encode();
        end.extend_from_slice(&[0x55, 0x55, 0x55]);
        for len_byte in [0x20, 0x1D] {
            end[0] = len_byte;
            assert!(matches!(Packet::parse(&end), Some(Packet::Dv(f)) if f.is_last()));
        }
    }
}
