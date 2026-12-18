//! The EchoLink directory: login and list-request lines, list parsing (full and differential,
//! plain or zlib-compressed) and the in-memory station table built from them.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::net::Ipv4Addr;

/// One station in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub callsign: String,
    /// The text after the leading `.` on the second record line (location and state).
    pub status: String,
    pub node: u32,
    pub ip: Ipv4Addr,
}

impl Entry {
    /// `repeater` (`-R`), `link` (`-L`), `conference` (`*NAME*`) or `station`.
    pub fn kind(&self) -> &'static str {
        let c = self.callsign.to_ascii_uppercase();
        if c.len() > 2 && c.starts_with('*') && c.ends_with('*') {
            "conference"
        } else if c.ends_with("-R") {
            "repeater"
        } else if c.ends_with("-L") {
            "link"
        } else {
            "station"
        }
    }

    /// `(online, busy)` from the `[ON ..]` / `[BUSY ..]` marker in the status text; `(None, None)`
    /// when there is none.
    pub fn presence(&self) -> (Option<bool>, Option<bool>) {
        let s = self.status.to_ascii_uppercase();
        if s.contains("[BUSY") {
            (Some(true), Some(true))
        } else if s.contains("[ON") {
            (Some(true), Some(false))
        } else {
            (None, None)
        }
    }
}

/// A parsed list reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum List {
    Full { snapshot: String, entries: Vec<Entry> },
    Diff { snapshot: String, entries: Vec<Entry>, removed: Vec<String> },
}

/// The login line: `l<CALL>\xAC\xAC<PW>\r<STATUS><version>(<HH>:<DD>)\r<location>\r<email>\r`.
#[allow(clippy::too_many_arguments)]
pub fn login(callsign: &str, password: &str, status: &str, version: &str, now_hh: u8, now_dd: u8, location: &str, email: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.push(b'l');
    v.extend_from_slice(callsign.as_bytes());
    v.extend_from_slice(&[0xAC, 0xAC]);
    v.extend_from_slice(password.as_bytes());
    v.push(b'\r');
    v.extend_from_slice(format!("{status}{version}({now_hh}:{now_dd})").as_bytes());
    v.push(b'\r');
    v.extend_from_slice(location.as_bytes());
    v.push(b'\r');
    v.extend_from_slice(email.as_bytes());
    v.push(b'\r');
    v
}

/// True if the server accepted the login.
pub fn login_ok(reply: &[u8]) -> bool {
    let s = String::from_utf8_lossy(reply);
    s.trim().get(..2).is_some_and(|p| p.eq_ignore_ascii_case("ok"))
}

/// The request for a list newer than `snapshot` (empty for a full list, sent as snapshot `0`).
pub fn list_request(snapshot: &str) -> Vec<u8> {
    let snapshot = if snapshot.is_empty() { "0" } else { snapshot };
    format!("F{snapshot}\r").into_bytes()
}

/// Most bytes a compressed list may inflate to.
pub const MAX_INFLATED: u64 = 16 * 1024 * 1024;

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| l.trim_end_matches('\r'))
}

/// Parse a list reply. A compressed reply is a 4-byte little-endian uncompressed length followed by a
/// zlib stream; it is inflated first. Plain replies start with `@@@` or `DDD`.
pub fn parse_list(raw: &[u8]) -> Result<List, String> {
    let inflated;
    let data: &[u8] = if raw.starts_with(b"@@@") || raw.starts_with(b"DDD") {
        raw
    } else {
        let (len, packed) = match raw.split_first_chunk::<4>() {
            Some((n, rest)) => (u32::from_le_bytes(*n) as u64, rest),
            None => return Err("the directory list is too short".into()),
        };
        if len > MAX_INFLATED {
            return Err(format!("the directory list is too large (it announces {len} bytes, over {MAX_INFLATED})"));
        }
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(packed).take(MAX_INFLATED + 1).read_to_end(&mut out).map_err(|e| format!("cannot inflate the directory list: {e}"))?;
        if out.len() as u64 > MAX_INFLATED {
            return Err(format!("the directory list is too large (over {MAX_INFLATED} bytes inflated)"));
        }
        if !out.starts_with(b"@@@") && !out.starts_with(b"DDD") {
            return Err("the directory list has no @@@ or DDD header".into());
        }
        inflated = out;
        &inflated
    };
    let text = String::from_utf8_lossy(data);
    let mut it = lines(&text);
    let diff = match it.next().map(str::trim) {
        Some("@@@") => false,
        Some("DDD") => true,
        _ => return Err("the directory list has no @@@ or DDD header".into()),
    };
    let head = it.next().ok_or("the directory list has no count line")?.trim();
    let (count, snapshot) = head.split_once(':').unwrap_or((head, ""));
    count.trim().parse::<u32>().map_err(|_| format!("bad count line in the directory list: {head:?}"))?;
    let snapshot = snapshot.trim().to_string();

    let mut entries = Vec::new();
    let mut removed = Vec::new();
    let mut deleting = false;
    while let Some(first) = it.next() {
        let call = first.trim();
        if call.is_empty() {
            break;
        }
        if call.starts_with("+++") {
            if deleting || !diff {
                break;
            }
            deleting = true;
            continue;
        }
        if deleting {
            removed.push(call.to_string());
            continue;
        }
        let mut field = |what: &str| it.next().ok_or_else(|| format!("directory list is cut off in the {what} of {call}"));
        let status = field("status")?.strip_prefix('.').unwrap_or("").trim().to_string();
        let node = field("node number")?.trim().parse::<u32>().map_err(|_| format!("bad node number for {call}"))?;
        let ip = field("address")?.trim().parse::<Ipv4Addr>().map_err(|_| format!("bad address for {call}"))?;
        entries.push(Entry { callsign: call.to_string(), status, node, ip });
    }
    Ok(if diff { List::Diff { snapshot, entries, removed } } else { List::Full { snapshot, entries } })
}

/// The station table: lookups by callsign (case-insensitive), node number and IP address.
#[derive(Debug, Default)]
pub struct Directory {
    snapshot: String,
    by_call: BTreeMap<String, Entry>,
    by_node: HashMap<u32, String>,
    by_ip: HashMap<Ipv4Addr, Vec<String>>,
}

impl Directory {
    pub fn new() -> Self {
        Self::default()
    }

    fn remove(&mut self, key: &str) {
        if let Some(e) = self.by_call.remove(key) {
            if self.by_node.get(&e.node).is_some_and(|k| k == key) {
                self.by_node.remove(&e.node);
            }
            if let Some(v) = self.by_ip.get_mut(&e.ip) {
                v.retain(|k| k != key);
                if v.is_empty() {
                    self.by_ip.remove(&e.ip);
                }
            }
        }
    }

    fn insert(&mut self, e: Entry) {
        let key = e.callsign.to_ascii_uppercase();
        self.remove(&key);
        self.by_node.insert(e.node, key.clone());
        self.by_ip.entry(e.ip).or_default().push(key.clone());
        self.by_call.insert(key, e);
    }

    /// Replace everything (full list) or merge changes (differential).
    pub fn apply(&mut self, l: List) {
        match l {
            List::Full { snapshot, entries } => {
                *self = Self { snapshot, ..Self::default() };
                for e in entries {
                    self.insert(e);
                }
            }
            List::Diff { snapshot, entries, removed } => {
                for c in &removed {
                    self.remove(&c.to_ascii_uppercase());
                }
                for e in entries {
                    self.insert(e);
                }
                if !snapshot.is_empty() {
                    self.snapshot = snapshot;
                }
            }
        }
    }

    pub fn snapshot(&self) -> &str {
        &self.snapshot
    }

    /// Every station listed at `ip`.
    pub fn callsigns_at(&self, ip: Ipv4Addr) -> Vec<&Entry> {
        self.by_ip.get(&ip).map(|v| v.iter().filter_map(|k| self.by_call.get(k)).collect()).unwrap_or_default()
    }

    pub fn by_node(&self, node: u32) -> Option<&Entry> {
        self.by_node.get(&node).and_then(|k| self.by_call.get(k))
    }

    pub fn by_callsign(&self, c: &str) -> Option<&Entry> {
        self.by_call.get(&c.to_ascii_uppercase())
    }

    /// Stations whose callsign or description contains `q` (case-insensitive), or whose node number
    /// starts with it. Returns at most `limit` entries and the number of matches before the limit.
    /// Fewer than two characters match nothing. Order: exact callsign or node number, then callsign
    /// prefix, then the rest; within each group nodes and conferences before personal stations, then
    /// alphabetical.
    pub fn search(&self, q: &str, limit: usize) -> (Vec<&Entry>, usize) {
        let q = q.trim().to_ascii_lowercase();
        if q.chars().count() < 2 {
            return (Vec::new(), 0);
        }
        let digits = q.bytes().all(|b| b.is_ascii_digit());
        let mut hits: Vec<(u8, u8, &Entry)> = Vec::new();
        for (key, e) in &self.by_call {
            let call = key.to_ascii_lowercase();
            let node = e.node.to_string();
            let exact = call == q || (digits && node == q);
            let prefix = call.starts_with(&q);
            if !(exact || prefix || call.contains(&q) || e.status.to_ascii_lowercase().contains(&q) || (digits && node.starts_with(&q))) {
                continue;
            }
            let group = if exact { 0 } else if prefix { 1 } else { 2 };
            let personal = u8::from(e.kind() == "station");
            hits.push((group, personal, e));
        }
        // The table is walked in callsign order, and the sort is stable.
        hits.sort_by_key(|&(g, p, _)| (g, p));
        let total = hits.len();
        (hits.into_iter().take(limit).map(|(_, _, e)| e).collect(), total)
    }

    pub fn len(&self) -> usize {
        self.by_call.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_call.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const FULL: &[u8] = include_bytes!("../tests/fixtures/dir-full.txt");
    const DIFF: &[u8] = include_bytes!("../tests/fixtures/dir-diff.txt");

    #[test]
    fn login_bytes() {
        assert_eq!(
            login("N0CALL-L", "pw", "ONLINE", "1.00B", 13, 14, "Town ST", "a@example.org"),
            b"lN0CALL-L\xAC\xACpw\rONLINE1.00B(13:14)\rTown ST\ra@example.org\r".to_vec()
        );
        assert!(login_ok(b"OK\r\n"));
        assert!(login_ok(b"  ok"));
        assert!(!login_ok(b"BAD PASSWORD"));
        assert!(!login_ok(b""));
        assert_eq!(list_request("482"), b"F482\r".to_vec());
        assert_eq!(list_request(""), b"F0\r".to_vec(), "no snapshot yet: snapshot 0");
    }

    #[test]
    fn full_then_diff() {
        let ip10 = Ipv4Addr::new(192, 0, 2, 10);
        let mut d = Directory::new();
        d.apply(parse_list(FULL).unwrap());
        assert_eq!(d.len(), 3);
        assert_eq!(d.snapshot(), "100");
        let at: Vec<&str> = d.callsigns_at(ip10).iter().map(|e| e.callsign.as_str()).collect();
        assert_eq!(at.len(), 2);
        assert!(at.contains(&"N0CALL-L") && at.contains(&"N0CALL"));
        assert_eq!(d.by_node(100003).unwrap().callsign, "W1TEST-R");
        assert_eq!(d.by_callsign("w1test-r").unwrap().status, "Repeater [ON 09:00]");
        assert_eq!(d.by_callsign("N0CALL").unwrap().status, "[BUSY 02:18]");

        d.apply(parse_list(DIFF).unwrap());
        assert_eq!(d.snapshot(), "101");
        assert_eq!(d.len(), 2);
        assert!(d.by_callsign("N0CALL").is_none());
        assert_eq!(d.by_callsign("W1TEST-R").unwrap().status, "Repeater [BUSY 09:30]");
        assert_eq!(d.callsigns_at(ip10).len(), 1);
        assert!(d.by_node(100002).is_none());
        assert_eq!(d.by_node(100001).unwrap().ip, ip10);
    }

    fn framed(body: &[u8], level: flate2::Compression) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), level);
        z.write_all(body).unwrap();
        let packed = z.finish().unwrap();
        let mut v = (body.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(&packed);
        v
    }

    #[test]
    fn compressed_list_inflates() {
        let framed = framed(FULL, flate2::Compression::default());
        assert_eq!(&framed[4..6], &[0x78, 0x9c]);
        assert_eq!(parse_list(&framed).unwrap(), parse_list(FULL).unwrap());
        assert!(parse_list(&framed[..framed.len() / 2]).is_err());
    }

    #[test]
    fn compressed_list_with_lf_lines_inflates() {
        let lf: Vec<u8> = FULL.iter().copied().filter(|&b| b != b'\r').collect();
        assert_eq!(parse_list(&framed(&lf, flate2::Compression::default())).unwrap(), parse_list(FULL).unwrap());
    }

    #[test]
    fn compressed_list_without_length_prefix_is_an_error() {
        let framed = framed(FULL, flate2::Compression::default());
        // The stream's own first bytes are read as the length; either way it must be an error.
        assert!(parse_list(&framed[4..]).is_err());
    }

    #[test]
    fn compressed_list_not_a_list_is_an_error() {
        let e = parse_list(&framed(b"hello\nworld\n", flate2::Compression::default())).unwrap_err();
        assert!(e.contains("@@@"), "{e}");
    }

    #[test]
    fn compressed_list_length_over_cap_is_an_error() {
        let mut framed = framed(FULL, flate2::Compression::default());
        framed[..4].copy_from_slice(&(MAX_INFLATED as u32 + 1).to_le_bytes());
        let e = parse_list(&framed).unwrap_err();
        assert!(e.contains("too large"), "{e}");
    }

    #[test]
    fn compressed_list_too_large_is_an_error() {
        // 20 MiB of zeros packs into a few kilobytes: inflating it must stop at the limit,
        // even when the header claims a small size.
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..20 {
            z.write_all(&zeros).unwrap();
        }
        let bomb = z.finish().unwrap();
        assert!(bomb.len() < 100_000, "{}", bomb.len());
        let mut framed = 1000u32.to_le_bytes().to_vec();
        framed.extend_from_slice(&bomb);
        let e = parse_list(&framed).unwrap_err();
        assert!(e.contains("too large"), "{e}");
    }

    fn entry(call: &str, node: u32, status: &str) -> Entry {
        Entry { callsign: call.into(), status: status.into(), node, ip: Ipv4Addr::new(192, 0, 2, (node % 250) as u8) }
    }

    fn sample() -> Directory {
        let mut d = Directory::new();
        d.apply(List::Full {
            snapshot: "1".into(),
            entries: vec![
                entry("N0AB", 5001, "[ON 10:00]"),
                entry("N0ABC", 5002, "[BUSY 10:00]"),
                entry("W0XN0", 5003, "[ON 10:00]"),
                entry("N0ABC-L", 5004, "Link [ON 10:00]"),
                entry("K9ZZ-R", 5005, "North repeater n0 area [ON 10:00]"),
                entry("*N0NET*", 5006, "[ON 10:00]"),
                entry("N0", 5007, "[ON 10:00]"),
                entry("W1ABC", 50, "[ON 10:00]"),
            ],
        });
        d
    }

    fn names(v: &[&Entry]) -> Vec<String> {
        v.iter().map(|e| e.callsign.clone()).collect()
    }

    #[test]
    fn search_orders_exact_then_prefix_then_rest() {
        let d = sample();
        let (r, total) = d.search("n0abc", 30);
        assert_eq!(total, 2);
        assert_eq!(names(&r), ["N0ABC", "N0ABC-L"], "exact first, then the prefix match");
        let (r, total) = d.search("N0", 30);
        assert_eq!(total, 7);
        // Exact; then prefix matches (nodes and conferences before stations, then alphabetical); then the rest.
        assert_eq!(names(&r), ["N0", "N0ABC-L", "N0AB", "N0ABC", "*N0NET*", "K9ZZ-R", "W0XN0"]);
    }

    #[test]
    fn search_matches_description_and_digit_prefix() {
        let d = sample();
        let (r, _) = d.search("north", 30);
        assert_eq!(names(&r), ["K9ZZ-R"]);
        let (r, total) = d.search("500", 30);
        assert_eq!(total, 7);
        assert!(r.iter().all(|e| e.node.to_string().starts_with("500")));
        let (r, _) = d.search("5003", 30);
        assert_eq!(names(&r), ["W0XN0"]);
        // An exact node number comes first.
        let (r, _) = d.search("50", 30);
        assert_eq!(r[0].callsign, "W1ABC");
    }

    #[test]
    fn search_needs_two_characters_and_limits() {
        let d = sample();
        assert_eq!(d.search("n", 30), (vec![], 0));
        assert_eq!(d.search(" n ", 30), (vec![], 0));
        assert_eq!(d.search("", 30), (vec![], 0));
        let (r, total) = d.search("n0", 3);
        assert_eq!((r.len(), total), (3, 7));
        let (r, total) = d.search("n0", 0);
        assert_eq!((r.len(), total), (0, 7));
    }

    #[test]
    fn entry_kind_and_presence() {
        assert_eq!(entry("N0AB-R", 1, "").kind(), "repeater");
        assert_eq!(entry("N0AB-L", 1, "").kind(), "link");
        assert_eq!(entry("*TEST*", 1, "").kind(), "conference");
        assert_eq!(entry("N0AB", 1, "").kind(), "station");
        assert_eq!(entry("N0AB", 1, "Town [ON 13:14]").presence(), (Some(true), Some(false)));
        assert_eq!(entry("N0AB", 1, "[busy 02:18]").presence(), (Some(true), Some(true)));
        assert_eq!(entry("N0AB", 1, "somewhere").presence(), (None, None));
    }

    #[test]
    fn truncated_list_is_an_error() {
        assert!(parse_list(b"@@@\n3\nN0CALL").is_err());
        assert!(parse_list(b"@@@\n3\nN0CALL\n.x\n1\nnot-an-ip\n").is_err());
        assert!(parse_list(b"").is_err());
    }
}
