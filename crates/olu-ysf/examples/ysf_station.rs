//! Interop helper: a test YSF station. Prints one JSON line per event.
//!
//! usage:
//!   ysf_station gw REFLECTOR_ADDR CALLSIGN SECS [send:SRC:FRAMES]
//!       links to a reflector as a gateway (polls every 5 s)
//!   ysf_station modem BIND_ADDR GATEWAY_ADDR SECS [send:SRC:FRAMES]
//!       stands in for a hotspot modem host on a gateway's repeater port
//!   ysf_station status REFLECTOR_ADDR
//!       sends a status request and prints the reply

use olu_ysf::fich::{Fich, DT_VD_MODE2, FI_COMMUNICATIONS, FI_HEADER, FI_TERMINATOR};
use olu_ysf::frame::SYNC;
use olu_ysf::{Callsign, DataFrame, Packet};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn frame(gw: &str, src: &str, i: u8, frames: u8) -> DataFrame {
    let fi = if i == 0 { FI_HEADER } else if i + 1 == frames { FI_TERMINATOR } else { FI_COMMUNICATIONS };
    let mut radio = [0u8; 120];
    radio[..5].copy_from_slice(&SYNC);
    radio[5..30].copy_from_slice(&Fich { fi, dt: DT_VD_MODE2, fn_: if fi == FI_COMMUNICATIONS { (i - 1) % 7 } else { 0 }, ft: 6, ..Default::default() }.encode());
    radio[30..].fill(i);
    DataFrame { gateway: Callsign::new(gw), src: Callsign::new(src), dst: Callsign::new("ALL"), counter: i & 0x7F, eot: fi == FI_TERMINATOR, radio, stream_id: 0 }
}

fn print_frame(f: &DataFrame) {
    let fich = f.fich();
    println!(
        r#"{{"event":"frame","gateway":"{}","src":"{}","dst":"{}","counter":{},"eot":{},"fich_ok":{},"fi":{},"marker":{}}}"#,
        f.gateway.text(),
        f.src.text(),
        f.dst.text(),
        f.counter,
        f.eot,
        fich.is_some(),
        fich.map(|x| x.fi as i32).unwrap_or(-1),
        f.radio[30]
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = || -> ! {
        eprintln!("usage: ysf_station gw REFLECTOR CALLSIGN SECS [send:SRC:FRAMES] | modem BIND GATEWAY SECS [send:SRC:FRAMES] | status REFLECTOR");
        std::process::exit(2)
    };
    if args.len() < 3 {
        usage();
    }
    let sock;
    let peer: SocketAddr;
    let call;
    let secs;
    let send_arg;
    match args[1].as_str() {
        "status" => {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            s.send_to(b"YSFS", args[2].parse::<SocketAddr>().unwrap()).unwrap();
            let mut buf = [0u8; 256];
            match s.recv_from(&mut buf) {
                Ok((n, _)) => match Packet::parse(&buf[..n]) {
                    Some(Packet::StatusReply(st)) => println!(r#"{{"event":"status","len":{n},"id":{},"name":"{}","description":"{}","count":{}}}"#, st.id, st.name, st.description, st.count),
                    _ => println!(r#"{{"event":"bad_status","len":{n}}}"#),
                },
                Err(_) => println!(r#"{{"event":"no_status"}}"#),
            }
            return;
        }
        "gw" if args.len() >= 5 => {
            sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            peer = args[2].parse().unwrap();
            call = args[3].clone();
            secs = args[4].parse::<u64>().unwrap();
            send_arg = args.get(5).cloned();
        }
        "modem" if args.len() >= 5 => {
            sock = UdpSocket::bind(&args[2]).unwrap();
            peer = args[3].parse().unwrap();
            call = "MODEM".into();
            secs = args[4].parse::<u64>().unwrap();
            send_arg = args.get(5).cloned();
        }
        _ => usage(),
    }
    let gw_mode = args[1] == "gw";
    let send = send_arg.map(|s| {
        let p: Vec<&str> = s.split(':').collect();
        (p[1].to_string(), p[2].parse::<u8>().unwrap())
    });
    sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let start = Instant::now();
    let mut last_poll: Option<Instant> = None;
    let mut linked = !gw_mode;
    let mut sent = 0u8;
    let mut last_tx = Instant::now();
    let mut buf = [0u8; 512];
    while start.elapsed() < Duration::from_secs(secs) {
        if gw_mode && last_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
            sock.send_to(&Packet::Poll(Callsign::new(&call)).encode(), peer).unwrap();
            last_poll = Some(Instant::now());
        }
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            match Packet::parse(&buf[..n]) {
                Some(Packet::Poll(c)) => {
                    if gw_mode && !linked {
                        linked = true;
                        println!(r#"{{"event":"linked","reflector":"{}","t_ms":{}}}"#, c.text(), start.elapsed().as_millis());
                    } else if !gw_mode {
                        // A gateway polls its modem host; answer like one.
                        sock.send_to(&Packet::Poll(Callsign::new("MODEM")).encode(), from).unwrap();
                    }
                }
                Some(Packet::Data(d)) => print_frame(&d),
                Some(_) => {}
                None => println!(r#"{{"event":"unknown","len":{n}}}"#),
            }
        }
        if let Some((src, frames)) = &send {
            if linked && start.elapsed() > Duration::from_secs(2) && sent < *frames && last_tx.elapsed() >= Duration::from_millis(100) {
                let gw = if gw_mode { call.as_str() } else { "" };
                sock.send_to(&frame(gw, src, sent, *frames).encode(), peer).unwrap();
                sent += 1;
                last_tx = Instant::now();
                if sent == *frames {
                    println!(r#"{{"event":"sent","frames":{frames}}}"#);
                }
            }
        }
    }
    if gw_mode && linked {
        let _ = sock.send_to(&Packet::Unlink(Callsign::new(&call)).encode(), peer);
    }
}
