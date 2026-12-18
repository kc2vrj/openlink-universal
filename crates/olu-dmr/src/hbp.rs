//! Homebrew Repeater Protocol (HBP) and OpenBridge wire format.
//!
//! DMRD is 53 bytes plus optional BER and RSSI (55 bytes), or 53 plus a 20-byte HMAC-SHA1 on
//! OpenBridge.

use olu_core::{be24, put_be24, CallType, Slot};

pub const DMRD_LEN: usize = 53;
pub const DMRD_LEN_QUALITY: usize = 55;
/// Length of the RPTC configuration payload after the peer ID.
pub const RPTC_CONFIG_LEN: usize = 294;

// Frame types (bits 4-5 of byte 15).
pub const FT_VOICE: u8 = 0;
pub const FT_VOICE_SYNC: u8 = 1;
pub const FT_DATA_SYNC: u8 = 2;
// Data types when frame type is data sync.
pub const DT_VOICE_HEADER: u8 = 1;
pub const DT_VOICE_TERMINATOR: u8 = 2;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("packet too short for {kind}: {len} bytes")]
    Short { kind: &'static str, len: usize },
    #[error("unknown opcode {0:02x?}")]
    Unknown(Vec<u8>),
}

/// A DMRD frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dmrd {
    pub seq: u8,
    pub src: u32,
    pub dst: u32,
    pub peer_id: u32,
    /// Raw byte 15: slot, call type, frame type, data type / voice sequence.
    pub bits: u8,
    pub stream_id: u32,
    pub payload: [u8; 33],
    pub ber: Option<u8>,
    pub rssi: Option<u8>,
}

impl Dmrd {
    pub fn slot(&self) -> Slot {
        if self.bits & 0x80 != 0 {
            Slot::Two
        } else {
            Slot::One
        }
    }
    pub fn set_slot(&mut self, s: Slot) {
        match s {
            Slot::One => self.bits &= !0x80,
            Slot::Two => self.bits |= 0x80,
        }
    }
    /// Classification: bit 0x40 = unit; (bits & 0x23) == 0x23 = voice CSBK; else group.
    pub fn call_type(&self) -> CallType {
        if self.bits & 0x40 != 0 {
            CallType::Private
        } else if self.bits & 0x23 == 0x23 {
            CallType::Vcsbk
        } else {
            CallType::Group
        }
    }
    pub fn frame_type(&self) -> u8 {
        (self.bits & 0x30) >> 4
    }
    pub fn dtype_vseq(&self) -> u8 {
        self.bits & 0x0F
    }
    pub fn is_voice_header(&self) -> bool {
        self.frame_type() == FT_DATA_SYNC && self.dtype_vseq() == DT_VOICE_HEADER
    }
    pub fn is_terminator(&self) -> bool {
        self.frame_type() == FT_DATA_SYNC && self.dtype_vseq() == DT_VOICE_TERMINATOR
    }

    pub fn parse(b: &[u8]) -> Result<Dmrd, ParseError> {
        if b.len() < DMRD_LEN || &b[..4] != b"DMRD" {
            return Err(ParseError::Short { kind: "DMRD", len: b.len() });
        }
        let mut payload = [0u8; 33];
        payload.copy_from_slice(&b[20..53]);
        Ok(Dmrd {
            seq: b[4],
            src: be24(&b[5..8]),
            dst: be24(&b[8..11]),
            peer_id: u32::from_be_bytes([b[11], b[12], b[13], b[14]]),
            bits: b[15],
            stream_id: u32::from_be_bytes([b[16], b[17], b[18], b[19]]),
            payload,
            ber: if b.len() == DMRD_LEN_QUALITY { Some(b[53]) } else { None },
            rssi: if b.len() == DMRD_LEN_QUALITY { Some(b[54]) } else { None },
        })
    }

    /// 53 bytes, plus BER/RSSI if `with_quality` (zero when unknown).
    pub fn encode(&self, with_quality: bool) -> Vec<u8> {
        let mut b = Vec::with_capacity(DMRD_LEN_QUALITY);
        b.extend_from_slice(b"DMRD");
        b.push(self.seq);
        let mut id = [0u8; 3];
        put_be24(&mut id, self.src);
        b.extend_from_slice(&id);
        put_be24(&mut id, self.dst);
        b.extend_from_slice(&id);
        b.extend_from_slice(&self.peer_id.to_be_bytes());
        b.push(self.bits);
        b.extend_from_slice(&self.stream_id.to_be_bytes());
        b.extend_from_slice(&self.payload);
        if with_quality {
            b.push(self.ber.unwrap_or(0));
            b.push(self.rssi.unwrap_or(0));
        }
        b
    }
}

/// Repeater configuration sent in RPTC (fixed-width ASCII fields).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PeerConfig {
    pub callsign: String,
    pub rx_freq: String,
    pub tx_freq: String,
    pub tx_power: String,
    pub color_code: String,
    pub latitude: String,
    pub longitude: String,
    pub height: String,
    pub location: String,
    pub description: String,
    pub slots: String,
    pub url: String,
    pub software_id: String,
    pub package_id: String,
}

const RPTC_FIELDS: [usize; 14] = [8, 9, 9, 2, 2, 8, 9, 3, 20, 19, 1, 124, 40, 40];

impl PeerConfig {
    fn fields(&self) -> [&String; 14] {
        [
            &self.callsign, &self.rx_freq, &self.tx_freq, &self.tx_power, &self.color_code, &self.latitude,
            &self.longitude, &self.height, &self.location, &self.description, &self.slots, &self.url,
            &self.software_id, &self.package_id,
        ]
    }

    /// Fixed-width encoding. Numeric fields that are zero-padded on the left (power, colour code,
    /// height) are right-aligned with '0'; the rest are left-aligned with spaces, truncated to width.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(RPTC_CONFIG_LEN);
        for (i, (f, &w)) in self.fields().iter().zip(RPTC_FIELDS.iter()).enumerate() {
            let s: String = f.chars().filter(|c| c.is_ascii()).take(w).collect();
            if matches!(i, 3 | 4 | 7) {
                out.extend(std::iter::repeat_n(b'0', w - s.len()));
                out.extend_from_slice(s.as_bytes());
            } else {
                out.extend_from_slice(s.as_bytes());
                out.extend(std::iter::repeat_n(b' ', w - s.len()));
            }
        }
        out
    }

    pub fn parse(b: &[u8]) -> PeerConfig {
        let mut vals: Vec<String> = Vec::with_capacity(14);
        let mut off = 0;
        for &w in &RPTC_FIELDS {
            let end = (off + w).min(b.len());
            let start = off.min(b.len());
            vals.push(String::from_utf8_lossy(&b[start..end]).trim().to_string());
            off += w;
        }
        let mut it = vals.into_iter();
        let mut n = || it.next().unwrap_or_default();
        PeerConfig {
            callsign: n(), rx_freq: n(), tx_freq: n(), tx_power: n(), color_code: n(), latitude: n(),
            longitude: n(), height: n(), location: n(), description: n(), slots: n(), url: n(),
            software_id: n(), package_id: n(),
        }
    }
}

/// Every HBP control/data message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Config/Dmrd are the common cases; boxing buys nothing here.
pub enum Packet {
    Dmrd(Dmrd),
    /// RPTL: peer login request.
    Login { peer_id: u32 },
    /// RPTK: SHA-256(salt || passphrase).
    Key { peer_id: u32, hash: [u8; 32] },
    /// RPTC: repeater configuration.
    Config { peer_id: u32, config: PeerConfig },
    /// RPTCL: peer disconnecting.
    PeerClose { peer_id: u32 },
    /// RPTPING.
    Ping { peer_id: u32 },
    /// RPTO: options string.
    Options { peer_id: u32, options: String },
    /// RPTACK + 4 bytes (salt after RPTL, else peer ID).
    Ack { value: u32 },
    /// MSTNAK.
    Nak { peer_id: u32 },
    /// MSTPONG.
    Pong { peer_id: u32 },
    /// MSTCL: master closing.
    MasterClose { peer_id: u32 },
    /// RPTSBKN: site beacon.
    Beacon { peer_id: u32 },
    /// DMRA: talker alias (kept raw).
    TalkerAlias { peer_id: u32, raw: Vec<u8> },
}

fn u32_at(b: &[u8], off: usize, kind: &'static str) -> Result<u32, ParseError> {
    b.get(off..off + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(ParseError::Short { kind, len: b.len() })
}

impl Packet {
    pub fn parse(b: &[u8]) -> Result<Packet, ParseError> {
        let starts = |p: &[u8]| b.len() >= p.len() && &b[..p.len()] == p;
        if starts(b"DMRD") {
            return Dmrd::parse(b).map(Packet::Dmrd);
        }
        if starts(b"RPTCL") {
            return Ok(Packet::PeerClose { peer_id: u32_at(b, 5, "RPTCL")? });
        }
        if starts(b"RPTC") {
            let peer_id = u32_at(b, 4, "RPTC")?;
            if b.len() < 8 + RPTC_CONFIG_LEN {
                return Err(ParseError::Short { kind: "RPTC", len: b.len() });
            }
            return Ok(Packet::Config { peer_id, config: PeerConfig::parse(&b[8..8 + RPTC_CONFIG_LEN]) });
        }
        if starts(b"RPTPING") {
            return Ok(Packet::Ping { peer_id: u32_at(b, 7, "RPTPING")? });
        }
        if starts(b"RPTSBKN") {
            return Ok(Packet::Beacon { peer_id: u32_at(b, 7, "RPTSBKN")? });
        }
        if starts(b"RPTACK") {
            return Ok(Packet::Ack { value: u32_at(b, 6, "RPTACK")? });
        }
        if starts(b"RPTL") {
            return Ok(Packet::Login { peer_id: u32_at(b, 4, "RPTL")? });
        }
        if starts(b"RPTK") {
            let peer_id = u32_at(b, 4, "RPTK")?;
            let h = b.get(8..40).ok_or(ParseError::Short { kind: "RPTK", len: b.len() })?;
            let mut hash = [0u8; 32];
            hash.copy_from_slice(h);
            return Ok(Packet::Key { peer_id, hash });
        }
        if starts(b"RPTO") {
            let peer_id = u32_at(b, 4, "RPTO")?;
            return Ok(Packet::Options { peer_id, options: String::from_utf8_lossy(&b[8..]).trim_end_matches('\0').to_string() });
        }
        if starts(b"MSTNAK") {
            return Ok(Packet::Nak { peer_id: u32_at(b, 6, "MSTNAK")? });
        }
        if starts(b"MSTPONG") {
            return Ok(Packet::Pong { peer_id: u32_at(b, 7, "MSTPONG")? });
        }
        if starts(b"MSTCL") {
            return Ok(Packet::MasterClose { peer_id: u32_at(b, 5, "MSTCL")? });
        }
        if starts(b"DMRA") {
            return Ok(Packet::TalkerAlias { peer_id: u32_at(b, 4, "DMRA")?, raw: b[8..].to_vec() });
        }
        Err(ParseError::Unknown(b[..b.len().min(8)].to_vec()))
    }

    pub fn encode(&self) -> Vec<u8> {
        let tagged = |tag: &[u8], v: u32| [tag, &v.to_be_bytes()[..]].concat();
        match self {
            Packet::Dmrd(d) => d.encode(true),
            Packet::Login { peer_id } => tagged(b"RPTL", *peer_id),
            Packet::Key { peer_id, hash } => [&tagged(b"RPTK", *peer_id)[..], &hash[..]].concat(),
            Packet::Config { peer_id, config } => [tagged(b"RPTC", *peer_id), config.encode()].concat(),
            Packet::PeerClose { peer_id } => tagged(b"RPTCL", *peer_id),
            Packet::Ping { peer_id } => tagged(b"RPTPING", *peer_id),
            Packet::Options { peer_id, options } => [tagged(b"RPTO", *peer_id), options.as_bytes().to_vec()].concat(),
            Packet::Ack { value } => tagged(b"RPTACK", *value),
            Packet::Nak { peer_id } => tagged(b"MSTNAK", *peer_id),
            Packet::Pong { peer_id } => tagged(b"MSTPONG", *peer_id),
            Packet::MasterClose { peer_id } => tagged(b"MSTCL", *peer_id),
            Packet::Beacon { peer_id } => tagged(b"RPTSBKN", *peer_id),
            Packet::TalkerAlias { peer_id, raw } => [tagged(b"DMRA", *peer_id), raw.clone()].concat(),
        }
    }
}

/// SHA-256(salt_be32 || passphrase): the RPTK response.
pub fn login_hash(salt: u32, passphrase: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(salt.to_be_bytes());
    h.update(passphrase);
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dmrd() -> Dmrd {
        Dmrd {
            seq: 7,
            src: 3_120_101,
            dst: 3100,
            peer_id: 31_200_001,
            bits: 0x80 | 0x20 | 0x01, // TS2, data sync, voice header
            stream_id: 0xDEADBEEF,
            payload: [0xA5; 33],
            ber: Some(3),
            rssi: Some(0x50),
        }
    }

    #[test]
    fn dmrd_layout() {
        let d = sample_dmrd();
        let b = d.encode(true);
        assert_eq!(b.len(), 55);
        assert_eq!(&b[..4], b"DMRD");
        assert_eq!(b[4], 7);
        assert_eq!(&b[5..8], &[0x2F, 0x9B, 0xE5]); // 3120101 = 0x2F9BE5
        assert_eq!(&b[8..11], &[0x00, 0x0C, 0x1C]); // 3100
        assert_eq!(&b[11..15], &31200001u32.to_be_bytes());
        assert_eq!(b[15], 0xA1);
        assert_eq!(&b[16..20], &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!((b[53], b[54]), (3, 0x50));
        assert_eq!(Dmrd::parse(&b).unwrap(), d);
    }

    #[test]
    fn dmrd_bit_fields() {
        let d = sample_dmrd();
        assert_eq!(d.slot(), Slot::Two);
        assert_eq!(d.call_type(), CallType::Group);
        assert!(d.is_voice_header());
        let mut u = d.clone();
        u.bits = 0x40 | 0x03; // TS1, private, voice burst D
        assert_eq!((u.slot(), u.call_type(), u.frame_type(), u.dtype_vseq()), (Slot::One, CallType::Private, FT_VOICE, 3));
        let mut v = d;
        v.bits = 0x23;
        assert_eq!(v.call_type(), CallType::Vcsbk);
    }

    #[test]
    fn dmrd_53_bytes_has_no_quality() {
        let b = sample_dmrd().encode(false);
        assert_eq!(b.len(), 53);
        let d = Dmrd::parse(&b).unwrap();
        assert_eq!((d.ber, d.rssi), (None, None));
    }

    #[test]
    fn control_round_trips() {
        let cfg = PeerConfig {
            callsign: "W1ABC".into(), rx_freq: "449000000".into(), tx_freq: "444000000".into(), tx_power: "25".into(),
            color_code: "1".into(), latitude: "38.0000".into(), longitude: "-095.0000".into(), height: "75".into(),
            location: "Anywhere, USA".into(), description: "Cool repeater".into(), slots: "3".into(),
            url: "www.w1abc.org".into(), software_id: "OpenLink".into(), package_id: "OLU".into(),
        };
        let pkts = vec![
            Packet::Login { peer_id: 312000 },
            Packet::Key { peer_id: 312000, hash: [9; 32] },
            Packet::PeerClose { peer_id: 1 },
            Packet::Ping { peer_id: 2 },
            Packet::Options { peer_id: 3, options: "TS1=3100;TS2=91".into() },
            Packet::Ack { value: 0x12345678 },
            Packet::Nak { peer_id: 4 },
            Packet::Pong { peer_id: 5 },
            Packet::MasterClose { peer_id: 6 },
            Packet::Beacon { peer_id: 7 },
            Packet::Dmrd(sample_dmrd()),
        ];
        for p in pkts {
            assert_eq!(Packet::parse(&p.encode()).unwrap(), p);
        }
        let c = Packet::Config { peer_id: 312000, config: cfg.clone() }.encode();
        assert_eq!(c.len(), 302);
        assert_eq!(&c[8..16], b"W1ABC   ");
        assert_eq!(&c[36..38], b"01"); // colour code, zero-padded
        assert_eq!(&c[55..58], b"075"); // height
        match Packet::parse(&c).unwrap() {
            Packet::Config { peer_id, config } => {
                assert_eq!(peer_id, 312000);
                assert_eq!(config.callsign, "W1ABC");
                assert_eq!(config.color_code, "01");
                assert_eq!(config.url, "www.w1abc.org");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn malformed_never_panics() {
        for len in 0..64 {
            for tag in [&b"DMRD"[..], b"RPTL", b"RPTK", b"RPTC", b"RPTCL", b"RPTPING", b"RPTACK", b"MSTNAK", b"MSTPONG", b"MSTCL", b"RPTO", b"DMRA", b"XXXX"] {
                let mut b = tag.to_vec();
                b.resize(len, 0x41);
                let _ = Packet::parse(&b);
            }
        }
    }

    #[test]
    fn login_hash_matches_coreutils_sha256() {
        fn hex(h: [u8; 32]) -> String {
            h.iter().map(|b| format!("{b:02x}")).collect()
        }
        // printf '\x00\x00\x00\x01passw0rd' | sha256sum
        assert_eq!(hex(login_hash(1, b"passw0rd")), "656d5e58117b20c38124deb46eff2a233ade56dc95ba9f4c27c2c9b4e7f8c32b");
        // printf '\x12\x34\x56\x78s3cr37w0rd' | sha256sum
        assert_eq!(hex(login_hash(0x12345678, b"s3cr37w0rd")), "7b070da7698ea18211740a6747cd1125ebd4062acb0ec2e110fe8a119662a87a");
    }
}
