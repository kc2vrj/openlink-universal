//! Compare a DVSI device with tcd, frame by frame.
//!
//!   dvsi_check SPEECH.pcm LIBOLU_TCD.so DEVICE [DEVICE...]
//!
//! DEVICE is `serial:PATH[:BAUD]` or `udp:HOST:PORT`, with `@3` appended for an AMBE-3003 (its
//! three channels are then driven at once, one profile each). For each profile the speech is
//! encoded by the device and by tcd, and tcd's frames decoded by both; one JSON line per run says
//! how many frames and samples are equal, and the request/reply times. Against the emulator in
//! interop/dvsi (which vocodes with tcd) everything must be equal: that checks the driver's packets,
//! framing and channel routing, not a chip. `DVSI_PACE_MS=20` paces the frames like a live stream.

use olu_codec::dvsi::{DeviceConfig, Dvsi, Link};
use olu_codec::tcd::Tcd;
use olu_codec::{Profile, Provider};
use std::time::Instant;

const PROFILES: [Profile; 3] = [Profile::AmbeDstar, Profile::Ambe2, Profile::Ambe2Dmr];

fn device(spec: &str) -> Dvsi {
    let (spec, channels) = match spec.strip_suffix("@3") {
        Some(s) => (s, 3),
        None => (spec, 1),
    };
    let link = if let Some(rest) = spec.strip_prefix("serial:") {
        let (path, baud) = match rest.rsplit_once(':') {
            Some((p, b)) if b.parse::<u32>().is_ok() => (p, b.parse().unwrap()),
            _ => (rest, 460800),
        };
        Link::Serial { path: path.into(), baud, rts_cts: true }
    } else if let Some(hp) = spec.strip_prefix("udp:") {
        Link::Server(hp.into())
    } else {
        panic!("device {spec}: serial:PATH[:BAUD] or udp:HOST:PORT");
    };
    let mut c = DeviceConfig::new(spec, link);
    c.channels = channels;
    Dvsi::new(c)
}

fn pct(v: &mut [u64], q: f64) -> u64 {
    v.sort_unstable();
    v[((v.len() - 1) as f64 * q) as usize]
}

/// tcd's frames for the speech, and its decoding of them.
fn reference(tcd: &Tcd, p: Profile, pcm: &[i16]) -> (Vec<Vec<u8>>, Vec<Vec<i16>>) {
    let (mut te, mut td) = (tcd.encoder(p).unwrap(), tcd.decoder(p).unwrap());
    let f: Vec<Vec<u8>> = pcm.chunks_exact(160).map(|c| te.encode(c).unwrap()).collect();
    let d = f.iter().map(|x| td.decode(x).unwrap()).collect();
    (f, d)
}

/// One profile through the device, compared with tcd's reference.
fn run(dev: &Dvsi, p: Profile, pcm: &[i16], r: &(Vec<Vec<u8>>, Vec<Vec<i16>>)) -> serde_json::Value {
    let (mut de, mut dd) = (dev.encoder(p).unwrap(), dev.decoder(p).unwrap());
    let (mut same_frames, mut samples, mut same_samples, mut errors) = (0, 0, 0, 0);
    let mut times = vec![];
    // DVSI_PACE_MS: one frame each way per that many milliseconds, as a live stream would.
    let pace = std::env::var("DVSI_PACE_MS").ok().and_then(|v| v.parse::<u64>().ok()).map(std::time::Duration::from_millis);
    let start = Instant::now();
    for (i, chunk) in pcm.chunks_exact(160).enumerate() {
        if let Some(p) = pace {
            if let Some(w) = (start + p * i as u32).checked_duration_since(Instant::now()) {
                std::thread::sleep(w);
            }
        }
        let t0 = Instant::now();
        let d = de.encode(chunk);
        times.push(t0.elapsed().as_micros() as u64);
        match d {
            Ok(d) => same_frames += usize::from(d == r.0[i]),
            Err(e) => {
                errors += 1;
                eprintln!("{} encode: {e}", p.name());
            }
        }
        let t0 = Instant::now();
        let dp = dd.decode(&r.0[i]);
        times.push(t0.elapsed().as_micros() as u64);
        match dp {
            Ok(dp) => {
                samples += dp.len();
                same_samples += r.1[i].iter().zip(&dp).filter(|(a, b)| a == b).count();
            }
            Err(e) => {
                errors += 1;
                eprintln!("{} decode: {e}", p.name());
            }
        }
    }
    serde_json::json!({
        "profile": p.name(), "frames": r.0.len(), "frames_equal": same_frames,
        "samples": samples, "samples_equal": same_samples, "errors": errors,
        "us_median": pct(&mut times, 0.5), "us_p99": pct(&mut times, 0.99), "us_max": pct(&mut times, 1.0),
    })
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: dvsi_check SPEECH.pcm LIBOLU_TCD.so DEVICE [DEVICE...]");
        std::process::exit(2);
    }
    let raw = std::fs::read(&a[1]).expect("speech");
    let pcm: Vec<i16> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let tcd = Tcd::load(&a[2]).expect("tcd library");
    let refs: Vec<_> = PROFILES.iter().map(|&p| reference(&tcd, p, &pcm)).collect();
    for spec in &a[3..] {
        let dev = device(spec);
        let st = dev.probe().unwrap_or_else(|e| panic!("{spec}: {e}"));
        println!("{}", serde_json::json!({"device": spec, "product": st.product, "version": st.version}));
        // One profile at a time, then (AMBE-3003) all three at once on their own channels.
        for (k, p) in PROFILES.into_iter().enumerate() {
            let mut r = run(&dev, p, &pcm, &refs[k]);
            r["device"] = spec.as_str().into();
            r["mode"] = "alone".into();
            println!("{r}");
        }
        if spec.ends_with("@3") {
            std::thread::scope(|s| {
                let hs: Vec<_> = PROFILES.iter().enumerate().map(|(k, &p)| {
                    let (dev, pcm, r) = (&dev, &pcm, &refs[k]);
                    s.spawn(move || run(dev, p, pcm, r))
                }).collect();
                for h in hs {
                    let mut r = h.join().unwrap();
                    r["device"] = spec.as_str().into();
                    r["mode"] = "concurrent".into();
                    println!("{r}");
                }
            });
        }
        let st = dev.status();
        println!("{}", serde_json::json!({"device": spec, "frames": st.frames, "errors": st.errors, "max_us": st.max_us}));
    }
}
