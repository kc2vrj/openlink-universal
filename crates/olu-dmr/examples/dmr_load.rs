//! Load generator: many Homebrew repeaters log into a set of masters and key up group calls in
//! real time, and every voice burst is timed from its send to each arrival.
//!
//! dmr_load HOST BASE_PORT SYSTEMS PEERS_PER_SYSTEM STREAMS SECS PASSPHRASE
//!
//! System s listens on BASE_PORT + s. Peer p of system s has radio ID 3100000 + s * 1000 + p.
//! Calls: stream j is sent by peer 0 of system 2j on TG 1000 + 2j, timeslot 2, one burst every
//! 60 ms, in calls of CALL_SECS with a second between them. The configuration (see
//! interop/load/run.sh) bridges systems 2j and 2j + 1 on that TG, so each burst should reach
//! the system's other peers (repeat) and every peer of the next system.
//!
//! Prints one JSON line: connect time, bursts sent, arrivals, expected arrivals, and latency
//! percentiles in microseconds.

use olu_codec::ambe2::params_to_dmr;
use olu_dmr::burst::CallBuilder;
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::lc::{Lc, LC_OPT_GROUP};
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::Output;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

const CALL_SECS: u64 = 30;

/// When each (source, sequence) burst was sent.
type Sent = Arc<Mutex<HashMap<(u32, u8), Instant>>>;

struct Totals {
    sent: u64,
    expected: u64,
    arrived: u64,
    lat_us: Vec<u32>,
}

async fn out(sock: &UdpSocket, outs: Vec<Output>) {
    for o in outs {
        if let Output::Send(a, b) = o {
            let _ = sock.send_to(&b, a).await;
        }
    }
}

/// The bursts of one call lasting `secs`: header, voice bursts (A-F, with sync and the embedded
/// LC) carrying FEC-valid AMBE+2 frames of varying parameters, so a transcoder decodes real
/// work, and a terminator.
fn call(src: u32, dst: u32, stream: u32, secs: u64) -> Vec<Dmrd> {
    let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, dst, src), 1, true, stream);
    let mut v = vec![b.header()];
    let mut x = u64::from(src) ^ u64::from(stream) << 20 | 1;
    let mut frame = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let mut p = [0u8; 7];
        p.copy_from_slice(&x.to_be_bytes()[..7]);
        p[6] &= 0x80; // 49 bits
        params_to_dmr(&p)
    };
    for _ in 0..(secs * 1000 / 60) {
        let f = [frame(), frame(), frame()];
        v.push(b.voice(&f));
    }
    v.push(b.terminator());
    v
}

#[allow(clippy::too_many_arguments)]
async fn peer(id: u32, master: SocketAddr, pass: String, talk: Option<u32>, receivers: u64, start: Arc<tokio::sync::Barrier>, secs: u64, sent: Sent, totals: Arc<Mutex<Totals>>, connected: tokio::sync::mpsc::Sender<Duration>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
    let mut c = PeerClient::new(PeerClientConfig {
        radio_id: id,
        master,
        passphrase: pass.into_bytes(),
        config: PeerConfig { callsign: "LOAD".into(), rx_freq: "449000000".into(), tx_freq: "444000000".into(), tx_power: "1".into(), latitude: "0.0".into(), longitude: "0.0".into(), height: "1".into(), location: "loopback".into(), description: "load".into(), url: "x".into(), ..Default::default() },
        options: None,
        loose: false,
        max_missed: 3,
        acls: vec![],
    });
    let t0 = Instant::now();
    let mut buf = [0u8; 600];
    out(&sock, c.tick(t0)).await;
    while c.state() != UplinkState::Connected {
        match tokio::time::timeout(Duration::from_secs(1), sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                let o = c.handle(&buf[..n], from, Instant::now());
                out(&sock, o).await;
            }
            _ => out(&sock, c.tick(Instant::now())).await,
        }
        if t0.elapsed() > Duration::from_secs(60) {
            eprintln!("peer {id}: no login");
            return;
        }
    }
    let _ = connected.send(t0.elapsed()).await;
    start.wait().await;
    let end = Instant::now() + Duration::from_secs(secs);
    let mut lat = vec![];
    let mut arrived = 0u64;
    let (mut nsent, mut seq, mut stream) = (0u64, 0u8, id);
    let mut queue: Vec<Dmrd> = vec![];
    let mut next_tx = Instant::now() + Duration::from_millis(u64::from(id % 1000) * 7 % 1000);
    let mut next_ping = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        let now = Instant::now();
        if let Some(tg) = talk {
            if now >= next_tx {
                if queue.is_empty() {
                    stream = stream.wrapping_add(0x0100_0000);
                    queue = call(id, tg, stream, CALL_SECS);
                    queue.reverse();
                }
                let mut f = queue.pop().expect("call has bursts");
                f.seq = seq;
                seq = seq.wrapping_add(1);
                sent.lock().expect("sent").insert((id, f.seq), Instant::now());
                out(&sock, c.send_dmrd(&f)).await;
                nsent += 1;
                next_tx += Duration::from_millis(60);
                if queue.is_empty() {
                    next_tx += Duration::from_secs(1);
                }
            }
        }
        if now >= next_ping {
            out(&sock, c.tick(now)).await;
            next_ping = now + Duration::from_secs(5);
        }
        let wait = if talk.is_some() { next_tx.min(next_ping) } else { next_ping.min(end) };
        let Ok(Ok((n, from))) = tokio::time::timeout(wait.saturating_duration_since(Instant::now()).max(Duration::from_micros(200)), sock.recv_from(&mut buf)).await else { continue };
        let at = Instant::now();
        for o in c.handle(&buf[..n], from, at) {
            match o {
                Output::Received(d) => {
                    if let Some(t) = sent.lock().expect("sent").get(&(d.src, d.seq)) {
                        arrived += 1;
                        lat.push(at.duration_since(*t).as_micros().min(u128::from(u32::MAX)) as u32);
                    }
                }
                Output::Send(a, b) => {
                    let _ = sock.send_to(&b, a).await;
                }
                Output::Event(_) => {}
            }
        }
    }
    out(&sock, c.shutdown()).await;
    let mut t = totals.lock().expect("totals");
    t.sent += nsent;
    t.expected += nsent * receivers;
    t.arrived += arrived;
    t.lat_us.extend(lat);
}

fn pct(v: &[u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    // LOAD_THREADS: the generator's worker threads (1 by default: more compete with olud for the cores).
    let threads = std::env::var("LOAD_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build().expect("runtime").block_on(run());
}

async fn run() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 8 {
        eprintln!("usage: dmr_load HOST BASE_PORT SYSTEMS PEERS_PER_SYSTEM STREAMS SECS PASSPHRASE");
        std::process::exit(2);
    }
    let host: std::net::IpAddr = a[1].parse().expect("host");
    let base: u16 = a[2].parse().expect("port");
    let systems: u32 = a[3].parse().expect("systems");
    let per: u32 = a[4].parse().expect("peers");
    let streams: u32 = a[5].parse().expect("streams");
    let secs: u64 = a[6].parse().expect("secs");
    assert!(streams * 2 <= systems, "each stream needs its own pair of systems");
    let n = (systems * per) as usize;
    let start = Arc::new(tokio::sync::Barrier::new(n + 1));
    let sent: Sent = Arc::default();
    let totals = Arc::new(Mutex::new(Totals { sent: 0, expected: 0, arrived: 0, lat_us: vec![] }));
    let (ctx, mut crx) = tokio::sync::mpsc::channel(n);
    let mut tasks = vec![];
    let t0 = Instant::now();
    for s in 0..systems {
        for p in 0..per {
            let id = 3_100_000 + s * 1000 + p;
            let talk = (p == 0 && s % 2 == 0 && s / 2 < streams).then_some(1000 + s);
            let master = SocketAddr::new(host, base + s as u16);
            let (pass, start, sent, totals, ctx) = (a[7].clone(), start.clone(), sent.clone(), totals.clone(), ctx.clone());
            tasks.push(tokio::spawn(peer(id, master, pass, talk, u64::from(2 * per - 1), start, secs, sent, totals, ctx)));
            // Do not flood the masters with logins.
            if (s * per + p) % 50 == 49 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    drop(ctx);
    let mut logged = 0;
    let mut slowest = Duration::ZERO;
    while logged < n {
        match tokio::time::timeout(Duration::from_secs(90), crx.recv()).await {
            Ok(Some(d)) => {
                logged += 1;
                slowest = slowest.max(d);
            }
            _ => break,
        }
    }
    let connect = t0.elapsed();
    eprintln!("{logged}/{n} peers logged in in {:.1} s; calls for {secs} s", connect.as_secs_f64());
    if logged < n {
        println!("{{\"error\":\"only {logged} of {n} peers logged in\"}}");
        std::process::exit(1);
    }
    start.wait().await;
    for t in tasks {
        let _ = t.await;
    }
    let mut t = totals.lock().expect("totals");
    t.lat_us.sort_unstable();
    let v = &t.lat_us;
    println!(
        "{{\"peers\":{n},\"systems\":{systems},\"streams\":{streams},\"secs\":{secs},\"connect_s\":{:.2},\"slowest_login_ms\":{},\"sent\":{},\"expected\":{},\"arrived\":{},\"loss_pct\":{:.3},\"lat_us\":{{\"p50\":{},\"p90\":{},\"p99\":{},\"p999\":{},\"max\":{}}}}}",
        connect.as_secs_f64(),
        slowest.as_millis(),
        t.sent,
        t.expected,
        t.arrived,
        if t.expected > 0 { 100.0 * (t.expected.saturating_sub(t.arrived)) as f64 / t.expected as f64 } else { 0.0 },
        pct(v, 0.5),
        pct(v, 0.9),
        pct(v, 0.99),
        pct(v, 0.999),
        v.last().copied().unwrap_or(0)
    );
}
