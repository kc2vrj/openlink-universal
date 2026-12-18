//! Interop helper: a Homebrew repeater that logs into a master, optionally keys up one group call,
//! and prints every DMRD frame it receives as a JSON line (with the decoded LC).
//!
//! fake_repeater MASTER_ADDR RADIO_ID PASSPHRASE LISTEN_SECS [send:SRC:TG:SLOT:STREAM_ID] [bursts:FILE] [record:FILE]
//!
//! bursts: the call sent is FILE's records instead of a built one, one every 60 ms. A record is
//! 34 bytes: the DMRD flags byte (its frame type and data type / voice sequence are kept; slot
//! and call type come from send:), then the 33-byte burst. record: append every received frame
//! to FILE in that form.

use olu_dmr::fec::emb;
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::lc::{read_full, write_full, Lc, LcKind, LC_OPT_GROUP};
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::Output;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::timeout;

fn call(src: u32, dst: u32, ts2: bool, stream: u32) -> Vec<Dmrd> {
    let s = if ts2 { 0x80 } else { 0 };
    let lc = Lc::new(LC_OPT_GROUP, dst, src);
    let mk = |bits: u8, seq: u8, payload: [u8; 33]| Dmrd { seq, src, dst, peer_id: 0, bits: s | bits, stream_id: stream, payload, ber: None, rssi: None };
    let mut v = vec![];
    let mut h = [0u8; 33];
    write_full(&lc, LcKind::Header, &mut h);
    v.push(mk(0x21, 0, h));
    let frags = emb::encode(&lc.0);
    for sf in 0..3u8 {
        for n in 0..6u8 {
            let mut p = [0x33u8; 33];
            if (1..=4).contains(&n) {
                emb::insert(&mut p, &frags[(n - 1) as usize]);
            }
            v.push(mk(if n == 0 { 0x10 } else { n }, 1 + sf * 6 + n, p));
        }
    }
    let mut t = [0u8; 33];
    write_full(&lc, LcKind::Terminator, &mut t);
    v.push(mk(0x22, 19, t));
    v
}

async fn send(sock: &UdpSocket, outs: Vec<Output>) {
    for o in outs {
        if let Output::Send(a, b) = o {
            sock.send_to(&b, a).await.unwrap();
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: fake_repeater MASTER_ADDR RADIO_ID PASSPHRASE LISTEN_SECS [send:SRC:TG:SLOT:STREAM] [bursts:FILE] [record:FILE]");
        std::process::exit(2);
    }
    let master = a[1].parse().expect("master addr");
    let id: u32 = a[2].parse().expect("radio id");
    let listen = Duration::from_secs(a[4].parse().expect("secs"));
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut c = PeerClient::new(PeerClientConfig {
        radio_id: id,
        master,
        passphrase: a[3].clone().into_bytes(),
        config: PeerConfig { callsign: "OLUTEST".into(), rx_freq: "449000000".into(), tx_freq: "444000000".into(), tx_power: "1".into(), latitude: "0.0".into(), longitude: "0.0".into(), height: "1".into(), location: "loopback".into(), description: "interop".into(), url: "x".into(), ..Default::default() },
        options: None,
        loose: false,
        max_missed: 3,
        acls: vec![],
    });
    send(&sock, c.tick(Instant::now())).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 600];
    while c.state() != UplinkState::Connected {
        if Instant::now() > deadline {
            println!("{{\"event\":\"login_failed\",\"state\":\"{:?}\"}}", c.state());
            std::process::exit(1);
        }
        if let Ok(Ok((n, from))) = timeout(Duration::from_secs(1), sock.recv_from(&mut buf)).await {
            let outs = c.handle(&buf[..n], from, Instant::now());
            send(&sock, outs).await;
        } else {
            send(&sock, c.tick(Instant::now())).await;
        }
    }
    println!("{{\"event\":\"connected\",\"id\":{id}}}");
    let opt = |k: &str| a[5..].iter().find_map(|s| s.strip_prefix(k)).map(str::to_string);
    let mut record = opt("record:").map(|f| std::fs::File::create(f).expect("record file"));
    let bursts = opt("bursts:").map(|f| std::fs::read(f).expect("bursts file"));
    let mut pending: Vec<Dmrd> = vec![];
    if let Some(spec) = opt("send:") {
        let p: Vec<u32> = spec.split(':').map(|x| x.parse().unwrap()).collect();
        tokio::time::sleep(Duration::from_millis(500)).await;
        pending = match &bursts {
            Some(b) => b
                .chunks_exact(34)
                .enumerate()
                .map(|(i, r)| Dmrd {
                    seq: i as u8,
                    src: p[0],
                    dst: p[1],
                    peer_id: 0,
                    bits: if p[2] == 2 { 0x80 } else { 0 } | (r[0] & 0x3F),
                    stream_id: p[3],
                    payload: r[1..].try_into().unwrap(),
                    ber: None,
                    rssi: None,
                })
                .collect(),
            None => call(p[0], p[1], p[2] == 2, p[3]),
        };
        pending.reverse();
    }
    // A recorded call goes out in real time.
    let pace = if bursts.is_some() { Duration::from_millis(60) } else { Duration::ZERO };
    let mut next_tx = Instant::now();
    let end = Instant::now() + listen;
    let mut frags: Vec<[bool; 32]> = vec![];
    let mut next_ping = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if !pending.is_empty() && Instant::now() >= next_tx {
            let f = pending.pop().expect("not empty");
            send(&sock, c.send_dmrd(&f)).await;
            next_tx += pace;
            if pending.is_empty() {
                println!("{{\"event\":\"sent\"}}");
            }
        }
        if Instant::now() > next_ping {
            send(&sock, c.tick(Instant::now())).await;
            next_ping = Instant::now() + Duration::from_secs(5);
        }
        let wait = if pending.is_empty() { Duration::from_millis(60) } else { next_tx.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)) };
        let Ok(Ok((n, from))) = timeout(wait, sock.recv_from(&mut buf)).await else { continue };
        for o in c.handle(&buf[..n], from, Instant::now()) {
            match o {
                Output::Received(d) => {
                    if let Some(r) = record.as_mut() {
                        std::io::Write::write_all(r, &[&[d.bits][..], &d.payload[..]].concat()).unwrap();
                    }
                    let kind;
                    let mut lc_dst = String::from("null");
                    if d.is_voice_header() {
                        kind = "header";
                        frags.clear();
                        if let Some(l) = read_full(&d.payload, LcKind::Header) { lc_dst = l.dst().to_string(); }
                    } else if d.is_terminator() {
                        kind = "terminator";
                        if let Some(l) = read_full(&d.payload, LcKind::Terminator) { lc_dst = l.dst().to_string(); }
                    } else if d.frame_type() == 0 && (1..=4).contains(&d.dtype_vseq()) {
                        kind = "voice";
                        frags.push(emb::extract(&d.payload));
                        if d.dtype_vseq() == 4 && frags.len() >= 4 {
                            let l = frags.len();
                            let f4 = [frags[l - 4], frags[l - 3], frags[l - 2], frags[l - 1]];
                            if let Some(b) = emb::decode(&f4) { lc_dst = Lc(b).dst().to_string(); }
                        }
                    } else {
                        kind = "voice";
                    }
                    println!(
                        "{{\"event\":\"frame\",\"kind\":\"{kind}\",\"src\":{},\"dst\":{},\"slot\":{},\"stream\":{},\"peer\":{},\"lc_dst\":{lc_dst}}}",
                        d.src, d.dst, d.slot().number(), d.stream_id, d.peer_id
                    );
                }
                Output::Send(a, b) => { sock.send_to(&b, a).await.unwrap(); }
                Output::Event(e) => println!("{{\"event\":\"state\",\"detail\":\"{e:?}\"}}"),
            }
        }
    }
    send(&sock, c.shutdown()).await;
}
