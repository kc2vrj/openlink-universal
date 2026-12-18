//! DExtra link packets. Connect/unlink, 11 bytes: callsign (7) + space | own module | target
//! module (space to unlink) | 0. Reply, 14 bytes: the first 10 bytes echoed + "ACK\0" or
//! "NAK\0". Keepalive, 9 bytes: callsign (8) + 0. "DISCONNECTED" confirms an unlink. Voice
//! travels as DSVT packets.

use crate::dsvt::DvFrame;
use crate::header::Call;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// `call` carries the linking station's module in byte 7.
    Link { call: Call, target: u8 },
    Unlink { call: Call },
    Ack { call: Call, target: u8 },
    Nak { call: Call, target: u8 },
    Keepalive { call: Call },
    Disconnected,
    Dv(DvFrame),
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
        if b.len() >= 4 && &b[..4] == b"DSVT" {
            return DvFrame::parse(b).map(Packet::Dv);
        }
        match b.len() {
            11 if b[9] == b' ' => Some(Packet::Unlink { call: station(b) }),
            11 => Some(Packet::Link { call: station(b), target: b[9] }),
            14 if &b[10..14] == b"ACK\0" => Some(Packet::Ack { call: station(b), target: b[9] }),
            14 if &b[10..14] == b"NAK\0" => Some(Packet::Nak { call: station(b), target: b[9] }),
            9 => Some(Packet::Keepalive { call: Call::from_slice(&b[..8]) }),
            12 if b == b"DISCONNECTED" => Some(Packet::Disconnected),
            _ => None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Link { call, target } => [&station_bytes(call)[..], &[*target, 0]].concat(),
            Packet::Unlink { call } => [&station_bytes(call)[..], &[b' ', 0]].concat(),
            Packet::Ack { call, target } => [&station_bytes(call)[..], &[*target], b"ACK\0"].concat(),
            Packet::Nak { call, target } => [&station_bytes(call)[..], &[*target], b"NAK\0"].concat(),
            Packet::Keepalive { call } => [&call.0[..], &[0]].concat(),
            Packet::Disconnected => b"DISCONNECTED".to_vec(),
            Packet::Dv(f) => f.encode(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_packets() {
        let c = Call::with_module("N0CALL", b'B');
        let link = Packet::Link { call: c, target: b'C' };
        assert_eq!(link.encode(), b"N0CALL  BC\0");
        for p in [link, Packet::Unlink { call: c }, Packet::Ack { call: c, target: b'C' }, Packet::Nak { call: c, target: b'C' }, Packet::Keepalive { call: Call::new("XRF999") }, Packet::Disconnected] {
            assert_eq!(Packet::parse(&p.encode()), Some(p));
        }
        assert_eq!(Packet::Ack { call: c, target: b'C' }.encode(), b"N0CALL  BCACK\0");
        assert_eq!(Packet::Unlink { call: c }.encode(), b"N0CALL  B \0");
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u32 = 3;
        for len in 0..80 {
            for tag in [&b"DSVT"[..], b"DSVT\x10", b"DSVT\x20", b"N0CA", b""] {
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
