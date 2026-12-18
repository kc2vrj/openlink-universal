//! Interop helper: a test D-STAR station (DExtra or DCS). Links to a reflector module, sends
//! keepalives, optionally transmits one stream, and prints one JSON line per event.
//!
//! usage: dstar_station dextra|dcs|dplus REFLECTOR_ADDR CALLSIGN OWN_MODULE MODULE SECS [send:MY:RPT2:STREAM_HEX:FRAMES] [ambe:FILE] [record:FILE]
//!
//! ambe: the voice frames' AMBE from FILE (9 bytes each; FRAMES is capped at what it holds)
//! instead of a counting marker. record: append every received voice frame's AMBE to FILE.

use olu_dstar::dsvt::SEQ_LAST;
use olu_dstar::link::{Codec, Msg};
use olu_dstar::{Call, DvFrame, Header, Proto};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 7 {
        eprintln!("usage: dstar_station dextra|dcs|dplus REFLECTOR CALLSIGN OWN_MODULE MODULE SECS [send:MY:RPT2:STREAM_HEX:FRAMES] [ambe:FILE] [record:FILE]");
        std::process::exit(2);
    }
    let proto = match args[1].as_str() {
        "dcs" => Proto::Dcs,
        "dplus" => Proto::DPlus,
        _ => Proto::DExtra,
    };
    let mut codec = Codec::new(proto);
    let refl: SocketAddr = args[2].parse().unwrap();
    let me = Call::with_module(&args[3], args[4].as_bytes()[0]);
    let module = args[5].as_bytes()[0];
    let secs: u64 = args[6].parse().unwrap();
    let opt = |k: &str| args[7..].iter().find_map(|s| s.strip_prefix(k)).map(str::to_string);
    let ambe_file: Option<Vec<u8>> = opt("ambe:").map(|f| std::fs::read(f).expect("ambe file"));
    let mut record = opt("record:").map(|f| std::fs::File::create(f).expect("record file"));
    let send = opt("send:").map(|s| {
        let p: Vec<&str> = s.split(':').collect();
        let mut frames = p[3].parse::<u32>().unwrap();
        if let Some(a) = &ambe_file {
            frames = frames.min((a.len() / 9) as u32);
        }
        (p[0].to_string(), p[1].to_string(), u16::from_str_radix(p[2], 16).unwrap(), frames)
    });
    let mut refl_name = String::new();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    sock.send_to(&codec.link(me, module, ""), refl).unwrap();
    let start = Instant::now();
    let mut linked = false;
    let mut last_ka = Instant::now();
    let mut sent: i32 = -1;
    let mut buf = [0u8; 1024];
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from != refl {
                continue;
            }
            let msgs = codec.decode(from, &buf[..n]);
            if msgs.is_empty() {
                println!(r#"{{"event":"unknown","len":{n}}}"#);
            }
            for m in msgs {
                match m {
                    Msg::Ack => {
                        linked = true;
                        println!(r#"{{"event":"linked"}}"#);
                    }
                    Msg::Nak => {
                        println!(r#"{{"event":"nak"}}"#);
                        return;
                    }
                    Msg::Keepalive { call } => {
                        refl_name = call.base();
                        println!(r#"{{"event":"keepalive","from":"{}"}}"#, call.base())
                    }
                    Msg::Dv(DvFrame::Header { stream_id, header }) => println!(
                        r#"{{"event":"header","stream_id":"{stream_id:04x}","my":"{}","ur":"{}","rpt1":"{}","rpt2":"{}","suffix":"{}","crc_ok":{}}}"#,
                        header.my.text(),
                        header.ur.text(),
                        header.rpt1.text(),
                        header.rpt2.text(),
                        String::from_utf8_lossy(&header.suffix).trim_end(),
                        header.crc_ok()
                    ),
                    Msg::Dv(DvFrame::Voice { stream_id, seq, ambe, .. }) => {
                        if let Some(r) = record.as_mut() {
                            std::io::Write::write_all(r, &ambe).unwrap();
                        }
                        println!(r#"{{"event":"voice","stream_id":"{stream_id:04x}","seq":{},"last":{},"marker":{}}}"#, seq & 0x1F, seq & SEQ_LAST != 0, ambe[0])
                    }
                    Msg::Disconnected | Msg::Unlink { .. } => println!(r#"{{"event":"disconnected"}}"#),
                    Msg::Connect => sock.send_to(&codec.login(me), refl).map(|_| ()).unwrap(),
                    Msg::Link { .. } => println!(r#"{{"event":"other"}}"#),
                }
            }
        }
        if linked && last_ka.elapsed() >= Duration::from_secs(3) {
            sock.send_to(&codec.station_keepalive(&me, &refl_name, module), refl).unwrap();
            last_ka = Instant::now();
        }
        if let Some((my, rpt2, sid, frames)) = &send {
            if linked && sent < *frames as i32 && start.elapsed() >= Duration::from_millis((1020 + 20 * sent) as u64) {
                // On a fixed 20 ms clock from the start, as a radio sends, so polling delays do not
                // add up.
                let f = if sent < 0 {
                    let mut h = Header { flags: [0; 3], rpt2: Call::new(rpt2), rpt1: me, ur: Call::new("CQCQCQ"), my: Call::new(my), suffix: *b"OLU ", crc: [0, 0] };
                    h.fix_crc();
                    DvFrame::Header { stream_id: *sid, header: Box::new(h) }
                } else {
                    let i = sent as u32;
                    let seq = (i % 21) as u8 | if i + 1 == *frames { SEQ_LAST } else { 0 };
                    // Slow data on frame 0 of each superframe is the sync pattern.
                    let data = if matches!(i % 21, 0) { [0x55, 0x2D, 0x16] } else { [0x16, 0x29, 0xF5] };
                    let ambe = match &ambe_file {
                        Some(a) => a[i as usize * 9..][..9].try_into().unwrap(),
                        None => [i as u8; 9],
                    };
                    DvFrame::Voice { stream_id: *sid, seq, ambe, data }
                };
                if let Some(b) = codec.encode_dv(&f) {
                    sock.send_to(&b, refl).unwrap();
                }
                sent += 1;
                if sent == *frames as i32 {
                    println!(r#"{{"event":"sent","frames":{frames}}}"#);
                }
            }
        }
    }
    if linked {
        let _ = sock.send_to(&codec.unlink(me), refl);
    }
}
