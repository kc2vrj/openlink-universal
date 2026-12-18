//! The 41-byte D-STAR radio header: 3 flag bytes, RPT2, RPT1, UR and MY (8 bytes each), the
//! 4-byte MY suffix, and a CRC over the first 39 bytes.

/// An 8-byte, space-padded callsign field. Byte 7 is the module letter where one applies.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Call(pub [u8; 8]);

impl Call {
    pub fn new(s: &str) -> Call {
        let mut b = [b' '; 8];
        for (d, s) in b.iter_mut().zip(s.bytes()) {
            *d = s.to_ascii_uppercase();
        }
        Call(b)
    }
    /// Callsign padded to 7 characters, then `module`.
    pub fn with_module(base: &str, module: u8) -> Call {
        let mut c = Call::new(base);
        c.0[7] = module;
        c
    }
    pub fn from_slice(s: &[u8]) -> Call {
        let mut b = [b' '; 8];
        b.copy_from_slice(&s[..8]);
        Call(b)
    }
    pub fn text(&self) -> String {
        let s: String = self.0.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '?' }).collect();
        s.trim_end().to_string()
    }
    /// The first 7 characters, trimmed.
    pub fn base(&self) -> String {
        Call::from_slice(&[&self.0[..7], b" "].concat()).text()
    }
    pub fn module(&self) -> u8 {
        self.0[7]
    }
    /// Letters, digits and spaces, with at least one letter or digit.
    pub fn is_plausible(&self) -> bool {
        self.0.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b' ' || *c == b'/') && self.0.iter().any(|c| c.is_ascii_alphanumeric())
    }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.0))
    }
}

/// D-STAR CRC: CRC-16/CCITT reflected (polynomial 0x8408), initial value 0xFFFF, output
/// inverted, sent low byte first.
pub fn crc(data: &[u8]) -> [u8; 2] {
    let mut c: u16 = 0xFFFF;
    for &b in data {
        c ^= u16::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x8408 } else { c >> 1 };
        }
    }
    (!c).to_le_bytes()
}

pub const HEADER_LEN: usize = 41;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub flags: [u8; 3],
    pub rpt2: Call,
    pub rpt1: Call,
    pub ur: Call,
    pub my: Call,
    pub suffix: [u8; 4],
    /// CRC as received.
    pub crc: [u8; 2],
}

impl Header {
    pub fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < HEADER_LEN {
            return None;
        }
        Some(Header {
            flags: [b[0], b[1], b[2]],
            rpt2: Call::from_slice(&b[3..11]),
            rpt1: Call::from_slice(&b[11..19]),
            ur: Call::from_slice(&b[19..27]),
            my: Call::from_slice(&b[27..35]),
            suffix: [b[35], b[36], b[37], b[38]],
            crc: [b[39], b[40]],
        })
    }

    fn body(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER_LEN);
        v.extend_from_slice(&self.flags);
        v.extend_from_slice(&self.rpt2.0);
        v.extend_from_slice(&self.rpt1.0);
        v.extend_from_slice(&self.ur.0);
        v.extend_from_slice(&self.my.0);
        v.extend_from_slice(&self.suffix);
        v
    }

    /// Encode with a freshly computed CRC.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut v = self.body();
        v.extend_from_slice(&crc(&v));
        v.try_into().expect("41 bytes")
    }

    /// True if the received CRC matches, or is the 0xFFFF "not computed" marker some gateways send.
    pub fn crc_ok(&self) -> bool {
        self.crc == [0xFF, 0xFF] || self.crc == crc(&self.body())
    }

    /// Sets the CRC field to the correct value.
    pub fn fix_crc(&mut self) {
        self.crc = crc(&self.body());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_check_value() {
        // CRC-16/X-25 check value for "123456789" is 0x906E (sent low byte first).
        assert_eq!(crc(b"123456789"), [0x6E, 0x90]);
    }

    #[test]
    fn header_round_trip() {
        let h = Header { flags: [0, 0, 0], rpt2: Call::new("XRF999 C"), rpt1: Call::new("N0CALL B"), ur: Call::new("CQCQCQ"), my: Call::new("W1AW"), suffix: *b"TEST", crc: [0, 0] };
        let b = h.encode();
        let p = Header::parse(&b).unwrap();
        assert!(p.crc_ok());
        assert_eq!(p.my.text(), "W1AW");
        assert_eq!(p.rpt2.module(), b'C');
        assert_eq!(p.rpt2.base(), "XRF999");
        let mut bad = b;
        bad[30] ^= 1;
        assert!(!Header::parse(&bad).unwrap().crc_ok());
    }
}
