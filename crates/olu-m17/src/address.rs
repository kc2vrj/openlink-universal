//! M17 address (callsign) encoding: base-40, encoded from the last character to the first,
//! stored as a 48-bit big-endian value.

use std::fmt;

const CHARS: &[u8; 40] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-/.";
/// First value of the extended (application) range: 40^9.
pub const EXTENDED_START: u64 = 262_144_000_000_000;
/// The `#` sub-range used by deployed software for hash-tag style addresses: [40^9, 40^9 + 40^8).
const HASH_END: u64 = EXTENDED_START + 6_553_600_000_000;
pub const BROADCAST: u64 = 0xFFFF_FFFF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Address {
    /// All-blank address: reserved.
    Reserved,
    Callsign(u64),
    /// `#`-prefixed address in the extended range.
    Hash(u64),
    /// Other extended-range value.
    Extended(u64),
    Broadcast,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("M17 address longer than 9 characters: {0:?}")]
    TooLong(String),
}

fn encode_chars(s: &[u8]) -> u64 {
    s.iter().rev().fold(0u64, |acc, &c| {
        let c = c.to_ascii_uppercase();
        // Characters outside the alphabet encode as space.
        let v = CHARS.iter().skip(1).position(|&x| x == c).map(|p| p as u64 + 1).unwrap_or(0);
        acc * 40 + v
    })
}

fn decode_chars(mut v: u64) -> String {
    let mut s = String::new();
    while v > 0 {
        s.push(CHARS[(v % 40) as usize] as char);
        v /= 40;
    }
    s
}

impl Address {
    /// Parse a callsign such as `"N0CALL"`, `"M17-OLU C"`, `"@ALL"` or `"#TAG"`.
    pub fn parse(s: &str) -> Result<Address, AddressError> {
        if s == "@ALL" {
            return Ok(Address::Broadcast);
        }
        if let Some(rest) = s.strip_prefix('#') {
            if rest.len() > 8 {
                return Err(AddressError::TooLong(s.into()));
            }
            return Ok(Address::Hash(EXTENDED_START + encode_chars(rest.as_bytes())));
        }
        if s.len() > 9 {
            return Err(AddressError::TooLong(s.into()));
        }
        let v = encode_chars(s.as_bytes());
        Ok(if v == 0 { Address::Reserved } else { Address::Callsign(v) })
    }

    pub fn from_value(v: u64) -> Address {
        let v = v & BROADCAST;
        match v {
            0 => Address::Reserved,
            BROADCAST => Address::Broadcast,
            v if v < EXTENDED_START => Address::Callsign(v),
            v if v < HASH_END => Address::Hash(v),
            v => Address::Extended(v),
        }
    }

    pub fn value(&self) -> u64 {
        match *self {
            Address::Reserved => 0,
            Address::Callsign(v) | Address::Hash(v) | Address::Extended(v) => v,
            Address::Broadcast => BROADCAST,
        }
    }

    pub fn from_bytes(b: &[u8]) -> Address {
        Address::from_value(b[..6].iter().fold(0u64, |acc, &x| (acc << 8) | u64::from(x)))
    }

    pub fn to_bytes(&self) -> [u8; 6] {
        let v = self.value();
        let mut out = [0u8; 6];
        for (i, o) in out.iter_mut().enumerate() {
            *o = (v >> (8 * (5 - i))) as u8;
        }
        out
    }

    /// The 9th character, which by convention names a reflector module ("M17-OLU C" → 'C').
    pub fn module(&self) -> Option<char> {
        match self {
            Address::Callsign(_) => self.to_string().chars().nth(8).filter(|c| c.is_ascii_uppercase()),
            _ => None,
        }
    }

    pub fn is_valid_source(&self) -> bool {
        matches!(self, Address::Callsign(_) | Address::Hash(_))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Address::Reserved => write!(f, ""),
            Address::Callsign(v) => write!(f, "{}", decode_chars(v)),
            Address::Hash(v) => write!(f, "#{}", decode_chars(v - EXTENDED_START)),
            Address::Extended(v) => write!(f, "<0x{v:012X}>"),
            Address::Broadcast => write!(f, "@ALL"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specification_test_vector() {
        assert_eq!(Address::parse("AB1CD").unwrap().value(), 0x9F_DD51);
        assert_eq!(Address::from_value(0x9F_DD51).to_string(), "AB1CD");
    }

    #[test]
    fn ranges_and_specials() {
        assert_eq!(Address::parse("@ALL").unwrap(), Address::Broadcast);
        assert_eq!(Address::parse("   ").unwrap(), Address::Reserved);
        assert_eq!(Address::parse("ab1cd").unwrap().value(), 0x9F_DD51, "lowercase accepted");
        assert_eq!(Address::parse("AB*CD").unwrap(), Address::parse("AB CD").unwrap(), "invalid char = space");
        assert_eq!(Address::parse(".........").unwrap().value(), EXTENDED_START - 1, "largest standard address");
        assert!(Address::parse("TOOLONGCALL").is_err());
        let h = Address::parse("#OLU").unwrap();
        assert!(matches!(h, Address::Hash(_)));
        assert_eq!(h.to_string(), "#OLU");
        assert!(matches!(Address::from_value(0xEE6B_2800_0000 + 7_000_000_000_000), Address::Extended(_)));
    }

    #[test]
    fn bytes_round_trip_and_module() {
        let a = Address::parse("M17-OLU C").unwrap();
        assert_eq!(Address::from_bytes(&a.to_bytes()), a);
        assert_eq!(a.to_string(), "M17-OLU C");
        assert_eq!(a.module(), Some('C'));
        assert_eq!(Address::parse("N0CALL").unwrap().module(), None);
        // Trailing spaces do not change the value.
        assert_eq!(Address::parse("N0CALL   ").unwrap(), Address::parse("N0CALL").unwrap());
    }
}
