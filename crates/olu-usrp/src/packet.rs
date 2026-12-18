//! USRP packets: a 32-byte header, then a payload.
//!
//! Header: "USRP" | sequence | memory | keyup | talkgroup | type | mpxid | reserved, each a
//! 32-bit big-endian word. Voice (type 0) carries 160 samples of 8 kHz signed 16-bit PCM,
//! little-endian (320 bytes), with keyup 1. A header with keyup 0 and no payload unkeys.
//! Other types: 1 DTMF, 2 text, 3 ping, 4 TLV metadata, 5 ADPCM voice, 6 mu-law voice.
//!
//! Some implementations write the type word in host order (little-endian on common hardware);
//! a type that only makes sense read that way is accepted.

pub const HEADER_LEN: usize = 32;
pub const VOICE_LEN: usize = 320;
pub const SAMPLES: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Voice,
    Dtmf,
    Text,
    Ping,
    Tlv,
    VoiceAdpcm,
    VoiceUlaw,
    Other(u32),
}

impl Kind {
    fn from_u32(v: u32) -> Kind {
        match v {
            0 => Kind::Voice,
            1 => Kind::Dtmf,
            2 => Kind::Text,
            3 => Kind::Ping,
            4 => Kind::Tlv,
            5 => Kind::VoiceAdpcm,
            6 => Kind::VoiceUlaw,
            x => Kind::Other(x),
        }
    }
    fn to_u32(self) -> u32 {
        match self {
            Kind::Voice => 0,
            Kind::Dtmf => 1,
            Kind::Text => 2,
            Kind::Ping => 3,
            Kind::Tlv => 4,
            Kind::VoiceAdpcm => 5,
            Kind::VoiceUlaw => 6,
            Kind::Other(x) => x,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub seq: u32,
    pub memory: u32,
    pub keyup: bool,
    pub talkgroup: u32,
    pub kind: Kind,
    pub mpxid: u32,
    pub payload: Vec<u8>,
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl Packet {
    pub fn voice(seq: u32, talkgroup: u32, pcm: &[u8]) -> Packet {
        Packet {
            seq,
            memory: 0,
            keyup: true,
            talkgroup,
            kind: Kind::Voice,
            mpxid: 0,
            payload: pcm.to_vec(),
        }
    }

    pub fn unkey(seq: u32, talkgroup: u32) -> Packet {
        Packet {
            seq,
            memory: 0,
            keyup: false,
            talkgroup,
            kind: Kind::Voice,
            mpxid: 0,
            payload: vec![],
        }
    }

    pub fn parse(b: &[u8]) -> Option<Packet> {
        if b.len() < HEADER_LEN || &b[..4] != b"USRP" {
            return None;
        }
        let be = word(b, 20);
        let le = u32::from_le_bytes([b[20], b[21], b[22], b[23]]);
        let kind = if be > 0xFF && le <= 0xFF { le } else { be };
        Some(Packet {
            seq: word(b, 4),
            memory: word(b, 8),
            keyup: word(b, 12) != 0,
            talkgroup: word(b, 16),
            kind: Kind::from_u32(kind),
            mpxid: word(b, 24),
            payload: b[HEADER_LEN..].to_vec(),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER_LEN + self.payload.len());
        v.extend_from_slice(b"USRP");
        for w in [
            self.seq,
            self.memory,
            u32::from(self.keyup),
            self.talkgroup,
            self.kind.to_u32(),
            self.mpxid,
            0,
        ] {
            v.extend_from_slice(&w.to_be_bytes());
        }
        v.extend_from_slice(&self.payload);
        v
    }

    /// 20 ms of 8 kHz PCM.
    pub fn is_voice(&self) -> bool {
        self.kind == Kind::Voice && self.payload.len() == VOICE_LEN
    }

    pub fn is_unkey(&self) -> bool {
        self.kind == Kind::Voice && !self.keyup && self.payload.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let pcm: Vec<u8> = (0..VOICE_LEN).map(|i| i as u8).collect();
        let p = Packet::voice(7, 3100, &pcm);
        let b = p.encode();
        assert_eq!(b.len(), 352);
        assert_eq!(&b[..16], b"USRP\0\0\0\x07\0\0\0\0\0\0\0\x01");
        assert_eq!(&b[16..20], &3100u32.to_be_bytes());
        assert_eq!(Packet::parse(&b), Some(p.clone()));
        assert!(p.is_voice());
        let u = Packet::unkey(8, 0);
        assert_eq!(u.encode().len(), 32);
        assert!(Packet::parse(&u.encode()).unwrap().is_unkey());
        assert!(Packet::parse(&b[..31]).is_none());
        assert!(
            Packet::parse(b"XSRP\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0")
                .is_none()
        );
    }

    #[test]
    fn host_order_type_is_accepted() {
        let mut b = Packet {
            kind: Kind::Text,
            ..Packet::unkey(1, 0)
        }
        .encode();
        b[20..24].copy_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(b"hello\0");
        assert_eq!(Packet::parse(&b).unwrap().kind, Kind::Text);
    }
}
