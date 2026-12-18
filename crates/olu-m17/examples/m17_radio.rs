//! Interop helper: a test M17 station. Links to a reflector module, answers keepalives, optionally
//! transmits one stream, and prints one JSON line per event until LISTEN_SECS elapse.
//!
//! usage: m17_radio REFLECTOR_ADDR CALLSIGN MODULE LISTEN_SECS [send:DST:STREAM_ID:FRAMES]
//!        [payload:FILE] [record:FILE]
//!
//! payload: the sent frames' 16-byte payloads come from FILE (Codec2 3200 frames, two per M17
//! frame), as many frames as it holds; otherwise each payload is the frame number repeated.
//! record: received payloads are written to FILE, back to back.

use olu_m17::{Address, Lsf, Packet, StreamFrame, TypeField};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: m17_radio REFLECTOR_ADDR CALLSIGN MODULE LISTEN_SECS [send:DST:STREAM_ID:FRAMES] [payload:FILE] [record:FILE]");
        std::process::exit(2);
    }
    let reflector: SocketAddr = args[1].parse().expect("reflector address");
    let call = Address::parse(&args[2]).expect("callsign");
    let module = args[3].chars().next().expect("module");
    let listen = Duration::from_secs(args[4].parse().expect("seconds"));
    let opt = |k: &str| args[5..].iter().find_map(|a| a.strip_prefix(k).map(String::from));
    let payloads: Option<Vec<u8>> = opt("payload:").map(|f| std::fs::read(f).expect("payload file"));
    let mut record = opt("record:").map(|f| std::fs::File::create(f).expect("record file"));
    let send = opt("send:").map(|s| {
        let p: Vec<&str> = s.split(':').collect();
        let frames = match &payloads {
            Some(b) => (b.len() / 16) as u16,
            None => p[2].parse::<u16>().expect("frames"),
        };
        (p[0].to_string(), u16::from_str_radix(p[1], 16).expect("hex stream id"), frames)
    });

    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    sock.send_to(&Packet::Conn { callsign: call, module }.encode(), reflector).unwrap();
    let start = Instant::now();
    let mut linked = false;
    let mut next_tx = 0u16;
    let mut buf = [0u8; 512];
    while start.elapsed() < listen {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from != reflector {
                continue;
            }
            match Packet::parse(&buf[..n]) {
                Ok(Packet::Ackn) => {
                    linked = true;
                    println!(r#"{{"event":"linked","t_ms":{}}}"#, start.elapsed().as_millis());
                }
                Ok(Packet::Nack) => {
                    println!(r#"{{"event":"nack"}}"#);
                    return;
                }
                Ok(Packet::Ping { callsign }) => {
                    println!(r#"{{"event":"ping","from":"{callsign}","t_ms":{}}}"#, start.elapsed().as_millis());
                    sock.send_to(&Packet::Pong { callsign: call }.encode(), reflector).unwrap();
                }
                Ok(Packet::Disc { .. }) => {
                    println!(r#"{{"event":"disc","t_ms":{}}}"#, start.elapsed().as_millis());
                    return;
                }
                Ok(Packet::Stream(f)) => {
                    if let Some(r) = record.as_mut() {
                        std::io::Write::write_all(r, &f.payload).unwrap();
                    }
                    println!(
                    r#"{{"event":"frame","stream_id":"{:04x}","src":"{}","dst":"{}","type":{},"fn":{},"last":{},"payload0":{}}}"#,
                    f.stream_id,
                    f.lsf.src,
                    f.lsf.dst,
                    f.lsf.type_field.0,
                    f.frame_number(),
                    f.is_last(),
                    f.payload[0]
                    )
                }
                Ok(other) => println!(r#"{{"event":"other","packet":"{other:?}"}}"#),
                Err(e) => println!(r#"{{"event":"bad_packet","len":{n},"error":"{e}"}}"#),
            }
        }
        // Transmit 1 s after linking, one frame per 40 ms.
        if let Some((dst, sid, frames)) = &send {
            if linked && next_tx < *frames && start.elapsed() >= Duration::from_millis(1000 + 40 * u64::from(next_tx)) {
                // On a fixed 40 ms clock from the start, so polling delays do not add up.
                let fn_ = if next_tx + 1 == *frames { next_tx | 0x8000 } else { next_tx };
                let f = StreamFrame {
                    stream_id: *sid,
                    lsf: Lsf { dst: Address::parse(dst).expect("dst"), src: call, type_field: TypeField::VOICE_3200, meta: [0; 14] },
                    fn_,
                    payload: match &payloads {
                        Some(b) => b[usize::from(next_tx) * 16..][..16].try_into().unwrap(),
                        None => [next_tx as u8; 16],
                    },
                };
                sock.send_to(&f.encode(), reflector).unwrap();
                next_tx += 1;
                if next_tx == *frames {
                    println!(r#"{{"event":"sent","frames":{frames}}}"#);
                }
            }
        }
    }
    if linked {
        let _ = sock.send_to(&Packet::Disc { callsign: Some(call) }.encode(), reflector);
    }
}
