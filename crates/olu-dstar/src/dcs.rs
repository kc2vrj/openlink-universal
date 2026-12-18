//! DCS packets. Voice, 100 bytes: "0001" | header without CRC (39) | stream ID (2, low byte
//! first) | sequence (0x40 on the last frame) | AMBE (9) | slow data (3) | frame counter (3, low
//! byte first) | 0x01 | 38 zero bytes. Every voice packet repeats the header.
//!
//! Link, 519 bytes: station callsign (7) + space | station module | target module | 0 |
//! reflector callsign (8) | 500 bytes of free text. Unlink, 19 bytes: the same 19-byte prefix with
//! a space as the target module (11-byte form also accepted). Reply, 14 bytes: station (8) |
//! station module | target module | "ACK\0" / "NAK\0". Keepalive from a station, 17 bytes:
//! station (8) | 0 | reflector (8); from a reflector, 22 bytes: reflector (7) + module | space |
//! station (7) + module | module | 0x0A 0x00 0x20 0x20; some reflectors also send a bare 9-byte
//! callsign.

use crate::header::{Call, Header};

pub const VOICE_LEN: usize = 100;
pub const LINK_LEN: usize = 519;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// `call` carries the station's module in byte 7; `reflector` is the reflector callsign.
    Link { call: Call, target: u8, reflector: Call },
    Unlink { call: Call },
    Ack { call: Call, target: u8 },
    Nak { call: Call, target: u8 },
    /// Keepalive; `call` is the sender's callsign (8 bytes).
    Keepalive { call: Call },
    Voice { header: Box<Header>, stream_id: u16, seq: u8, ambe: [u8; 9], data: [u8; 3], counter: u32 },
}

fn station(b: &[u8]) -> Call {
    let mut c = Call::from_slice(&b[..8]);
    c.0[7] = b[8];
    c
}

fn station_bytes(call: &Call) -> [u8; 9] {
    let mut v = [b' '; 9];
    v[..7].copy_from_slice(&call.0[..7]);
    v[8] = call.0[7];
    v
}

impl Packet {
    pub fn parse(b: &[u8]) -> Option<Packet> {
        if b.len() >= VOICE_LEN && &b[..4] == b"0001" {
            let mut hb = b[4..43].to_vec();
            hb.extend_from_slice(&[0xFF, 0xFF]);
            let mut header = Header::parse(&hb)?;
            header.fix_crc();
            let mut ambe = [0u8; 9];
            ambe.copy_from_slice(&b[46..55]);
            return Some(Packet::Voice {
                header: Box::new(header),
                stream_id: u16::from_le_bytes([b[43], b[44]]),
                seq: b[45],
                ambe,
                data: [b[55], b[56], b[57]],
                counter: u32::from(b[58]) | u32::from(b[59]) << 8 | u32::from(b[60]) << 16,
            });
        }
        match b.len() {
            LINK_LEN => Some(Packet::Link { call: station(b), target: b[9], reflector: Call::from_slice(&b[11..19]) }),
            19 => Some(Packet::Unlink { call: station(b) }),
            11 if b[9] == b' ' => Some(Packet::Unlink { call: station(b) }),
            14 if &b[10..14] == b"ACK\0" => Some(Packet::Ack { call: station(b), target: b[9] }),
            14 if &b[10..14] == b"NAK\0" => Some(Packet::Nak { call: station(b), target: b[9] }),
            9 | 17 | 22 => Some(Packet::Keepalive { call: Call::from_slice(&b[..8]) }),
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Link { call, target, reflector } => {
                let mut v = [&station_bytes(call)[..], &[*target, 0], &reflector.0].concat();
                let text = b"<table><tr><td>OpenLink Universal</td></tr></table>";
                v.extend_from_slice(text);
                v.resize(LINK_LEN, 0);
                v
            }
            Packet::Unlink { call } => [&station_bytes(call)[..], &[b' ', 0], &[b' '; 8]].concat(),
            Packet::Ack { call, target } => [&station_bytes(call)[..], &[*target], b"ACK\0"].concat(),
            Packet::Nak { call, target } => [&station_bytes(call)[..], &[*target], b"NAK\0"].concat(),
            Packet::Keepalive { call } => [&call.0[..], &[0], &[b' '; 8]].concat(),
            Packet::Voice { header, stream_id, seq, ambe, data, counter } => {
                let mut v = Vec::with_capacity(VOICE_LEN);
                v.extend_from_slice(b"0001");
                v.extend_from_slice(&header.encode()[..39]);
                v.extend_from_slice(&stream_id.to_le_bytes());
                v.push(*seq);
                v.extend_from_slice(ambe);
                v.extend_from_slice(data);
                v.extend_from_slice(&counter.to_le_bytes()[..3]);
                v.push(0x01);
                v.resize(VOICE_LEN, 0);
                v
            }
        }
    }
}

/// Station keepalive (17 bytes): station callsign with module | 0 | reflector callsign with module.
pub fn station_keepalive(station: &Call, reflector: &Call) -> Vec<u8> {
    [&station.0[..], &[0], &reflector.0].concat()
}

/// Reflector keepalive for one linked station (22 bytes).
pub fn reflector_keepalive(reflector: &str, module: u8, station: &Call) -> Vec<u8> {
    let r = Call::with_module(reflector, module);
    [&r.0[..], b" ", &station.0[..7], &[station.0[7], station.0[7]], &[0x0A, 0x00, 0x20, 0x20]].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let c = Call::with_module("N0CALL", b'B');
        let link = Packet::Link { call: c, target: b'C', reflector: Call::new("DCS999") };
        let b = link.encode();
        assert_eq!(b.len(), 519);
        assert_eq!(&b[..19], b"N0CALL  BC\0DCS999  ");
        assert_eq!(Packet::parse(&b), Some(link));
        assert_eq!(Packet::Unlink { call: c }.encode().len(), 19);
        assert_eq!(Packet::parse(&Packet::Unlink { call: c }.encode()), Some(Packet::Unlink { call: c }));
        assert_eq!(Packet::Ack { call: c, target: b'C' }.encode(), b"N0CALL  BCACK\0");
        assert_eq!(station_keepalive(&Call::with_module("N0OLU", b'B'), &Call::with_module("DCS999", b'C')).len(), 17);
        let ka = reflector_keepalive("DCS999", b'C', &c);
        assert_eq!(ka.len(), 22);
        assert_eq!(Packet::parse(&ka), Some(Packet::Keepalive { call: Call::new("DCS999 C") }));

        let mut h = Header { flags: [0; 3], rpt2: Call::new("DCS999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new("W1AW"), suffix: *b"    ", crc: [0, 0] };
        h.fix_crc();
        let v = Packet::Voice { header: Box::new(h), stream_id: 0xBEEF, seq: 5, ambe: [9; 9], data: [1, 2, 3], counter: 0x012345 };
        let b = v.encode();
        assert_eq!(b.len(), 100);
        assert_eq!(&b[43..46], &[0xEF, 0xBE, 5]);
        assert_eq!(&b[58..62], &[0x45, 0x23, 0x01, 0x01]);
        assert_eq!(Packet::parse(&b), Some(v));
    }
}
