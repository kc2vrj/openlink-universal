//! `gsm_file enc|dec < in > out`: GSM 06.10 over whole files (raw s16le PCM, 33-byte frames),
//! for comparing against other implementations.

use olu_codec::gsm::{Decoder, Encoder, FRAME_BYTES, FRAME_SAMPLES};
use std::io::{Read, Write};

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let mut input = vec![];
    std::io::stdin().read_to_end(&mut input).expect("read stdin");
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    match mode.as_str() {
        "enc" => {
            let mut enc = Encoder::new();
            for chunk in input.chunks_exact(FRAME_SAMPLES * 2) {
                let pcm: Vec<i16> = chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                out.write_all(&enc.encode(&pcm)).unwrap();
            }
        }
        "dec" => {
            let mut dec = Decoder::new();
            for f in input.chunks_exact(FRAME_BYTES) {
                let pcm = dec.decode(f).expect("GSM frame");
                for s in pcm {
                    out.write_all(&s.to_le_bytes()).unwrap();
                }
            }
        }
        _ => {
            eprintln!("usage: gsm_file enc|dec < in > out");
            std::process::exit(2);
        }
    }
}
