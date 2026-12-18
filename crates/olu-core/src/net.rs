//! IP networks for allow and deny lists: `192.0.2.7`, `192.0.2.0/24`, `2001:db8::/32`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Clients one IP address may link to a reflector at once (several hotspots can share an address
/// behind NAT; a spoofed flood cannot fill the reflector from one).
pub const MAX_CLIENTS_PER_ADDRESS: usize = 16;

/// True if `from` may link another client, given the addresses already linked.
pub fn address_has_room<'a, T: 'a>(linked: impl Iterator<Item = (&'a std::net::SocketAddr, T)>, from: std::net::SocketAddr) -> bool {
    let ip = canonical(from.ip());
    linked.filter(|(a, _)| canonical(a.ip()) == ip).count() < MAX_CLIENTS_PER_ADDRESS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

/// An IPv4 address carried in IPv6 (`::ffff:a.b.c.d`, as a dual-stack socket reports it) as
/// IPv4, so one rule covers both.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn mask4(a: Ipv4Addr, prefix: u8) -> u32 {
    let m = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
    u32::from(a) & m
}

fn mask6(a: Ipv6Addr, prefix: u8) -> u128 {
    let m = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
    u128::from(a) & m
}

impl IpNet {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(n), IpAddr::V4(a)) => mask4(a, self.prefix) == u32::from(n),
            (IpAddr::V6(n), IpAddr::V6(a)) => mask6(a, self.prefix) == u128::from(n),
            _ => false,
        }
    }
}

impl FromStr for IpNet {
    type Err = String;

    fn from_str(s: &str) -> Result<IpNet, String> {
        let s = s.trim();
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr = canonical(IpAddr::from_str(a).map_err(|_| format!("{s:?} is not an IP address or network (e.g. 192.0.2.0/24)"))?);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => p.parse::<u8>().ok().filter(|p| *p <= max).ok_or_else(|| format!("{s:?}: the prefix length must be 0-{max}"))?,
            None => max,
        };
        let addr = match addr {
            IpAddr::V4(a) => IpAddr::V4(Ipv4Addr::from(mask4(a, prefix))),
            IpAddr::V6(a) => IpAddr::V6(Ipv6Addr::from(mask6(a, prefix))),
        };
        Ok(IpNet { addr, prefix })
    }
}

impl std::fmt::Display for IpNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks() {
        let n: IpNet = "192.0.2.77/24".parse().unwrap();
        assert_eq!(n.to_string(), "192.0.2.0/24");
        assert!(n.contains("192.0.2.1".parse().unwrap()));
        assert!(n.contains("::ffff:192.0.2.200".parse().unwrap()));
        assert!(!n.contains("192.0.3.1".parse().unwrap()));
        assert!(!n.contains("2001:db8::1".parse().unwrap()));
        let one: IpNet = "198.51.100.9".parse().unwrap();
        assert!(one.contains("198.51.100.9".parse().unwrap()) && !one.contains("198.51.100.8".parse().unwrap()));
        let v6: IpNet = "2001:db8::/32".parse().unwrap();
        assert!(v6.contains("2001:db8:ffff::1".parse().unwrap()) && !v6.contains("2001:db9::1".parse().unwrap()));
        let all: IpNet = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
        let linked: Vec<(std::net::SocketAddr, ())> = (0..MAX_CLIENTS_PER_ADDRESS as u16).map(|p| (std::net::SocketAddr::from(([192, 0, 2, 1], 1000 + p)), ())).collect();
        assert!(!address_has_room(linked.iter().map(|(a, b)| (a, b)), "192.0.2.1:9".parse().unwrap()));
        assert!(!address_has_room(linked.iter().map(|(a, b)| (a, b)), "[::ffff:192.0.2.1]:9".parse().unwrap()));
        assert!(address_has_room(linked.iter().map(|(a, b)| (a, b)), "192.0.2.2:9".parse().unwrap()));
        assert!(address_has_room(linked[1..].iter().map(|(a, b)| (a, b)), "192.0.2.1:9".parse().unwrap()));
        for bad in ["", "1.2.3", "1.2.3.4/33", "::/129", "example.net", "1.2.3.4/x"] {
            assert!(bad.parse::<IpNet>().is_err(), "{bad}");
        }
    }
}
