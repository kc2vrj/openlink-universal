//! `codec_file enc|dec PROFILE [LIBRARY] < in > out`: run one codec profile over a whole file
//! (raw s16le 8 kHz PCM, frames back to back), through the providers OLU would use. For
//! comparing against other implementations. LIBRARY is the Codec2 library to load; OLU_TCD_LIB
//! names a libolu_tcd.so to load too.

use olu_codec::codec2::Codec2;
use olu_codec::{Builtin, Profile, Registry};
use std::io::{Read, Write};
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let profile = args.get(2).and_then(|n| Profile::ALL.into_iter().find(|p| p.name() == n));
    let (Some(mode), Some(profile)) = (args.get(1), profile) else {
        let names: Vec<&str> = Profile::ALL.iter().map(|p| p.name()).collect();
        eprintln!("usage: codec_file enc|dec PROFILE [LIBRARY] < in > out   (PROFILE: {})", names.join(", "));
        std::process::exit(2);
    };
    let mut reg = Registry::new();
    reg.add(Arc::new(Builtin));
    match Codec2::load(args.get(3).map(String::as_str)) {
        Ok(c) => {
            eprintln!("codec2: {}", c.path());
            reg.add(Arc::new(c));
        }
        Err(e) => eprintln!("{e}"),
    }
    if let Ok(p) = std::env::var("OLU_TCD_LIB") {
        match olu_codec::tcd::Tcd::load(&p) {
            Ok(t) => reg.add(Arc::new(t)),
            Err(e) => eprintln!("{e}"),
        }
    }
    let mut input = vec![];
    std::io::stdin().read_to_end(&mut input).expect("read stdin");
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    match mode.as_str() {
        "enc" => {
            let (mut e, who) = reg.encoder(profile).unwrap_or_else(|e| panic!("{e}"));
            eprintln!("encoding {} with {who}", profile.name());
            for chunk in input.chunks_exact(profile.samples() * 2) {
                let pcm: Vec<i16> = chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                out.write_all(&e.encode(&pcm).expect("encode")).unwrap();
            }
        }
        "dec" => {
            let (mut d, who) = reg.decoder(profile).unwrap_or_else(|e| panic!("{e}"));
            eprintln!("decoding {} with {who}", profile.name());
            for f in input.chunks_exact(profile.frame_bytes()) {
                for s in d.decode(f).expect("decode") {
                    out.write_all(&s.to_le_bytes()).unwrap();
                }
            }
        }
        _ => {
            eprintln!("enc or dec");
            std::process::exit(2);
        }
    }
}
