//! Interop helper: a test NXDN station, printing one JSON line per event.
//!
//! net  REFLECTOR CALLSIGN TG SECS [send:SRC:FRAMES]   link to a reflector like a gateway
//! icom LISTEN_PORT GATEWAY SECS [send:SRC:DST:FRAMES] act as the repeater behind a gateway
//!
//! A sent call is a header, FRAMES voice frames (frame byte 20 counts 0, 1, ...) and a trailer,
//! one frame every 80 ms, starting 1 s after start.

use olu_nxdn::frame::{FLAG_END, FLAG_GROUP, FLAG_START, FRAME_LEN, MSG_TX_REL, MSG_VCALL};
use olu_nxdn::{Callsign, DataFrame, Packet};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn call_frames(src: u16, dst: u16, n: u8) -> Vec<[u8; FRAME_LEN]> {
    let ctl = |msg: u8| {
        let mut f = [0u8; FRAME_LEN];
        f[0] = 0x81;
        f[5] = msg;
        f[7] = 0x20;
        f[8..10].copy_from_slice(&src.to_be_bytes());
        f[10..12].copy_from_slice(&dst.to_be_bytes());
        f
    };
    let mut v = vec![ctl(MSG_VCALL)];
    for i in 0..n {
        let mut f = [0u8; FRAME_LEN];
        f[0] = 0xAE;
        f[20] = i;
        v.push(f);
    }
    v.push(ctl(MSG_TX_REL));
    v
}

fn describe(src: u16, dst: u16, flags: Option<u8>, f: &[u8]) {
    let kind = match (f[0], f[5]) {
        (0x81 | 0x83, MSG_VCALL) => "header",
        (0x81 | 0x83, MSG_TX_REL) => "trailer",
        _ => "voice",
    };
    let flags = flags.map(|x| format!(r#","flags":{x}"#)).unwrap_or_default();
    println!(r#"{{"event":"data","kind":"{kind}","src":{src},"dst":{dst}{flags},"marker":{}}}"#, f[20]);
}

fn icom(f: &[u8; FRAME_LEN]) -> Vec<u8> {
    let mut b = vec![0u8; 102];
    b[..8].copy_from_slice(&[b'I', b'C', b'O', b'M', 0x01, 0x01, 0x08, 0xE0]);
    b[37] = 0x23;
    b[38] = if f[0] == 0x81 || f[0] == 0x83 { 0x1C } else { 0x10 };
    b[39] = 0x21;
    b[40..73].copy_from_slice(f);
    b
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = || -> ! {
        eprintln!("usage: nxdn_station net REFLECTOR CALLSIGN TG SECS [send:SRC:FRAMES] | icom LISTEN_PORT GATEWAY SECS [send:SRC:DST:FRAMES]");
        std::process::exit(2)
    };
    let net = match args.get(1).map(String::as_str) {
        Some("net") if args.len() >= 6 => true,
        Some("icom") if args.len() >= 5 => false,
        _ => usage(),
    };
    let (sock, peer, secs, send_arg, tg, call) = if net {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        (s, args[2].parse::<SocketAddr>().unwrap(), args[5].parse::<u64>().unwrap(), args.get(6), args[4].parse::<u16>().unwrap(), Callsign::new(&args[3]))
    } else {
        let s = UdpSocket::bind(format!("127.0.0.1:{}", args[2])).unwrap();
        (s, args[3].parse::<SocketAddr>().unwrap(), args[4].parse::<u64>().unwrap(), args.get(5), 0, Callsign::new(""))
    };
    sock.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
    let frames: Vec<[u8; FRAME_LEN]> = send_arg
        .map(|s| {
            let p: Vec<&str> = s.split(':').collect();
            if net {
                call_frames(p[1].parse().unwrap(), tg, p[2].parse().unwrap())
            } else {
                call_frames(p[1].parse().unwrap(), p[2].parse().unwrap(), p[3].parse().unwrap())
            }
        })
        .unwrap_or_default();
    let (src, dst) = frames.first().map(|f| (u16::from_be_bytes([f[8], f[9]]), u16::from_be_bytes([f[10], f[11]]))).unwrap_or((0, 0));
    let poll = Packet::Poll { callsign: call, tg }.encode();
    let start = Instant::now();
    let mut last_poll = start - Duration::from_secs(10);
    let mut next = 0usize;
    let mut last_tx = start;
    let mut linked = !net;
    let mut buf = [0u8; 512];
    while start.elapsed() < Duration::from_secs(secs) {
        if net && last_poll.elapsed() >= Duration::from_secs(5) {
            sock.send_to(&poll, peer).unwrap();
            last_poll = Instant::now();
        }
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            let b = &buf[..n];
            if net {
                match Packet::parse(b) {
                    Some(Packet::Poll { .. }) if !linked => {
                        linked = true;
                        println!(r#"{{"event":"linked"}}"#);
                    }
                    Some(Packet::Data(f)) => describe(f.src, f.dst, Some(f.flags), &f.frame),
                    _ => {}
                }
            } else if n == 102 && &b[..4] == b"ICOM" {
                describe(u16::from_be_bytes([b[48], b[49]]), u16::from_be_bytes([b[50], b[51]]), None, &b[40..73]);
            }
        }
        if linked && next < frames.len() && start.elapsed() > Duration::from_secs(1) && last_tx.elapsed() >= Duration::from_millis(80) {
            let f = &frames[next];
            let pkt = if net {
                let flags = FLAG_GROUP
                    | if next == 0 { FLAG_START } else { 0 }
                    | if next + 1 == frames.len() { FLAG_END } else { 0 };
                DataFrame { src, dst, flags, frame: *f, stream_id: 0 }.encode()
            } else {
                icom(f)
            };
            sock.send_to(&pkt, peer).unwrap();
            next += 1;
            last_tx = Instant::now();
            if next == frames.len() {
                println!(r#"{{"event":"sent","frames":{next}}}"#);
            }
        }
    }
    if net && linked {
        let _ = sock.send_to(&Packet::Unlink { callsign: call, tg }.encode(), peer);
    }
}
