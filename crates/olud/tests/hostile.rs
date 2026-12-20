//! Hostile traffic against a running olud: every protocol's listener gets random datagrams,
//! protocol-shaped garbage and mutated valid packets. Nothing may panic, every system must keep
//! serving, and memory must stay bounded. Also checks the allow/deny lists and the per-source
//! rate limit end to end.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// Well-formed or nearly well-formed packets of each protocol, to mutate.
fn seeds() -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = vec![];
    let cs = |s: &str, n: usize| {
        let mut b = s.as_bytes().to_vec();
        b.resize(n, b' ');
        b
    };
    // DMR Homebrew: login, key, config, ping, close, DMRD.
    v.push([b"RPTL".as_slice(), &[0, 0, 0x0C, 0x1C]].concat());
    v.push([b"RPTK".as_slice(), &[0, 0, 0x0C, 0x1C], &[7u8; 32]].concat());
    v.push([b"RPTC".as_slice(), &[0, 0, 0x0C, 0x1C], &[b' '; 294]].concat());
    v.push([b"RPTPING".as_slice(), &[0, 0, 0x0C, 0x1C]].concat());
    v.push([b"RPTCL".as_slice(), &[0, 0, 0x0C, 0x1C]].concat());
    v.push([b"RPTO".as_slice(), &[0, 0, 0x0C, 0x1C], b"TS1=91;TS2=3100"].concat());
    let mut dmrd = b"DMRD".to_vec();
    dmrd.extend([1, 0, 0, 1, 0, 0, 91, 0, 0, 0x0C, 0x1C, 0x21, 1, 2, 3, 4]);
    dmrd.extend([0x55u8; 33]);
    dmrd.extend([0, 0]);
    v.push(dmrd);
    // M17.
    v.push([b"CONN".as_slice(), &[0, 0, 0x4b, 0x13, 0xd1, 0x06], b"A"].concat());
    v.push([b"LSTN".as_slice(), &[0, 0, 0x4b, 0x13, 0xd1, 0x06], b"B"].concat());
    v.push([b"PONG".as_slice(), &[0, 0, 0x4b, 0x13, 0xd1, 0x06]].concat());
    v.push([b"DISC".as_slice(), &[0, 0, 0x4b, 0x13, 0xd1, 0x06]].concat());
    v.push([b"M17 ".as_slice(), &[0u8; 50]].concat());
    // YSF.
    v.push([b"YSFP".as_slice(), &cs("N0CALL", 10)].concat());
    v.push([b"YSFU".as_slice(), &cs("N0CALL", 10)].concat());
    v.push(b"YSFS".to_vec());
    v.push([b"YSFD".as_slice(), &cs("N0CALL", 10), &cs("N0CALL", 10), &cs("ALL", 10), &[0u8; 121]].concat());
    // D-STAR: DExtra link/unlink, DCS link, DPlus connect, DSVT header and voice.
    v.push([cs("N0CALL", 8).as_slice(), b"BA", &[0]].concat());
    v.push([cs("N0CALL", 8).as_slice(), b"B ", &[0]].concat());
    v.push([cs("N0CALL", 8).as_slice(), b"BA", &cs("XRF999", 8)[..], &[0u8; 500]].concat());
    v.push(vec![5, 0, 0x18, 0, 1]);
    v.push([&[0x1c, 0xc0, 4, 0][..], &cs("N0CALL", 16)].concat());
    v.push([b"DSVT".as_slice(), &[0x10, 0, 0, 0, 0x20, 0, 1, 2, 0x12, 0x34, 0x80], &[0u8; 41]].concat());
    v.push([b"DSVT".as_slice(), &[0x20, 0, 0, 0, 0x20, 0, 1, 2, 0x12, 0x34, 0x00], &[0u8; 12]].concat());
    v.push([b"0001".as_slice(), &[0u8; 96]].concat());
    // NXDN.
    v.push([b"NXDNP".as_slice(), &cs("N0CALL", 10), &[0x27, 0xD8]].concat());
    v.push([b"NXDNU".as_slice(), &cs("N0CALL", 10), &[0x27, 0xD8]].concat());
    v.push([b"NXDND".as_slice(), &cs("N0CALL", 10), &[0, 1, 0x27, 0xD8, 0x01], &[0u8; 33]].concat());
    // P25: poll, unlink, LDU records.
    v.push([&[0xF0u8][..], &cs("N0CALL", 10)].concat());
    v.push([&[0xF1u8][..], &cs("N0CALL", 10)].concat());
    for op in [0x62u8, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x6F, 0x70, 0x71, 0x72, 0x73, 0x80] {
        v.push([&[op][..], &[0u8; 21]].concat());
    }
    // USRP: header + audio, and an unkey.
    let mut usrp = b"USRP".to_vec();
    usrp.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    usrp.extend([0u8; 320]);
    v.push(usrp.clone());
    usrp.truncate(32);
    v.push(usrp);
    // IAX2: a NEW full frame with IEs, a POKE, a REGREQ, a mini frame.
    let mut new = vec![0x80, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 6, 1];
    new.extend([0x0B, 2, 0, 2, 0x06, 3, b'o', b'l', b'u', 0x01, 3, b'7', b'0', b'0', 0x36, 0]);
    v.push(new);
    v.push(vec![0x80, 0x02, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 6, 0x1E]);
    v.push(vec![0x80, 0x03, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 6, 0x0D, 0x06, 4, b'd', b'e', b's', b'k']);
    v.push([&[0x00, 0x05, 0x00, 0x10][..], &[0xFFu8; 160]].concat());
    v
}

fn mutate(r: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut p = seed.to_vec();
    match r.below(6) {
        0 => p.truncate(r.below(p.len() + 1)),
        1 => {
            let n = r.below(64);
            let extra = r.bytes(n);
            p.extend(extra);
        }
        _ => {
            for _ in 0..=r.below(4) {
                if !p.is_empty() {
                    let i = r.below(p.len());
                    p[i] = r.next() as u8;
                }
            }
        }
    }
    p
}

fn config() -> String {
    r#"version = 1
[global]
max_pps_per_source = 0
[api]
listen = "127.0.0.1:0"

[[system]]
name = "MASTER"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "s3cret-pass"
[[system]]
name = "OBP"
mode = "openbridge"
listen = "127.0.0.1:0"
network_id = 3129100
target = "127.0.0.1:9"
passphrase = "obp-pass"
[[system]]
name = "M17"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "ABC"
[[system]]
name = "YSF"
mode = "ysf-reflector"
listen = "127.0.0.1:0"
reflector_name = "Y"
[[system]]
name = "DEXTRA"
mode = "dstar-reflector"
protocol = "dextra"
listen = "127.0.0.1:0"
callsign = "XRF999"
modules = "ABC"
[[system]]
name = "DCS"
mode = "dstar-reflector"
protocol = "dcs"
listen = "127.0.0.1:0"
callsign = "DCS999"
modules = "ABC"
[[system]]
name = "DPLUS"
mode = "dstar-reflector"
protocol = "dplus"
listen = "127.0.0.1:0"
callsign = "REF999"
modules = "ABC"
[[system]]
name = "NXDN"
mode = "nxdn-reflector"
listen = "127.0.0.1:0"
tg = 10200
[[system]]
name = "P25"
mode = "p25-reflector"
listen = "127.0.0.1:0"
tg = 10200
[[system]]
name = "USRP"
mode = "usrp"
listen = "127.0.0.1:0"
remote = "127.0.0.1:9"
[[system]]
name = "IAX"
mode = "iax2"
node = "100"
listen = "127.0.0.1:0"
require_calltoken = false
[[system.accept]]
user = "olu"
exten = "700"
passphrase = "iax-secret"
[[system.peer]]
user = "desk"
passphrase = "desk-secret"
[[system]]
name = "IAXTOKEN"
mode = "iax2"
profile = "allstar"
node = "1998"
listen = "127.0.0.1:0"
[[system.accept]]
exten = "1998"
from = ["*"]

[[system]]
name = "LIMITED"
mode = "ysf-reflector"
listen = "127.0.0.1:0"
reflector_name = "L"
max_pps_per_source = 50
[[system]]
name = "DENIED"
mode = "ysf-reflector"
listen = "127.0.0.1:0"
reflector_name = "D"
deny = ["127.0.0.0/8"]

[[m17_bridge]]
name = "MB"
members = ["M17:A", "M17:B"]
[[dstar_bridge]]
name = "DB"
members = ["DEXTRA:A", "DCS:B", "DPLUS:C"]
[[ysf_bridge]]
name = "YB"
members = ["YSF", "LIMITED"]
[[analog_bridge]]
name = "AB"
members = ["USRP", "IAX"]
"#
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_traffic_is_survived() {
    let panics = Arc::new(AtomicUsize::new(0));
    let first: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    {
        let (p, f) = (panics.clone(), first.clone());
        std::panic::set_hook(Box::new(move |info| {
            p.fetch_add(1, Ordering::SeqCst);
            eprintln!("PANIC: {info}");
            let mut g = f.lock().unwrap();
            if g.is_none() {
                *g = Some(format!("{info}"));
            }
        }));
    }
    let h = olud::start(olu_config::Config::from_toml(&config()).unwrap()).await.unwrap();
    let systems: Vec<(String, SocketAddr)> = h.addrs.iter().map(|(n, a)| (n.clone(), *a)).collect();
    assert_eq!(systems.len(), 14, "{systems:?}");
    let api = h.api_addr.unwrap();
    let rss = |status: &str| -> u64 {
        status.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    let rss0 = rss(&std::fs::read_to_string("/proc/self/status").unwrap_or_default());

    let per_system: usize = std::env::var("OLU_HOSTILE_PACKETS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000);
    let fuzz: Vec<(String, SocketAddr)> = systems.iter().filter(|(n, _)| n != "LIMITED" && n != "DENIED").cloned().collect();
    let sent = tokio::task::spawn_blocking(move || {
        let seeds = seeds();
        let mut r = Rng(0x0123_4567_89AB_CDEF);
        // Several sockets, so per-address state (clients, logins) sees many sources.
        let socks: Vec<UdpSocket> = (0..32).map(|_| UdpSocket::bind("127.0.0.1:0").unwrap()).collect();
        let mut sent = 0usize;
        for (_, addr) in &fuzz {
            for i in 0..per_system {
                let p = match r.below(4) {
                    0 => {
                        let n = r.below(1500);
                        r.bytes(n)
                    }
                    1 => {
                        // A seed's first bytes (its magic), then garbage.
                        let s = &seeds[r.below(seeds.len())];
                        let k = r.below(s.len().min(6) + 1);
                        let n = r.below(400);
                        [&s[..k], &r.bytes(n)[..]].concat()
                    }
                    _ => {
                        let s = seeds[r.below(seeds.len())].clone();
                        mutate(&mut r, &s)
                    }
                };
                if socks[r.below(socks.len())].send_to(&p, addr).is_ok() {
                    sent += 1;
                }
                if i % 2000 == 0 {
                    // Let the daemon drain its sockets.
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        sent
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(panics.load(Ordering::SeqCst), 0, "panicked: {:?}", first.lock().unwrap());

    // Every system is still running and answering: a YSF poll gets its reply, and every
    // system's packet counter moved.
    let st = h.status.read().unwrap().systems.clone();
    for (n, _) in &systems {
        let s = st.get(n).unwrap_or_else(|| panic!("{n} missing"));
        if n != "DENIED" && n != "LIMITED" {
            assert!(s.rx_packets > 0, "{n}: {s:?}");
        }
    }
    let ysf = systems.iter().find(|(n, _)| n == "YSF").unwrap().1;
    // From another address: the fuzzing sockets, all on 127.0.0.1, may have linked as many
    // clients as one address may have.
    let c = UdpSocket::bind("127.0.0.2:0").unwrap();
    c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    c.send_to(&[b"YSFP".as_slice(), b"N0CALL    "].concat(), ysf).unwrap();
    let mut buf = [0u8; 64];
    let (n, _) = c.recv_from(&mut buf).expect("YSF still answers");
    assert!(buf[..n].starts_with(b"YSFP"), "{:?}", &buf[..n]);
    // One address cannot fill a reflector: 17 gateways from one address, 16 linked.
    let fill: Vec<UdpSocket> = (0..17).map(|_| UdpSocket::bind("127.0.0.3:0").unwrap()).collect();
    for s in &fill {
        s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        s.send_to(&[b"YSFP".as_slice(), b"N0CALL    "].concat(), ysf).unwrap();
    }
    let answered = fill.iter().filter(|s| s.recv_from(&mut buf).is_ok()).count();
    assert_eq!(answered, olu_core::net::MAX_CLIENTS_PER_ADDRESS);
    // The API still answers.
    let mut t = std::net::TcpStream::connect(api).unwrap();
    use std::io::{Read, Write};
    t.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut s = String::new();
    t.read_to_string(&mut s).unwrap();
    assert!(s.starts_with("HTTP/1.1 200"), "{s}");

    // Allow/deny and rate limit: the denied system takes nothing, the limited one about its
    // rate (50/s, burst 100) from one source.
    let by_name = |n: &str| systems.iter().find(|(x, _)| x == n).unwrap().1;
    let one = UdpSocket::bind("127.0.0.1:0").unwrap();
    for i in 0..2000 {
        // In bursts: on a busy host, all at once overflows the kernel's buffer uncounted.
        if i % 50 == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        one.send_to(&[b"YSFP".as_slice(), b"N0CALL    "].concat(), by_name("DENIED")).unwrap();
        one.send_to(&[b"YSFP".as_slice(), b"N0CALL    "].concat(), by_name("LIMITED")).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(1600)).await;
    // Counters reach the status once a second, on the next packet.
    one.send_to(b"YSFS", by_name("DENIED")).unwrap();
    one.send_to(b"YSFS", by_name("LIMITED")).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = h.status.read().unwrap().systems.clone();
    let (d, l) = (&st["DENIED"], &st["LIMITED"]);
    assert_eq!(d.rx_packets, 0, "{d:?}");
    assert!(d.dropped_denied >= 500, "{d:?}");
    assert!(l.rx_packets <= 300 && l.rx_packets >= 100, "{l:?}");
    // (Some of the 2000 may be lost in the kernel buffer before the limiter sees them.)
    assert!(l.dropped_rate_limited >= 500, "{l:?}");

    let rss1 = rss(&std::fs::read_to_string("/proc/self/status").unwrap_or_default());
    eprintln!("sent {sent} hostile packets to {} systems; RSS {rss0} kB -> {rss1} kB", fuzz_count());
    assert!(rss1 < rss0 + 100_000, "memory grew from {rss0} kB to {rss1} kB");
    h.stop().await;
    assert_eq!(panics.load(Ordering::SeqCst), 0, "panicked: {:?}", first.lock().unwrap());
}

fn fuzz_count() -> usize {
    12
}
