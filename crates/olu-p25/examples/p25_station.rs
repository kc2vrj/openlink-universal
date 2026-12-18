//! Interop helper: a test P25 station, printing one JSON line per record.
//!
//! net REFLECTOR CALLSIGN SECS [send:SRC:DST:SUPERFRAMES]  link to a reflector like a gateway
//! rpt LISTEN_PORT GATEWAY SECS [send:SRC:DST:SUPERFRAMES] act as the repeater behind a gateway
//!
//! A sent call is SUPERFRAMES × (LDU1 + LDU2) records, the first IMBE byte counting records
//! 0, 1, ..., then an end record; one record every 20 ms, starting 1 s after start. A fifth
//! field `aes` marks the call encrypted (algorithm ID 0x84) to exercise blocking.
//!
//! Further options: `imbe:FILE` sends the IMBE frames in FILE (11 bytes each) instead of
//! markers, as many records as it holds; `record:FILE` writes each received IMBE frame to FILE.

use olu_p25::frame::{imbe_offset, record_len, END};
use olu_p25::{Callsign, DataFrame, Packet};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn call(src: u32, dst: u32, superframes: usize, algid: u8, imbe: Option<&[u8]>) -> Vec<Vec<u8>> {
    let mut v = vec![];
    let mut n = 0u8;
    let total = imbe.map_or(superframes * 18, |b| b.len() / 11);
    for i in 0..total {
        {
            let k = if i % 18 < 9 { 0x62 + (i % 18) as u8 } else { 0x6B + (i % 18 - 9) as u8 };
            let mut r = vec![0u8; record_len(k).unwrap()];
            r[0] = k;
            match k {
                0x65 => r[1..4].copy_from_slice(&dst.to_be_bytes()[1..]),
                0x66 => r[1..4].copy_from_slice(&src.to_be_bytes()[1..]),
                0x70 => r[1] = algid,
                _ => {}
            }
            match imbe {
                Some(b) => r[imbe_offset(k).unwrap()..][..11].copy_from_slice(&b[i * 11..][..11]),
                None => r[imbe_offset(k).unwrap()] = n,
            }
            n = n.wrapping_add(1);
            v.push(r);
        }
    }
    let mut end = vec![0u8; 17];
    end[0] = END;
    v.push(end);
    v
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = || -> ! {
        eprintln!("usage: p25_station net REFLECTOR CALLSIGN SECS [send:SRC:DST:SF] | rpt LISTEN_PORT GATEWAY SECS [send:SRC:DST:SF]");
        std::process::exit(2)
    };
    let (net, sock, peer, secs, send_arg, call_sign) = match args.get(1).map(String::as_str) {
        Some("net") if args.len() >= 5 => (true, UdpSocket::bind("127.0.0.1:0").unwrap(), args[2].parse::<SocketAddr>().unwrap(), args[4].parse::<u64>().unwrap(), args.get(5), Callsign::new(&args[3])),
        Some("rpt") if args.len() >= 5 => (false, UdpSocket::bind(format!("127.0.0.1:{}", args[2])).unwrap(), args[3].parse::<SocketAddr>().unwrap(), args[4].parse::<u64>().unwrap(), args.get(5), Callsign::new("")),
        _ => usage(),
    };
    sock.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    let opt = |k: &str| args[5..].iter().find_map(|a| a.strip_prefix(k).map(String::from));
    let imbe = opt("imbe:").map(|f| std::fs::read(f).expect("imbe file"));
    let mut record = opt("record:").map(|f| std::fs::File::create(f).expect("record file"));
    let records = send_arg
        .filter(|s| s.starts_with("send:"))
        .map(|s| {
            let p: Vec<&str> = s.split(':').collect();
            let algid = if p.get(4) == Some(&"aes") { 0x84 } else { 0x80 };
            call(p[1].parse().unwrap(), p[2].parse().unwrap(), p[3].parse().unwrap(), algid, imbe.as_deref())
        })
        .unwrap_or_default();
    let poll = Packet::Poll(call_sign).encode();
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
            match Packet::parse(&buf[..n]) {
                Some(Packet::Poll(_)) if net && !linked => {
                    linked = true;
                    println!(r#"{{"event":"linked"}}"#);
                }
                Some(Packet::Data(f)) => {
                    if let (Some(r), Some(i)) = (record.as_mut(), f.imbe()) {
                        std::io::Write::write_all(r, i).unwrap();
                    }
                    print_record(&f)
                }
                _ => {}
            }
        }
        if linked && next < records.len() && start.elapsed() > Duration::from_secs(1) && last_tx.elapsed() >= Duration::from_millis(20) {
            sock.send_to(&records[next], peer).unwrap();
            next += 1;
            last_tx = Instant::now();
            if next == records.len() {
                println!(r#"{{"event":"sent","records":{next}}}"#);
            }
        }
    }
    if net && linked {
        let _ = sock.send_to(&Packet::Unlink(call_sign).encode(), peer);
    }
}

fn print_record(f: &DataFrame) {
    let mut extra = String::new();
    if let Some(d) = f.record_dst() {
        extra = format!(r#","dst":{d}"#);
    }
    if let Some(s) = f.record_src() {
        extra = format!(r#","src":{s}"#);
    }
    if f.kind() == 0x64 {
        extra = format!(r#","lcf":{}"#, f.rec[1]);
    }
    match f.imbe() {
        Some(i) => println!(r#"{{"event":"rec","kind":"{:02x}"{extra},"marker":{}}}"#, f.kind(), i[0]),
        None => println!(r#"{{"event":"rec","kind":"{:02x}"}}"#, f.kind()),
    }
}
