//! Control, voice and text packet encoding and parsing. No I/O.

const EMPTY_RR: [u8; 8] = [0xC0, 201, 0, 1, 0, 0, 0, 0];
const PT_SDES: u8 = 202;
const PT_BYE: u8 = 203;

/// Voice packet size: 12-byte RTP header plus 4 GSM frames of 33 bytes.
const VOICE_LEN: usize = 12 + 4 * 33;

/// Finish a compound: pad the last packet to 4 bytes (P bit, pad count in
/// the final byte) and fill in its length field.
fn finish(mut pkt: Vec<u8>) -> Vec<u8> {
    let pad = (4 - pkt.len() % 4) % 4;
    if pad > 0 {
        pkt.extend(std::iter::repeat_n(0u8, pad));
        let last = pkt.len() - 1;
        pkt[last] = pad as u8;
        pkt[EMPTY_RR.len()] |= 0x20;
    }
    let words = ((pkt.len() - EMPTY_RR.len()) / 4 - 1) as u16;
    pkt[EMPTY_RR.len() + 2..EMPTY_RR.len() + 4].copy_from_slice(&words.to_be_bytes());
    pkt
}

fn item(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
    let data = &data[..data.len().min(255)];
    out.push(kind);
    out.push(data.len() as u8);
    out.extend_from_slice(data);
}

/// Connect / heartbeat packet: empty receiver report plus SDES.
pub fn sdes(callsign: &str, name: &str, tool: Option<&str>) -> Vec<u8> {
    let mut p = EMPTY_RR.to_vec();
    p.extend_from_slice(&[0xC1, PT_SDES, 0, 0, 0, 0, 0, 0]);
    item(&mut p, 1, b"CALLSIGN");
    item(&mut p, 2, format!("{callsign} {name}").as_bytes());
    if let Some(t) = tool {
        item(&mut p, 6, t.as_bytes());
    }
    item(&mut p, 8, b"\x01D1");
    p.extend_from_slice(&[0, 0]);
    finish(p)
}

/// Disconnect packet: empty receiver report plus BYE with a reason.
pub fn bye(reason: &str) -> Vec<u8> {
    let mut p = EMPTY_RR.to_vec();
    p.extend_from_slice(&[0xC1, PT_BYE, 0, 0, 0, 0, 0, 0]);
    let r = &reason.as_bytes()[..reason.len().min(255)];
    if !r.is_empty() {
        p.push(r.len() as u8);
        p.extend_from_slice(r);
    }
    finish(p)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    Sdes { callsign: String, name: String },
    Bye,
    Other,
}

/// Walk an RTCP-style compound and report the first SDES or BYE found.
/// Never panics; anything unrecognised is `Other`.
pub fn parse_control(b: &[u8]) -> Control {
    let mut off = 0;
    while off + 4 <= b.len() {
        if !matches!(b[off] >> 6, 1 | 3) {
            return Control::Other;
        }
        let pt = b[off + 1];
        let words = u16::from_be_bytes([b[off + 2], b[off + 3]]) as usize;
        let end = (off + 4 + words * 4).min(b.len());
        let body = &b[off + 4..end];
        match pt {
            PT_BYE => return Control::Bye,
            PT_SDES if b[off] & 0x1F > 0 => {
                if let Some(c) = parse_sdes_body(body) {
                    return c;
                }
            }
            _ => {}
        }
        off += 4 + words * 4;
    }
    Control::Other
}

fn parse_sdes_body(body: &[u8]) -> Option<Control> {
    // 4-byte source id, then items until END or the end of the body.
    let mut i = 4;
    while i + 1 < body.len() {
        let kind = body[i];
        if kind == 0 {
            break;
        }
        let len = body[i + 1] as usize;
        let data = body.get(i + 2..i + 2 + len)?;
        if kind == 2 {
            let text = String::from_utf8_lossy(data);
            let (call, name) = text.split_once(' ').unwrap_or((&text, ""));
            return Some(Control::Sdes {
                callsign: call.to_string(),
                name: name.to_string(),
            });
        }
        i += 2 + len;
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voice {
    pub seq: u16,
    pub ssrc: u32,
    pub frames: [[u8; 33]; 4],
}

pub fn voice(v: &Voice) -> Vec<u8> {
    let mut p = Vec::with_capacity(VOICE_LEN);
    p.push(0xC0);
    p.push(3);
    p.extend_from_slice(&v.seq.to_be_bytes());
    p.extend_from_slice(&(v.seq as u32 * 640).to_be_bytes());
    p.extend_from_slice(&v.ssrc.to_be_bytes());
    for f in &v.frames {
        p.extend_from_slice(f);
    }
    p
}

pub fn parse_voice(b: &[u8]) -> Option<Voice> {
    if b.len() != VOICE_LEN || b[1] & 0x7F != 3 {
        return None;
    }
    let mut frames = [[0u8; 33]; 4];
    for (i, f) in frames.iter_mut().enumerate() {
        f.copy_from_slice(&b[12 + i * 33..12 + (i + 1) * 33]);
    }
    Some(Voice {
        seq: u16::from_be_bytes([b[2], b[3]]),
        ssrc: u32::from_be_bytes([b[8], b[9], b[10], b[11]]),
        frames,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    Info(String),
    Chat { from: String, text: String },
}

const NDATA: &[u8] = b"oNDATA";

/// Info text: `oNDATA\r` + lines joined by `\r` + `\r`.
pub fn info(lines: &[String]) -> Vec<u8> {
    let mut p = NDATA.to_vec();
    p.push(b'\r');
    for l in lines {
        p.extend_from_slice(l.as_bytes());
        p.push(b'\r');
    }
    p
}

pub fn parse_text(b: &[u8]) -> Option<Text> {
    let rest = b.strip_prefix(NDATA)?;
    let s = String::from_utf8_lossy(rest);
    if s.starts_with('\r') {
        return Some(Text::Info(s.trim_matches(['\r', '\n']).to_string()));
    }
    let (from, text) = s.split_once('>')?;
    Some(Text::Chat {
        from: from.to_string(),
        text: text.trim_end_matches(['\r', '\n']).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offset of the SDES/BYE packet header inside the compound.
    const SDES_AT: usize = 8;

    #[test]
    fn sdes_round_trips() {
        let p = sdes("N0CALL-R", "N0CALL", Some("OpenLink"));
        assert_eq!(p.len() % 4, 0);
        assert_eq!(&p[..2], &[0xC0, 201]);
        assert!(matches!(parse_control(&p), Control::Sdes { callsign, name }
            if callsign == "N0CALL-R" && name == "N0CALL"));
    }

    #[test]
    fn sdes_without_tool_round_trips() {
        let p = sdes("W1AW", "Hiram Percy", None);
        assert!(matches!(parse_control(&p), Control::Sdes { callsign, name }
            if callsign == "W1AW" && name == "Hiram Percy"));
    }

    #[test]
    fn sdes_length_field_counts_words() {
        for n in 0..8 {
            let name = "N".repeat(n);
            let p = sdes("W1AW", &name, if n % 2 == 0 { Some("x") } else { None });
            assert_eq!(p.len() % 4, 0);
            assert_eq!(p[SDES_AT + 1], 202);
            let len = u16::from_be_bytes([p[SDES_AT + 2], p[SDES_AT + 3]]) as usize;
            assert_eq!(len, (p.len() - SDES_AT) / 4 - 1);
            let padded = p[SDES_AT] & 0x20 != 0;
            assert_eq!(p[SDES_AT] >> 6, 3);
            if padded {
                let pad = *p.last().unwrap() as usize;
                assert!((1..=3).contains(&pad));
            }
        }
    }

    #[test]
    fn sdes_carries_fixed_items() {
        let p = sdes("W1AW", "Hi", None);
        let has = |needle: &[u8]| p.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"\x01\x08CALLSIGN"));
        assert!(has(b"\x02\x07W1AW Hi"));
        assert!(has(b"\x08\x03\x01D1"));
    }

    #[test]
    fn bye_parses_as_bye() {
        let p = bye("disconnected");
        assert_eq!(p.len() % 4, 0);
        assert_eq!(p[SDES_AT + 1], 203);
        let len = u16::from_be_bytes([p[SDES_AT + 2], p[SDES_AT + 3]]) as usize;
        assert_eq!(len, (p.len() - SDES_AT) / 4 - 1);
        assert!(matches!(parse_control(&p), Control::Bye));
        assert!(matches!(parse_control(&bye("")), Control::Bye));
    }

    #[test]
    fn parse_tolerates_extra_items() {
        // RR + SDES with an unknown item before the name, no tool, no padding.
        let mut p = EMPTY_RR.to_vec();
        p.extend_from_slice(&[0xC1, 202, 0, 0, 0, 0, 0, 0]);
        p.extend_from_slice(&[1, 3, b'A', b'B', b'C', 9, 2, 7, 7, 2, 5, b'X', b' ', b'Y', b'z', b'q', 0, 0]);
        p.extend_from_slice(&[0, 0]);
        let words = ((p.len() - 8) / 4 - 1) as u16;
        p[10..12].copy_from_slice(&words.to_be_bytes());
        assert_eq!(
            parse_control(&p),
            Control::Sdes { callsign: "X".into(), name: "Yzq".into() }
        );
    }

    #[test]
    fn garbage_is_other() {
        for n in 0..64 {
            let _ = parse_control(&vec![0xC0; n]);
            let _ = parse_control(&vec![0xFF; n]);
            let _ = parse_control(&vec![0x00; n]);
        }
        assert!(matches!(parse_control(b"hello"), Control::Other));
        assert!(matches!(parse_control(b""), Control::Other));
        // Truncated SDES with an item claiming more bytes than exist.
        let mut p = sdes("W1AW", "Hi", None);
        for cut in 0..p.len() {
            let _ = parse_control(&p[..cut]);
        }
        p[SDES_AT + 9] = 250;
        let _ = parse_control(&p);
    }

    fn sample() -> Voice {
        let mut frames = [[0u8; 33]; 4];
        for (i, f) in frames.iter_mut().enumerate() {
            for (j, b) in f.iter_mut().enumerate() {
                *b = (i * 33 + j) as u8;
            }
        }
        Voice { seq: 1000, ssrc: 0xDEADBEEF, frames }
    }

    #[test]
    fn voice_round_trips() {
        let v = sample();
        let p = voice(&v);
        assert_eq!(p.len(), 144);
        assert_eq!(p[0], 0xC0);
        assert_eq!(p[1], 3);
        assert_eq!(u32::from_be_bytes([p[4], p[5], p[6], p[7]]), 1000 * 640);
        assert_eq!(parse_voice(&p), Some(v));
    }

    #[test]
    fn voice_rejects_bad_input() {
        let mut p = voice(&sample());
        assert!(parse_voice(&p[..143]).is_none());
        let mut long = p.clone();
        long.push(0);
        assert!(parse_voice(&long).is_none());
        p[1] = 0;
        assert!(parse_voice(&p).is_none());
        assert!(parse_voice(b"").is_none());
    }

    #[test]
    fn voice_timestamp_wraps_without_panic() {
        let mut v = sample();
        v.seq = u16::MAX;
        assert_eq!(parse_voice(&voice(&v)), Some(v));
    }

    #[test]
    fn info_and_chat() {
        assert_eq!(info(&["A".into(), "B".into()]), b"oNDATA\rA\rB\r".to_vec());
        assert!(matches!(parse_text(b"oNDATAW1AW>hi\r\n"),
            Some(Text::Chat { from, text }) if from == "W1AW" && text == "hi"));
    }

    #[test]
    fn info_parses_back() {
        let p = info(&["Welcome".into(), "W1AW".into()]);
        assert_eq!(parse_text(&p), Some(Text::Info("Welcome\rW1AW".into())));
    }

    #[test]
    fn text_rejects_non_text() {
        assert!(parse_text(b"").is_none());
        assert!(parse_text(b"o").is_none());
        assert!(parse_text(b"oNDATA").is_none());
        assert!(parse_text(b"oNDATAnochat").is_none());
        assert!(parse_text(b"hello").is_none());
        assert!(parse_text(&[0xFF, 0xFE, b'o']).is_none());
        for n in 0..32 {
            let _ = parse_text(&vec![0xFF; n]);
        }
    }

    fn as_version_one(mut p: Vec<u8>) -> Vec<u8> {
        let mut off = 0;
        while off + 4 <= p.len() {
            p[off] = (p[off] & 0x3F) | 0x40;
            let words = u16::from_be_bytes([p[off + 2], p[off + 3]]) as usize;
            off += 4 + words * 4;
        }
        p
    }

    #[test]
    fn version_one_sdes_and_bye_parse() {
        let s = as_version_one(sdes("W1AW", "Hi", None));
        assert_eq!(s[0] >> 6, 1);
        assert_eq!(s[SDES_AT] >> 6, 1);
        assert_eq!(s[SDES_AT] & 0x3F, 0x21, "P bit and count kept");
        assert_eq!(
            parse_control(&s),
            Control::Sdes { callsign: "W1AW".into(), name: "Hi".into() }
        );
        let b = as_version_one(bye("x"));
        assert_eq!(b[SDES_AT] >> 6, 1);
        assert_eq!(parse_control(&b), Control::Bye);
    }

    #[test]
    fn sdes_exact_bytes() {
        let mut want: Vec<u8> = vec![0xC0, 0xC9, 0x00, 0x01, 0, 0, 0, 0];
        want.extend_from_slice(&[0xE1, 0xCA, 0x00, 0x08, 0, 0, 0, 0]);
        want.extend_from_slice(&[0x01, 0x08]);
        want.extend_from_slice(b"CALLSIGN");
        want.extend_from_slice(&[0x02, 0x07]);
        want.extend_from_slice(b"W1AW Hi");
        want.extend_from_slice(&[0x08, 0x03, 0x01, b'D', b'1']);
        want.extend_from_slice(&[0x00, 0x00, 0x00, 0x02]);
        assert_eq!(sdes("W1AW", "Hi", None), want);
    }

    #[test]
    fn bye_exact_bytes() {
        let want: Vec<u8> = vec![
            0xC0, 0xC9, 0x00, 0x01, 0, 0, 0, 0, //
            0xE1, 0xCB, 0x00, 0x02, 0, 0, 0, 0, //
            0x01, b'x', 0x00, 0x02,
        ];
        assert_eq!(bye("x"), want);
    }
    /// Captured from the reference node in the interop kit (interop/echolink): its connect
    /// packet (as N0CALL-L, name "Far Side") and its goodbye.
    const FAR_SDES: &[u8] = include_bytes!("../tests/fixtures/far-sdes.bin");
    const FAR_BYE: &[u8] = include_bytes!("../tests/fixtures/far-bye.bin");

    #[test]
    fn captured_sdes_parses() {
        assert_eq!(
            parse_control(FAR_SDES),
            Control::Sdes { callsign: "N0CALL-L".into(), name: "Far Side".into() }
        );
    }

    #[test]
    fn captured_bye_parses() {
        assert_eq!(parse_control(FAR_BYE), Control::Bye);
    }

    #[test]
    fn builders_match_the_captured_packets() {
        // The captured SDES carries a tool string (item 6): build ours with the same one.
        let at = FAR_SDES.windows(2).position(|w| w[0] == 6 && w[1] as usize + 2 <= FAR_SDES.len()).expect("item 6");
        let len = FAR_SDES[at + 1] as usize;
        let tool = std::str::from_utf8(&FAR_SDES[at + 2..at + 2 + len]).unwrap();
        assert_eq!(sdes("N0CALL-L", "Far Side", Some(tool)), FAR_SDES);
        assert_eq!(bye("bye"), FAR_BYE);
    }
}
