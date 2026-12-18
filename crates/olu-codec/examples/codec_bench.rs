//! `codec_bench SPEECH.pcm OUTDIR [LIBRARY]`: time every profile the providers can both encode
//! and decode over a speech file (raw s16le 8 kHz), and run the speech through single codecs and
//! through tandems (decode to PCM, encode for the next codec) so the audio can be scored against
//! what went in. Writes OUTDIR/NAME.pcm per run and prints one JSON line per run:
//!   {"run", "provider", "frames", "enc_us_median", "enc_us_p99", "dec_us_median", "dec_us_p99", "rt_channels"}
//! Times are per 20 ms of audio; for a tandem, the sum over its codecs (a stream pays every
//! stage). rt_channels: how many streams one core could encode and decode in real time (20 ms
//! divided by the median encode + decode time). LIBRARY is the Codec2 library;
//! OLU_TCD_LIB names a libolu_tcd.so.

use olu_codec::codec2::Codec2;
use olu_codec::{Builtin, Profile, Registry};
use std::sync::Arc;
use std::time::Instant;

fn percentile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// One pass of `pcm` through `p`: the decoded audio, and the time of each encode and decode
/// call in microseconds.
fn pass(reg: &Registry, p: Profile, pcm: &[i16]) -> (Vec<i16>, Vec<f64>, Vec<f64>, String) {
    let (mut e, who) = reg.encoder(p).expect("encoder");
    let (mut d, _) = reg.decoder(p).expect("decoder");
    let (mut out, mut te, mut td) = (vec![], vec![], vec![]);
    for chunk in pcm.chunks_exact(p.samples()) {
        let t = Instant::now();
        let f = e.encode(chunk).expect("encode");
        te.push(t.elapsed().as_secs_f64() * 1e6);
        let t = Instant::now();
        out.extend(d.decode(&f).expect("decode"));
        td.push(t.elapsed().as_secs_f64() * 1e6);
    }
    (out, te, td, who)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(src), Some(dir)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: codec_bench SPEECH.pcm OUTDIR [LIBRARY]");
        std::process::exit(2);
    };
    let mut reg = Registry::new();
    reg.add(Arc::new(Builtin));
    if let Ok(c) = Codec2::load(args.get(3).map(String::as_str)) {
        reg.add(Arc::new(c));
    }
    if let Ok(p) = std::env::var("OLU_TCD_LIB") {
        reg.add(Arc::new(olu_codec::tcd::Tcd::load(&p).expect("tcd")));
    }
    let raw = std::fs::read(src).expect("read speech");
    let pcm: Vec<i16> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let usable: Vec<Profile> = Profile::ALL.into_iter().filter(|&p| reg.can_encode(p) && reg.can_decode(p)).collect();
    let mut runs: Vec<Vec<Profile>> = usable.iter().map(|&p| vec![p]).collect();
    // Tandems between the voice codecs of the modes: every ordered pair, and one chain of three.
    let voice: Vec<Profile> = [Profile::Ambe2, Profile::AmbeDstar, Profile::Imbe, Profile::Codec2_3200].into_iter().filter(|p| usable.contains(p)).collect();
    for &a in &voice {
        for &b in &voice {
            if a != b {
                runs.push(vec![a, b]);
            }
        }
    }
    if voice.len() >= 3 {
        runs.push(voice[..3].to_vec());
    }
    // The same codec twice: what a decode and re-encode costs even without a change of codec.
    for &a in &voice {
        runs.push(vec![a, a]);
    }
    std::fs::create_dir_all(dir).expect("outdir");
    for run in runs {
        let name = run.iter().map(|p| p.name()).collect::<Vec<_>>().join("+");
        let (mut audio, mut who, mut frames) = (pcm.clone(), vec![], 0);
        let (mut em, mut ep, mut dm, mut dp) = (0.0, 0.0, 0.0, 0.0);
        for &p in &run {
            let (a, mut e, mut d, w) = pass(&reg, p, &audio);
            audio = a;
            // Per 20 ms of audio.
            let per = 160.0 / p.samples() as f64;
            frames = e.len();
            em += percentile(&mut e, 0.5) * per;
            ep += percentile(&mut e, 0.99) * per;
            dm += percentile(&mut d, 0.5) * per;
            dp += percentile(&mut d, 0.99) * per;
            who.push(w);
        }
        let bytes: Vec<u8> = audio.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(format!("{dir}/{name}.pcm"), bytes).expect("write");
        println!(
            "{}",
            serde_json::json!({
                "run": name,
                "provider": who.join("+"),
                "frames": frames,
                "enc_us_median": (em * 10.0).round() / 10.0,
                "enc_us_p99": (ep * 10.0).round() / 10.0,
                "dec_us_median": (dm * 10.0).round() / 10.0,
                "dec_us_p99": (dp * 10.0).round() / 10.0,
                "rt_channels": if em + dm > 0.0 { (20_000.0 / (em + dm)).floor() } else { 0.0 },
            })
        );
    }
}
