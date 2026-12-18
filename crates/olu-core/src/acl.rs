//! Access control lists.
//!
//! Syntax: `PERMIT:ALL`, `DENY:1`, `PERMIT:3100,3120-3129`. An ID matching any range gets the
//! list's action; any other ID gets the opposite.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Acl {
    pub permit: bool,
    pub ranges: Vec<(u32, u32)>,
    /// Upper bound used for `ALL` and for validation.
    pub max: u32,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AclError {
    #[error("ACL must look like PERMIT:<list> or DENY:<list>, got {0:?}")]
    Syntax(String),
    #[error("ACL value out of range ({min}-{max}): {entry}")]
    Range { entry: String, min: u32, max: u32 },
}

impl Acl {
    pub fn permit_all(max: u32) -> Acl {
        Acl { permit: true, ranges: vec![(1, max)], max }
    }

    /// Parse with an explicit maximum (DMR IDs or peer IDs).
    pub fn parse(s: &str, max: u32) -> Result<Acl, AclError> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(Acl::permit_all(max));
        }
        let (action, list) = s.split_once(':').ok_or_else(|| AclError::Syntax(s.to_string()))?;
        let permit = match action.trim().to_ascii_uppercase().as_str() {
            "PERMIT" => true,
            "DENY" => false,
            _ => return Err(AclError::Syntax(s.to_string())),
        };
        let mut ranges = Vec::new();
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            if entry.eq_ignore_ascii_case("ALL") {
                ranges.push((1, max));
                break;
            }
            let range_err = || AclError::Range { entry: entry.to_string(), min: 1, max };
            let (lo, hi) = match entry.split_once('-') {
                Some((a, b)) => (
                    a.trim().parse::<u32>().map_err(|_| AclError::Syntax(entry.to_string()))?,
                    b.trim().parse::<u32>().map_err(|_| AclError::Syntax(entry.to_string()))?,
                ),
                None => {
                    let v = entry.parse::<u32>().map_err(|_| AclError::Syntax(entry.to_string()))?;
                    (v, v)
                }
            };
            if lo > hi || lo < 1 || hi > max {
                return Err(range_err());
            }
            ranges.push((lo, hi));
        }
        Ok(Acl { permit, ranges, max })
    }

    /// True if `id` is allowed.
    pub fn check(&self, id: u32) -> bool {
        if self.ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&id)) {
            self.permit
        } else {
            !self.permit
        }
    }
}

impl fmt::Display for Acl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", if self.permit { "PERMIT" } else { "DENY" })?;
        if self.ranges == [(1, self.max)] {
            return write!(f, "ALL");
        }
        let parts: Vec<String> = self
            .ranges
            .iter()
            .map(|&(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") })
            .collect();
        write!(f, "{}", parts.join(","))
    }
}

impl FromStr for Acl {
    type Err = AclError;
    fn from_str(s: &str) -> Result<Acl, AclError> {
        Acl::parse(s, crate::DMR_ID_MAX)
    }
}

impl TryFrom<String> for Acl {
    type Error = AclError;
    fn try_from(s: String) -> Result<Acl, AclError> {
        s.parse()
    }
}

impl From<Acl> for String {
    fn from(a: Acl) -> String {
        a.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permit_all() {
        let a: Acl = "PERMIT:ALL".parse().unwrap();
        assert!(a.check(1) && a.check(3100) && a.check(crate::DMR_ID_MAX));
        assert_eq!(a.to_string(), "PERMIT:ALL");
    }

    #[test]
    fn deny_list_and_ranges() {
        let a: Acl = "DENY:1,1000-1999".parse().unwrap();
        assert!(!a.check(1));
        assert!(!a.check(1500));
        assert!(a.check(2));
        assert!(a.check(2000));
        assert_eq!(a.to_string(), "DENY:1,1000-1999");
    }

    #[test]
    fn permit_list() {
        let a: Acl = "PERMIT:3100,91".parse().unwrap();
        assert!(a.check(3100) && a.check(91));
        assert!(!a.check(9));
    }

    #[test]
    fn empty_is_permit_all() {
        assert!(Acl::parse("", 10).unwrap().check(5));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!("ALLOW:1".parse::<Acl>(), Err(AclError::Syntax(_))));
        assert!(matches!("PERMIT:0".parse::<Acl>(), Err(AclError::Range { .. })));
        assert!(matches!("PERMIT:5-2".parse::<Acl>(), Err(AclError::Range { .. })));
        assert!(matches!("PERMIT:abc".parse::<Acl>(), Err(AclError::Syntax(_))));
    }
}
