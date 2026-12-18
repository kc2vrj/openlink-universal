//! IPSC packets: types, the authentication hash, link maintenance and voice packet fields.
//!
//! Every packet starts with its type and the sender's 4-byte peer ID. Registration and keepalives
//! carry a mode byte (operational, digital, which slots are linked) and four flag bytes (what the
//! sender handles: authentication, voice, whether it is the master), most also a version.

use std::net::{Ipv4Addr, SocketAddrV4};

use hmac::{Hmac, Mac};
use olu_core::be24;
use sha1::Sha1;

pub const GROUP_VOICE: u8 = 0x80;
pub const PVT_VOICE: u8 = 0x81;
pub const MASTER_REG_REQ: u8 = 0x90;
pub const MASTER_REG_REPLY: u8 = 0x91;
pub const PEER_LIST_REQ: u8 = 0x92;
pub const PEER_LIST_REPLY: u8 = 0x93;
pub const PEER_REG_REQ: u8 = 0x94;
pub const PEER_REG_REPLY: u8 = 0x95;
pub const MASTER_ALIVE_REQ: u8 = 0x96;
pub const MASTER_ALIVE_REPLY: u8 = 0x97;
pub const PEER_ALIVE_REQ: u8 = 0x98;
pub const PEER_ALIVE_REPLY: u8 = 0x99;
pub const DE_REG_REQ: u8 = 0x9A;
pub const DE_REG_REPLY: u8 = 0x9B;

/// Burst type byte of a voice packet: voice header, terminator, voice on slot 1 or 2.
pub const BURST_HEAD: u8 = 0x01;
pub const BURST_TERM: u8 = 0x02;
pub const BURST_TS1: u8 = 0x0A;
pub const BURST_TS2: u8 = 0x8A;

/// Link type and protocol version, sent in registrations and master keepalives.
pub const VERSION: [u8; 4] = [0x04, 0x02, 0x04, 0x01];
/// Bytes of the authentication hash appended to each packet.
pub const HASH_LEN: usize = 10;
/// Shortest voice packet: the IPSC and RTP headers and a burst with its three voice frames.
pub const VOICE_MIN: usize = 52;
/// Call info byte: slot 2, last packet of the call.
pub const CALL_SLOT2: u8 = 0x20;
pub const CALL_END: u8 = 0x40;

/// The network's authentication key, if it uses one.
#[derive(Clone, PartialEq, Eq)]
pub struct Auth(Option<[u8; 20]>);

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Auth(key set)" } else { "Auth(none)" })
    }
}

impl Auth {
    pub const NONE: Auth = Auth(None);

    /// A key as equipment is programmed with it: up to 40 hex digits, the short ones padded with
    /// leading zeros. Empty means no authentication.
    pub fn from_hex(s: &str) -> Result<Auth, String> {
        if s.is_empty() {
            return Ok(Auth(None));
        }
        if s.len() > 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("the IPSC key must be 1-40 hex digits".into());
        }
        let padded = format!("{s:0>40}");
        let mut k = [0u8; 20];
        for (i, b) in k.iter_mut().enumerate() {
            *b = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).map_err(|_| "the IPSC key must be hex".to_string())?;
        }
        Ok(Auth(Some(k)))
    }

    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }

    fn mac(key: &[u8; 20]) -> Hmac<Sha1> {
        <Hmac<Sha1> as Mac>::new_from_slice(key).expect("HMAC takes any key length")
    }

    /// The packet with its hash appended (as it is, without a key).
    pub fn sign(&self, mut pkt: Vec<u8>) -> Vec<u8> {
        if let Some(k) = &self.0 {
            let mut m = Self::mac(k);
            m.update(&pkt);
            pkt.extend_from_slice(&m.finalize().into_bytes()[..HASH_LEN]);
        }
        pkt
    }

    /// The packet without its hash, if the hash is right (the packet as it is, without a key).
    pub fn verify<'a>(&self, pkt: &'a [u8]) -> Option<&'a [u8]> {
        let Some(k) = &self.0 else { return Some(pkt) };
        if pkt.len() <= HASH_LEN {
            return None;
        }
        let (body, tag) = pkt.split_at(pkt.len() - HASH_LEN);
        let mut m = Self::mac(k);
        m.update(body);
        m.verify_truncated_left(tag).ok().map(|_| body)
    }
}

/// This end of the link: what it tells the others about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub peer_id: u32,
    pub ts1: bool,
    pub ts2: bool,
    pub auth: bool,
    pub master: bool,
}

impl Local {
    /// Operational, digital, and for each slot either "linked" or "local only".
    pub fn mode_byte(&self) -> u8 {
        0x40 | 0x20 | if self.ts1 { 0x08 } else { 0x04 } | if self.ts2 { 0x02 } else { 0x01 }
    }

    /// Voice calls; authentication and master when they apply. No data, CSBK or XNL.
    pub fn flags(&self) -> [u8; 4] {
        [0, 0, 0, 0x04 | if self.auth { 0x10 } else { 0 } | if self.master { 0x01 } else { 0 }]
    }

    fn head(&self, kind: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(20);
        v.push(kind);
        v.extend_from_slice(&self.peer_id.to_be_bytes());
        v
    }

    fn with_mode(&self, kind: u8) -> Vec<u8> {
        let mut v = self.head(kind);
        v.push(self.mode_byte());
        v.extend_from_slice(&self.flags());
        v
    }
}

/// One member in the master's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedPeer {
    pub peer_id: u32,
    pub addr: SocketAddrV4,
    pub mode: u8,
}

/// A voice packet's fields; `raw` is the whole packet (hash removed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePkt {
    pub kind: u8,
    pub peer_id: u32,
    pub call_seq: u8,
    pub src: u32,
    pub dst: u32,
    pub slot2: bool,
    pub end: bool,
    pub rtp_seq: u16,
    pub burst: u8,
    pub raw: Vec<u8>,
}

/// A packet, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ctrl {
    MasterRegReq { peer_id: u32, mode: u8 },
    MasterRegReply { peer_id: u32, mode: u8, num_peers: u16 },
    PeerListReq { peer_id: u32 },
    PeerListReply { peer_id: u32, peers: Vec<ListedPeer> },
    PeerRegReq { peer_id: u32 },
    PeerRegReply { peer_id: u32 },
    MasterAliveReq { peer_id: u32 },
    MasterAliveReply { peer_id: u32 },
    PeerAliveReq { peer_id: u32 },
    PeerAliveReply { peer_id: u32 },
    DeRegReq { peer_id: u32 },
    DeRegReply { peer_id: u32 },
    Voice(VoicePkt),
    /// Data calls, call monitoring, control traffic: not handled.
    Other { kind: u8, peer_id: u32 },
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Read a packet whose hash has been checked and removed. `None` if it is too short.
pub fn parse(p: &[u8]) -> Option<Ctrl> {
    if p.len() < 5 {
        return None;
    }
    let peer_id = be32(&p[1..5]);
    Some(match p[0] {
        MASTER_REG_REQ if p.len() >= 6 => Ctrl::MasterRegReq { peer_id, mode: p[5] },
        MASTER_REG_REPLY if p.len() >= 12 => Ctrl::MasterRegReply { peer_id, mode: p[5], num_peers: u16::from_be_bytes([p[10], p[11]]) },
        PEER_LIST_REQ => Ctrl::PeerListReq { peer_id },
        PEER_LIST_REPLY if p.len() >= 7 => {
            let n = usize::from(u16::from_be_bytes([p[5], p[6]]));
            if n % 11 != 0 || p.len() < 7 + n {
                return None;
            }
            let peers = p[7..7 + n]
                .chunks_exact(11)
                .map(|e| ListedPeer { peer_id: be32(&e[0..4]), addr: SocketAddrV4::new(Ipv4Addr::new(e[4], e[5], e[6], e[7]), u16::from_be_bytes([e[8], e[9]])), mode: e[10] })
                .collect();
            Ctrl::PeerListReply { peer_id, peers }
        }
        PEER_REG_REQ => Ctrl::PeerRegReq { peer_id },
        PEER_REG_REPLY => Ctrl::PeerRegReply { peer_id },
        MASTER_ALIVE_REQ => Ctrl::MasterAliveReq { peer_id },
        MASTER_ALIVE_REPLY => Ctrl::MasterAliveReply { peer_id },
        PEER_ALIVE_REQ => Ctrl::PeerAliveReq { peer_id },
        PEER_ALIVE_REPLY => Ctrl::PeerAliveReply { peer_id },
        DE_REG_REQ => Ctrl::DeRegReq { peer_id },
        DE_REG_REPLY => Ctrl::DeRegReply { peer_id },
        GROUP_VOICE | PVT_VOICE if p.len() >= VOICE_MIN => Ctrl::Voice(VoicePkt {
            kind: p[0],
            peer_id,
            call_seq: p[5],
            src: be24(&p[6..9]),
            dst: be24(&p[9..12]),
            slot2: p[17] & CALL_SLOT2 != 0,
            end: p[17] & CALL_END != 0,
            rtp_seq: u16::from_be_bytes([p[20], p[21]]),
            burst: p[30],
            raw: p.to_vec(),
        }),
        MASTER_REG_REQ | MASTER_REG_REPLY | PEER_LIST_REPLY | GROUP_VOICE | PVT_VOICE => return None,
        kind => Ctrl::Other { kind, peer_id },
    })
}

pub fn build_master_reg_req(l: &Local) -> Vec<u8> {
    let mut v = l.with_mode(MASTER_REG_REQ);
    v.extend_from_slice(&VERSION);
    v
}

/// `num_peers`: members other than the master, as this one counts them.
pub fn build_master_reg_reply(l: &Local, num_peers: u16) -> Vec<u8> {
    let mut v = l.with_mode(MASTER_REG_REPLY);
    v.extend_from_slice(&num_peers.to_be_bytes());
    v.extend_from_slice(&VERSION);
    v
}

pub fn build_peer_list_req(l: &Local) -> Vec<u8> {
    l.head(PEER_LIST_REQ)
}

pub fn build_peer_list_reply(l: &Local, peers: &[ListedPeer]) -> Vec<u8> {
    let mut v = l.head(PEER_LIST_REPLY);
    v.extend_from_slice(&((peers.len() * 11) as u16).to_be_bytes());
    for p in peers {
        v.extend_from_slice(&p.peer_id.to_be_bytes());
        v.extend_from_slice(&p.addr.ip().octets());
        v.extend_from_slice(&p.addr.port().to_be_bytes());
        v.push(p.mode);
    }
    v
}

pub fn build_peer_reg_req(l: &Local) -> Vec<u8> {
    let mut v = l.head(PEER_REG_REQ);
    v.extend_from_slice(&VERSION);
    v
}

pub fn build_peer_reg_reply(l: &Local) -> Vec<u8> {
    let mut v = l.head(PEER_REG_REPLY);
    v.extend_from_slice(&VERSION);
    v
}

pub fn build_master_alive_req(l: &Local) -> Vec<u8> {
    build_master_reg_req(l).into_iter().enumerate().map(|(i, b)| if i == 0 { MASTER_ALIVE_REQ } else { b }).collect()
}

pub fn build_master_alive_reply(l: &Local) -> Vec<u8> {
    let mut v = l.with_mode(MASTER_ALIVE_REPLY);
    v.extend_from_slice(&VERSION);
    v
}

pub fn build_peer_alive_req(l: &Local) -> Vec<u8> {
    l.with_mode(PEER_ALIVE_REQ)
}

pub fn build_peer_alive_reply(l: &Local) -> Vec<u8> {
    l.with_mode(PEER_ALIVE_REPLY)
}

pub fn build_de_reg_req(l: &Local) -> Vec<u8> {
    l.head(DE_REG_REQ)
}

pub fn build_de_reg_reply(l: &Local) -> Vec<u8> {
    l.head(DE_REG_REPLY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4};

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn hash_matches_the_published_sample() {
        // The published registration sample and its digest, made with key 12345.
        let pkt = hex("90000000016a000080dc04030400");
        let signed = Auth::from_hex("12345").unwrap().sign(pkt.clone());
        assert_eq!(&signed[..pkt.len()], &pkt[..]);
        assert_eq!(&signed[pkt.len()..], &hex("b0ec45f4c3f8fb0c0b1d")[..]);
    }

    #[test]
    fn verify_strips_a_good_hash_and_refuses_a_bad_one() {
        let a = Auth::from_hex("1A2B3C").unwrap();
        let signed = a.sign(vec![0x96, 0, 0, 0, 1, 0x6a]);
        assert_eq!(a.verify(&signed), Some(&[0x96, 0, 0, 0, 1, 0x6a][..]));
        let mut bad = signed.clone();
        bad[2] ^= 1;
        assert_eq!(a.verify(&bad), None);
        assert_eq!(a.verify(&signed[..5]), None);
        assert_eq!(Auth::from_hex("1A2B3D").unwrap().verify(&signed), None);
        // No key: packets pass as they are.
        let none = Auth::from_hex("").unwrap();
        assert_eq!(none.sign(vec![1, 2]), vec![1, 2]);
        assert_eq!(none.verify(&[1, 2]), Some(&[1, 2][..]));
    }

    #[test]
    fn keys_must_be_hex_and_at_most_40_digits() {
        assert!(Auth::from_hex("abc").is_ok());
        assert!(Auth::from_hex(&"f".repeat(40)).is_ok());
        assert!(Auth::from_hex(&"f".repeat(41)).is_err());
        assert!(Auth::from_hex("12g4").is_err());
        assert!(Auth::from_hex(" 12").is_err());
        assert!(Auth::from_hex("").unwrap().is_none());
    }

    #[test]
    fn mode_and_flag_bytes() {
        let l = Local { peer_id: 0x0102_0304, ts1: true, ts2: true, auth: true, master: false };
        assert_eq!(l.mode_byte(), 0b0110_1010);
        assert_eq!(l.flags(), [0, 0, 0, 0x14]);
        let m = Local { peer_id: 1, ts1: false, ts2: true, auth: false, master: true };
        assert_eq!(m.mode_byte(), 0b0110_0110);
        assert_eq!(m.flags(), [0, 0, 0, 0x05]);
        assert_eq!(build_master_reg_req(&l), [vec![0x90, 1, 2, 3, 4, 0b0110_1010, 0, 0, 0, 0x14], VERSION.to_vec()].concat());
    }

    #[test]
    fn control_packets_round_trip() {
        let l = Local { peer_id: 312_999, ts1: true, ts2: true, auth: false, master: true };
        let peers = vec![
            ListedPeer { peer_id: 1, addr: SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 5), 50000), mode: 0x6a },
            ListedPeer { peer_id: 2, addr: SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 50001), mode: 0x6a },
            ListedPeer { peer_id: 3, addr: SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 9), 1), mode: 0x65 },
        ];
        let list = build_peer_list_reply(&l, &peers);
        assert_eq!(list.len(), 7 + 33);
        assert_eq!(parse(&list), Some(Ctrl::PeerListReply { peer_id: 312_999, peers: peers.clone() }));
        assert_eq!(parse(&build_master_reg_reply(&l, 2)), Some(Ctrl::MasterRegReply { peer_id: 312_999, mode: l.mode_byte(), num_peers: 2 }));
        assert_eq!(parse(&build_master_reg_req(&l)), Some(Ctrl::MasterRegReq { peer_id: 312_999, mode: l.mode_byte() }));
        assert_eq!(parse(&build_master_alive_req(&l)), Some(Ctrl::MasterAliveReq { peer_id: 312_999 }));
        assert_eq!(parse(&build_master_alive_reply(&l)), Some(Ctrl::MasterAliveReply { peer_id: 312_999 }));
        assert_eq!(parse(&build_peer_list_req(&l)), Some(Ctrl::PeerListReq { peer_id: 312_999 }));
        assert_eq!(parse(&build_peer_reg_req(&l)), Some(Ctrl::PeerRegReq { peer_id: 312_999 }));
        assert_eq!(parse(&build_peer_reg_reply(&l)), Some(Ctrl::PeerRegReply { peer_id: 312_999 }));
        assert_eq!(parse(&build_peer_alive_req(&l)), Some(Ctrl::PeerAliveReq { peer_id: 312_999 }));
        assert_eq!(parse(&build_peer_alive_reply(&l)), Some(Ctrl::PeerAliveReply { peer_id: 312_999 }));
        assert_eq!(parse(&build_de_reg_req(&l)), Some(Ctrl::DeRegReq { peer_id: 312_999 }));
        assert_eq!(parse(&build_de_reg_reply(&l)), Some(Ctrl::DeRegReply { peer_id: 312_999 }));
        assert_eq!(parse(&[0x70, 0, 0, 0, 9, 1, 2]), Some(Ctrl::Other { kind: 0x70, peer_id: 9 }));
    }

    #[test]
    fn short_packets_of_every_type_are_refused() {
        let l = Local { peer_id: 7, ts1: true, ts2: true, auth: false, master: true };
        let p = ListedPeer { peer_id: 1, addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1), mode: 0 };
        let full = [
            build_master_reg_req(&l),
            build_master_reg_reply(&l, 1),
            build_peer_list_reply(&l, &[p]),
            build_peer_list_req(&l),
            build_master_alive_req(&l),
            hex(VOICE_A),
        ];
        for pkt in full {
            for n in 0..pkt.len() {
                let short = &pkt[..n];
                // Either refused or read as something no longer than what is there.
                if let Some(c) = parse(short) {
                    assert!(!matches!(c, Ctrl::Voice(_)), "short voice accepted: {n}");
                    assert!(!matches!(c, Ctrl::PeerListReply { .. }) || n >= 7, "short list accepted");
                }
            }
        }
        assert_eq!(parse(&[]), None);
        // A peer list whose length field claims more than is there.
        let mut lie = build_peer_list_reply(&l, &[p]);
        lie[6] = 22;
        assert_eq!(parse(&lie), None);
    }

    const VOICE_A: &str = "800004bffd082f7cca00000202000030ac20805d3b043beb4280000000008a1440f801a99f8ce0be006a67e3382f801a99f8ce08";
    const TERM: &str = "800004bffd082f7cca00000202000030ac60805e3e763bf1b840000000000280000a800a00600000000000022f7cca9da07f00123535";

    #[test]
    fn voice_fields() {
        let Some(Ctrl::Voice(v)) = parse(&hex(VOICE_A)) else { panic!("not voice") };
        assert_eq!((v.kind, v.peer_id, v.call_seq, v.src, v.dst), (GROUP_VOICE, 0x0004_bffd, 8, 0x2f7cca, 2));
        assert_eq!((v.slot2, v.end, v.rtp_seq, v.burst), (true, false, 0x3b04, BURST_TS2));
        let Some(Ctrl::Voice(t)) = parse(&hex(TERM)) else { panic!("not voice") };
        assert!(t.end);
        assert_eq!(t.burst, BURST_TERM);
    }
}
