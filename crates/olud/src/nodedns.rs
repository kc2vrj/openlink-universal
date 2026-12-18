//! AllStar node lookup: the network publishes each registered node in DNS as a TXT record,
//! `<node>.nodes.allstarlink.org` → `"NN=<node>" "IP=<address>" "PT=<port>"`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DOMAIN: &str = "nodes.allstarlink.org";
const IAX2_PORT: u16 = 4569;
/// How long an answer, and a failure, is kept.
const KEEP: Duration = Duration::from_secs(300);
const KEEP_FAILURE: Duration = Duration::from_secs(30);
/// Per try (two tries): an answer comes before a held call gives up waiting for it.
const WAIT: Duration = Duration::from_millis(1200);
const TYPE_TXT: u16 = 16;

type Answer = Result<SocketAddr, String>;
static CACHE: Mutex<Option<HashMap<String, (Instant, Answer)>>> = Mutex::new(None);

/// Where AllStar node `node` (digits) is: its registered address and IAX2 port.
pub(crate) async fn lookup(node: &str) -> Answer {
    if node.is_empty() || node.len() > 9 || !node.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{node:?} is not a node number"));
    }
    if let Some((at, a)) = CACHE.lock().expect("dns cache").as_ref().and_then(|c| c.get(node).cloned()) {
        if at.elapsed() < if a.is_ok() { KEEP } else { KEEP_FAILURE } {
            return a;
        }
    }
    let a = ask(&format!("{node}.{DOMAIN}")).await;
    let mut c = CACHE.lock().expect("dns cache");
    let map = c.get_or_insert_with(HashMap::new);
    prune(map, Instant::now());
    map.insert(node.to_string(), (Instant::now(), a.clone()));
    a
}

/// Drop answers older than `KEEP` and failures older than `KEEP_FAILURE`.
fn prune(map: &mut HashMap<String, (Instant, Answer)>, now: Instant) {
    map.retain(|_, (at, a)| now.duration_since(*at) < if a.is_ok() { KEEP } else { KEEP_FAILURE });
}

async fn ask(name: &str) -> Answer {
    let server = nameserver(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default());
    let bind: SocketAddr = if server.is_ipv4() { "0.0.0.0:0".parse().expect("addr") } else { "[::]:0".parse().expect("addr") };
    let sock = tokio::net::UdpSocket::bind(bind).await.map_err(|e| format!("DNS socket: {e}"))?;
    let mut buf = vec![0u8; 1500];
    for _ in 0..2 {
        let id: u16 = rand::random();
        sock.send_to(&query(name, id), server).await.map_err(|e| format!("DNS query to {server}: {e}"))?;
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            match tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
                Err(_) => break,
                Ok(Err(e)) => return Err(format!("DNS reply from {server}: {e}")),
                // Another server's packet, or an old query's reply: keep waiting.
                Ok(Ok((n, from))) if from == server && n >= 2 && u16::from_be_bytes([buf[0], buf[1]]) == id => return parse(&buf[..n], id),
                Ok(Ok(_)) => {}
            }
        }
    }
    Err(format!("no answer from DNS server {server}"))
}

/// The first `nameserver` in resolv.conf text, or 1.1.1.1.
fn nameserver(conf: &str) -> SocketAddr {
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|a| a.trim().parse::<std::net::IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .next()
        .unwrap_or_else(|| "1.1.1.1:53".parse().expect("addr"))
}

/// A recursive TXT query for `name`.
fn query(name: &str, id: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.').filter(|l| !l.is_empty()) {
        b.push(label.len().min(63) as u8);
        b.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    b.push(0);
    b.extend_from_slice(&TYPE_TXT.to_be_bytes());
    b.extend_from_slice(&[0, 1]);
    b
}

/// Past the name at `i` (labels, or a compression pointer).
fn skip_name(b: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let l = *b.get(i)?;
        match l {
            0 => return Some(i + 1),
            l if l & 0xC0 == 0xC0 => return b.get(i + 1).map(|_| i + 2),
            l if l & 0xC0 == 0 => i += 1 + usize::from(l),
            _ => return None,
        }
    }
}

fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]))
}

/// The node's address from a reply to query `id`.
fn parse(b: &[u8], id: u16) -> Answer {
    let bad = || "malformed DNS reply".to_string();
    if b.len() < 12 || be16(b, 0) != Some(id) || b[2] & 0x80 == 0 {
        return Err(bad());
    }
    match b[3] & 0x0F {
        0 => {}
        3 => return Err("node not registered (no such name)".into()),
        r => return Err(format!("DNS error {r}")),
    }
    let (qd, an) = (be16(b, 4).ok_or_else(bad)?, be16(b, 6).ok_or_else(bad)?);
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(b, i).ok_or_else(bad)? + 4;
    }
    let (mut ip, mut port) = (None, IAX2_PORT);
    for _ in 0..an {
        i = skip_name(b, i).ok_or_else(bad)?;
        let typ = be16(b, i).ok_or_else(bad)?;
        let len = usize::from(be16(b, i + 8).ok_or_else(bad)?);
        let data = b.get(i + 10..i + 10 + len).ok_or_else(bad)?;
        i += 10 + len;
        if typ != TYPE_TXT {
            continue;
        }
        let mut j = 0;
        while j < data.len() {
            let n = usize::from(data[j]);
            let s = data.get(j + 1..j + 1 + n).ok_or_else(bad)?;
            j += 1 + n;
            let s = String::from_utf8_lossy(s);
            if let Some(v) = s.strip_prefix("IP=") {
                ip = Some(v.trim().parse::<std::net::IpAddr>().map_err(|_| format!("bad address {v:?} for the node"))?);
            } else if let Some(v) = s.strip_prefix("PT=") {
                port = v.trim().parse().map_err(|_| format!("bad port {v:?} for the node"))?;
            }
        }
    }
    if i > b.len() {
        return Err(bad());
    }
    ip.map(|ip| SocketAddr::new(ip, port)).ok_or_else(|| "node not registered (no address published)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response to `query(name, id)` carrying `strings` as one TXT record, its name as a
    /// compression pointer to the question.
    fn answer(name: &str, id: u16, rcode: u8, strings: &[&str]) -> Vec<u8> {
        let mut b = query(name, id);
        b[2] |= 0x80; // QR
        b[3] = (b[3] & 0xF0) | rcode;
        if !strings.is_empty() {
            b[7] = 1; // ANCOUNT
            b.extend_from_slice(&[0xC0, 12, 0, 16, 0, 1, 0, 0, 0, 60]);
            let rdata: Vec<u8> = strings.iter().flat_map(|s| std::iter::once(s.len() as u8).chain(s.bytes())).collect();
            b.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            b.extend_from_slice(&rdata);
        }
        b
    }

    #[test]
    fn query_is_well_formed() {
        let q = query("41002.nodes.allstarlink.org", 0x1234);
        assert_eq!(&q[..12], &[0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&q[12..18], b"\x0541002");
        assert_eq!(&q[q.len() - 4..], &[0, 16, 0, 1]);
        assert_eq!(q[q.len() - 5], 0);
    }

    #[test]
    fn parses_txt_answer() {
        let n = "41002.nodes.allstarlink.org";
        let r = answer(n, 7, 0, &["NN=41002", "IP=203.0.113.4", "PT=4569"]);
        assert_eq!(parse(&r, 7), Ok("203.0.113.4:4569".parse().unwrap()));
        // Port left out: the IAX2 default.
        let r = answer(n, 7, 0, &["NN=41002", "IP=203.0.113.4"]);
        assert_eq!(parse(&r, 7), Ok("203.0.113.4:4569".parse().unwrap()));
    }

    #[test]
    fn bad_answers_are_errors() {
        let n = "41002.nodes.allstarlink.org";
        let good = answer(n, 7, 0, &["NN=41002", "IP=203.0.113.4", "PT=4569"]);
        assert!(parse(&good, 8).is_err(), "wrong id");
        assert!(parse(&answer(n, 7, 3, &[]), 7).is_err(), "NXDOMAIN");
        assert!(parse(&answer(n, 7, 0, &[]), 7).is_err(), "no answers");
        assert!(parse(&answer(n, 7, 0, &["NN=41002", "PT=4569"]), 7).is_err(), "no IP=");
        assert!(parse(&answer(n, 7, 0, &["IP=nonsense"]), 7).is_err(), "bad IP");
        for cut in 0..good.len() {
            assert!(parse(&good[..cut], 7).is_err(), "truncated at {cut}");
        }
        assert!(parse(&[], 7).is_err());
    }

    #[test]
    fn nameserver_from_resolv_conf() {
        assert_eq!(nameserver("# x\nsearch lan\nnameserver 127.0.0.53\nnameserver 1.1.1.1\n"), "127.0.0.53:53".parse().unwrap());
        assert_eq!(nameserver("nameserver ::1\n"), "[::1]:53".parse().unwrap());
        assert_eq!(nameserver(""), "1.1.1.1:53".parse().unwrap());
    }

    #[test]
    fn lookup_fits_inside_the_verify_wait() {
        assert!(WAIT * 2 < olu_iax2::endpoint::VERIFY_TIMEOUT);
    }

    #[test]
    fn failures_are_forgotten_after_30s() {
        let now = Instant::now();
        let mut m: HashMap<String, (Instant, Answer)> = HashMap::new();
        m.insert("1".into(), (now - Duration::from_secs(31), Err("x".into())));
        m.insert("2".into(), (now - Duration::from_secs(31), Ok("1.2.3.4:4569".parse().unwrap())));
        m.insert("3".into(), (now - Duration::from_secs(301), Ok("1.2.3.4:4569".parse().unwrap())));
        prune(&mut m, now);
        let mut left: Vec<&String> = m.keys().collect();
        left.sort();
        assert_eq!(left, vec!["2"]);
    }
}

