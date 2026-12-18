//! Measures what each vocoder path does to real speech: level change, peaks and clipping, and
//! how well the speech envelope survives. Needs OLU_TCD_LIB and OLU_SPEECH (raw 16-bit mono
//! speech at OLU_SPEECH_RATE, default 22050). Run with --ignored --nocapture.

use olu_codec::{Profile, Registry};
use std::sync::Arc;

fn registry() -> Registry {
    let mut r = Registry::new();
    r.add(Arc::new(olu_codec::Builtin));
    if let Ok(c) = olu_codec::codec2::Codec2::load(None) {
        r.add(Arc::new(c));
    }
    r.add(Arc::new(olu_codec::tcd::Tcd::load(&std::env::var("OLU_TCD_LIB").expect("OLU_TCD_LIB")).unwrap()));
    r
}

fn rms_db(x: &[i16]) -> f64 {
    let p = x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    10.0 * (p.max(1e-9) / (32768.0f64 * 32768.0)).log10()
}

/// Energy per 20 ms.
fn envelope(x: &[i16]) -> Vec<f64> {
    x.chunks(160).map(|c| (c.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / 160.0).sqrt()).collect()
}

fn corr(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let (ma, mb) = (a.iter().sum::<f64>() / n as f64, b.iter().sum::<f64>() / n as f64);
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for i in 0..n {
        sab += (a[i] - ma) * (b[i] - mb);
        saa += (a[i] - ma).powi(2);
        sbb += (b[i] - mb).powi(2);
    }
    sab / (saa * sbb).sqrt().max(1e-9)
}

/// Best envelope correlation over delays of 0-10 frames (vocoders delay a little).
fn best_corr(input: &[i16], out: &[i16]) -> (f64, usize) {
    let (ei, eo) = (envelope(input), envelope(out));
    (0..10).map(|d| (corr(&ei, &eo[d.min(eo.len())..]), d)).fold((f64::MIN, 0), |a, b| if b.0 > a.0 { b } else { a })
}

fn through(reg: &Registry, chain: &[Profile], pcm: &[i16]) -> Vec<i16> {
    let mut x = pcm.to_vec();
    for p in chain {
        let (mut e, _) = reg.encoder(*p).unwrap();
        let (mut d, _) = reg.decoder(*p).unwrap();
        let n = p.samples();
        let mut y = Vec::with_capacity(x.len());
        for c in x.chunks_exact(n) {
            let f = e.encode(c).unwrap();
            y.extend(d.decode(&f).unwrap());
        }
        x = y;
    }
    x
}

#[test]
#[ignore]
fn vocoder_levels() {
    let rate: u32 = std::env::var("OLU_SPEECH_RATE").ok().and_then(|v| v.parse().ok()).unwrap_or(22050);
    let raw = std::fs::read(std::env::var("OLU_SPEECH").expect("OLU_SPEECH")).unwrap();
    let speech: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let speech = olud::weather::resample(&speech, rate);
    let reg = registry();
    let paths: Vec<(&str, Vec<Profile>)> = vec![
        ("DMR/NXDN/YSF  AMBE+2", vec![Profile::Ambe2]),
        ("D-STAR  AMBE", vec![Profile::AmbeDstar]),
        ("P25/YSF-VW  IMBE", vec![Profile::Imbe]),
        ("M17  Codec2 3200", vec![Profile::Codec2_3200]),
        ("analog  u-law", vec![Profile::Ulaw]),
        ("DMR -> D-STAR", vec![Profile::Ambe2, Profile::AmbeDstar]),
        ("D-STAR -> DMR", vec![Profile::AmbeDstar, Profile::Ambe2]),
        ("DMR -> P25", vec![Profile::Ambe2, Profile::Imbe]),
        ("DMR -> M17", vec![Profile::Ambe2, Profile::Codec2_3200]),
    ];
    println!("{:<22} {:>7} {:>7} {:>7} {:>7} {:>6} {:>5}", "path", "in dB", "out dB", "gain", "peak", "clips", "corr");
    for level in [-32.0, -22.0, -12.0] {
        let g = 10f64.powf((level - rms_db(&speech)) / 20.0);
        let input: Vec<i16> = speech.iter().map(|v| (f64::from(*v) * g).round().clamp(-32768.0, 32767.0) as i16).collect();
        for (name, chain) in &paths {
            if !chain.iter().all(|p| reg.can_encode(*p)) {
                continue;
            }
            let out = through(&reg, chain, &input);
            let peak = out.iter().map(|v| i32::from(*v).abs()).max().unwrap_or(0);
            let clips = out.iter().filter(|v| v.unsigned_abs() >= 32000).count();
            let (c, _) = best_corr(&input, &out);
            println!("{:<22} {:>7.1} {:>7.1} {:>+7.1} {:>7} {:>6} {:>5.3}", name, rms_db(&input), rms_db(&out), rms_db(&out) - rms_db(&input), peak, clips, c);
        }
        println!();
    }
}

/// As a cross bridge does it: decode, level, encode the next vocoder, decode.
fn tandem(reg: &Registry, a: Profile, b: Profile, pcm: &[i16], target: Option<f64>) -> Vec<i16> {
    let mut x = through(reg, &[a], pcm);
    if let Some(t) = target {
        olud::level::Leveler::new(t).process(&mut x);
    }
    through(reg, &[b], &x)
}

#[test]
#[ignore]
fn leveling_between_vocoders() {
    let rate: u32 = std::env::var("OLU_SPEECH_RATE").ok().and_then(|v| v.parse().ok()).unwrap_or(22050);
    let raw = std::fs::read(std::env::var("OLU_SPEECH").expect("OLU_SPEECH")).unwrap();
    let speech: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let speech = olud::weather::resample(&speech, rate);
    let reg = registry();
    let pairs = [("DMR -> D-STAR", Profile::Ambe2, Profile::AmbeDstar), ("D-STAR -> DMR", Profile::AmbeDstar, Profile::Ambe2), ("DMR -> P25", Profile::Ambe2, Profile::Imbe), ("DMR -> M17", Profile::Ambe2, Profile::Codec2_3200)];
    println!("{:<15} {:>6} {:>10} {:>8} {:>6} {:>6}", "path", "in dB", "target", "out dB", "clips", "corr");
    for level in [-38.0, -30.0, -22.0, -14.0, -8.0] {
        let g = 10f64.powf((level - rms_db(&speech)) / 20.0);
        let input: Vec<i16> = speech.iter().map(|v| (f64::from(*v) * g).round().clamp(-32768.0, 32767.0) as i16).collect();
        for (name, a, b) in pairs {
            for t in [None, Some(-22.0), Some(-18.0), Some(-14.0)] {
                let out = tandem(&reg, a, b, &input, t);
                let clips = out.iter().filter(|v| v.unsigned_abs() >= 32000).count();
                println!("{:<15} {:>6.0} {:>10} {:>8.1} {:>6} {:>6.3}", name, level, t.map_or("off".to_string(), |t| format!("{t}")), rms_db(&out), clips, best_corr(&input, &out).0);
            }
        }
        println!();
    }
}

/// Writes tandem outputs (with and without leveling) as WAV files to OLU_DUMP_DIR, for a speech
/// recogniser to score.
#[test]
#[ignore]
fn dump_tandems_for_listening() {
    let rate: u32 = std::env::var("OLU_SPEECH_RATE").ok().and_then(|v| v.parse().ok()).unwrap_or(22050);
    let raw = std::fs::read(std::env::var("OLU_SPEECH").expect("OLU_SPEECH")).unwrap();
    let dir = std::path::PathBuf::from(std::env::var("OLU_DUMP_DIR").expect("OLU_DUMP_DIR"));
    let speech: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let speech = olud::weather::resample(&speech, rate);
    let reg = registry();
    let wav = |p: &std::path::Path, x: &[i16]| {
        let mut b = Vec::new();
        let n = (x.len() * 2) as u32;
        b.extend(b"RIFF");
        b.extend((36 + n).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend([16, 0, 0, 0, 1, 0, 1, 0]);
        b.extend(8000u32.to_le_bytes());
        b.extend(16000u32.to_le_bytes());
        b.extend([2, 0, 16, 0]);
        b.extend(b"data");
        b.extend(n.to_le_bytes());
        for v in x {
            b.extend(v.to_le_bytes());
        }
        std::fs::write(p, b).unwrap();
    };
    for level in [-40.0, -22.0, -8.0] {
        let g = 10f64.powf((level - rms_db(&speech)) / 20.0);
        let input: Vec<i16> = speech.iter().map(|v| (f64::from(*v) * g).round().clamp(-32768.0, 32767.0) as i16).collect();
        for (name, a, b) in [("dmr-dstar", Profile::Ambe2, Profile::AmbeDstar), ("dstar-dmr", Profile::AmbeDstar, Profile::Ambe2)] {
            for (tag, t) in [("off", None), ("agc", Some(-18.0))] {
                let out = tandem(&reg, a, b, &input, t);
                wav(&dir.join(format!("{name}_{}_{tag}.wav", -level as i32)), &out);
            }
        }
    }
}
