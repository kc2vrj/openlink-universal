//! Interop helper: a test USRP station. Optionally sends a 1 kHz tone as keyed voice followed by
//! an unkey, records what it receives, and prints a JSON summary.
//!
//! usage: usrp_station LISTEN_PORT PEER SECS [tone:FRAMES] [dtmf:DIGITS] [play:FILE] [rec:FILE]
//!
//! play: send FILE (raw s16le 8 kHz PCM) as keyed voice instead of a tone, then unkey.
//! rec: write the received voice to FILE as raw PCM.
//!
//! Digits are sent as USRP DTMF packets, 250 ms apart, after the tone (or after 1 s).
//!
//! Summary: received voice frames and unkeys, the RMS level of the received audio, the
//! fraction of its energy at 1 kHz (Goertzel over each frame), and the DTMF digits received.

use olu_usrp::packet::{SAMPLES, VOICE_LEN};
use olu_usrp::{Kind, Packet};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

fn tone_frame(n: usize) -> Vec<u8> {
    (0..SAMPLES)
        .flat_map(|i| {
            let t = (n * SAMPLES + i) as f64 / 8000.0;
            (((2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 8000.0) as i16).to_le_bytes()
        })
        .collect()
}

/// Energy at 1 kHz relative to total energy, and the sum of squares.
fn analyse(pcm: &[u8]) -> (f64, f64) {
    let x: Vec<f64> = pcm
        .chunks(2)
        .map(|c| f64::from(i16::from_le_bytes([c[0], c[1]])))
        .collect();
    let total: f64 = x.iter().map(|v| v * v).sum();
    let k = 2.0 * (2.0 * std::f64::consts::PI * 1000.0 / 8000.0).cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for v in &x {
        let s = v + k * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - k * s1 * s2;
    // A pure tone of N samples puts N/2 × its total energy into the Goertzel power.
    let ratio = if total > 0.0 {
        power / (total * x.len() as f64 / 2.0)
    } else {
        0.0
    };
    (ratio, total)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: usrp_station LISTEN_PORT PEER SECS [tone:FRAMES] [dtmf:DIGITS] [play:FILE] [rec:FILE]");
        std::process::exit(2);
    }
    let sock = UdpSocket::bind(format!("127.0.0.1:{}", args[1])).unwrap();
    let peer: SocketAddr = args[2].parse().unwrap();
    let secs: u64 = args[3].parse().unwrap();
    let play: Option<Vec<u8>> = args[4..]
        .iter()
        .find_map(|s| s.strip_prefix("play:"))
        .map(|f| std::fs::read(f).expect("play file"));
    let mut rec = args[4..]
        .iter()
        .find_map(|s| s.strip_prefix("rec:"))
        .map(|f| std::fs::File::create(f).expect("rec file"));
    let frames: usize = match &play {
        Some(p) => p.len() / VOICE_LEN,
        None => args[4..]
            .iter()
            .find_map(|s| s.strip_prefix("tone:"))
            .map(|n| n.parse().unwrap())
            .unwrap_or(0),
    };
    let digits: Vec<u8> = args[4..]
        .iter()
        .find_map(|s| s.strip_prefix("dtmf:"))
        .map(|d| d.bytes().collect())
        .unwrap_or_default();
    let (mut dtmf_sent, mut rx_dtmf) = (0usize, String::new());
    sock.set_read_timeout(Some(Duration::from_millis(5)))
        .unwrap();
    let start = Instant::now();
    let (mut sent, mut seq) = (0usize, 0u32);
    let (mut rx_voice, mut rx_unkey, mut tone_frames, mut energy, mut samples) =
        (0usize, 0usize, 0usize, 0.0f64, 0usize);
    let mut buf = [0u8; 1024];
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from == peer {
                if let Some(p) = Packet::parse(&buf[..n]) {
                    if p.is_voice() {
                        rx_voice += 1;
                        if let Some(r) = rec.as_mut() {
                            std::io::Write::write_all(r, &p.payload).unwrap();
                        }
                        let (ratio, e) = analyse(&p.payload);
                        energy += e;
                        samples += SAMPLES;
                        if ratio > 0.8 && e / SAMPLES as f64 > 1.0e5 {
                            tone_frames += 1;
                        }
                    } else if p.is_unkey() {
                        rx_unkey += 1;
                    } else if p.kind == Kind::Dtmf {
                        if let Some(&d) = p.payload.first() {
                            rx_dtmf.push(d as char);
                        }
                    }
                }
            }
        }
        if sent <= frames
            && frames > 0
            && start.elapsed() > Duration::from_secs(1)
            // Paced against the start time, so the 20 ms frames do not drift late.
            && start.elapsed() >= Duration::from_millis(1000 + 20 * sent as u64)
        {
            let p = if sent < frames {
                match &play {
                    Some(pcm) => Packet::voice(seq, 0, &pcm[sent * VOICE_LEN..][..VOICE_LEN]),
                    None => Packet::voice(seq, 0, &tone_frame(sent)),
                }
            } else {
                Packet::unkey(seq, 0)
            };
            debug_assert!(sent == frames || p.payload.len() == VOICE_LEN);
            sock.send_to(&p.encode(), peer).unwrap();
            seq += 1;
            sent += 1;
        }
        // Digits after the tone and its unkey (or after 1 s), 250 ms apart.
        let after = 1000 + 20 * (frames as u64 + u64::from(frames > 0)) + 250 * dtmf_sent as u64;
        if dtmf_sent < digits.len() && start.elapsed() >= Duration::from_millis(after) {
            let p = Packet {
                kind: Kind::Dtmf,
                payload: vec![digits[dtmf_sent]],
                ..Packet::unkey(seq, 0)
            };
            sock.send_to(&p.encode(), peer).unwrap();
            seq += 1;
            dtmf_sent += 1;
        }
    }
    let rms = if samples > 0 {
        (energy / samples as f64).sqrt()
    } else {
        0.0
    };
    println!(
        r#"{{"sent":{},"rx_voice":{rx_voice},"rx_unkey":{rx_unkey},"tone_frames":{tone_frames},"rms":{rms:.0},"rx_dtmf":"{rx_dtmf}"}}"#,
        sent.min(frames)
    );
}
