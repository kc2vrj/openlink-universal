//! IPSC voice to OLU's DMR frames and back.
//!
//! An IPSC voice packet carries one DMR burst's worth of a call: the header (sent three times),
//! a voice burst with three AMBE+2 frames as their 49 parameter bits, or the terminator. Coming
//! in, the frames are put into full DMR bursts with sync, embedded LC and EMB. Going out, each
//! packet starts from the recorded one for its position (see [`template`]) and gets the call's
//! own fields.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use olu_codec::ambe2::{dmr_to_params, params_to_dmr};

use crate::burst::{classify, Burst, CallBuilder, AMBE_BYTES};
use crate::fec::rs129;
use crate::hbp::{Dmrd, FT_VOICE, FT_VOICE_SYNC};
use crate::ipsc::packet::{VoicePkt, BURST_HEAD, BURST_TERM, BURST_TS1, BURST_TS2, CALL_END, CALL_SLOT2, GROUP_VOICE, PVT_VOICE, VOICE_MIN};
use crate::ipsc::template;
use crate::lc::{Lc, HEADER_MASK, TERMINATOR_MASK};

/// Where a voice packet keeps its three frames, and how far apart they start (49 bits and a
/// spare bit each).
const AMBE_AT: usize = 33;
const AMBE_STRIDE: usize = 50;
/// The full LC in header and terminator packets, then its Reed-Solomon parity.
const HEAD_LC_AT: usize = 38;
/// The full LC that burst E carries.
const BURST_E_LC_AT: usize = 56;
/// A call whose packets stop for this long has ended.
const QUIET: Duration = Duration::from_millis(1000);
/// RTP timestamp step per packet: 60 ms at 8 kHz.
const TS_STEP: u32 = 480;

fn bit(b: &[u8], i: usize) -> bool {
    b[i / 8] >> (7 - i % 8) & 1 != 0
}

fn set_bit(b: &mut [u8], i: usize, v: bool) {
    let m = 1 << (7 - i % 8);
    if v {
        b[i / 8] |= m;
    } else {
        b[i / 8] &= !m;
    }
}

/// The three voice frames of a voice packet, in DMR's 72-bit form.
pub fn ambe_from_ipsc(p: &[u8]) -> Option<[[u8; AMBE_BYTES]; 3]> {
    if p.len() < VOICE_MIN {
        return None;
    }
    let mut out = [[0u8; AMBE_BYTES]; 3];
    for (k, f) in out.iter_mut().enumerate() {
        let mut params = [0u8; 7];
        for i in 0..49 {
            set_bit(&mut params, i, bit(&p[AMBE_AT..], k * AMBE_STRIDE + i));
        }
        *f = params_to_dmr(&params);
    }
    Some(out)
}

/// Write three 72-bit frames into a voice packet as their 49 parameter bits.
pub fn put_ambe(p: &mut [u8], frames: &[[u8; AMBE_BYTES]; 3]) {
    for (k, f) in frames.iter().enumerate() {
        let (params, _) = dmr_to_params(f);
        for i in 0..49 {
            set_bit(&mut p[AMBE_AT..], k * AMBE_STRIDE + i, bit(&params, i));
        }
    }
}

/// The Reed-Solomon parity of a header's or terminator's LC, masked as DMR masks it.
pub fn lc_parity(lc: &Lc, terminator: bool) -> [u8; 3] {
    let mask = if terminator { TERMINATOR_MASK } else { HEADER_MASK };
    let p = rs129::parity(&lc.0);
    [p[0] ^ mask[0], p[1] ^ mask[1], p[2] ^ mask[2]]
}

fn lc_of(v: &VoicePkt) -> Lc {
    let flco = if v.kind == PVT_VOICE { 3 } else { 0 };
    Lc::new([flco, 0, 0], v.dst, v.src)
}

struct InCall {
    call_seq: u8,
    builder: CallBuilder,
    last: Instant,
    peer_id: u32,
}

/// IPSC voice coming in, as DMR frames; one call per sending member and slot.
pub struct Inbound {
    cc: u8,
    calls: HashMap<(u32, bool), InCall>,
}

impl Inbound {
    /// `cc`: the colour code put in the bursts made.
    pub fn new(cc: u8) -> Inbound {
        Inbound { cc, calls: HashMap::new() }
    }

    fn tag(d: Dmrd, peer_id: u32) -> Dmrd {
        Dmrd { peer_id, ..d }
    }

    pub fn packet(&mut self, v: &VoicePkt, now: Instant) -> Vec<Dmrd> {
        let key = (v.peer_id, v.slot2);
        let mut out = Vec::new();
        let same = self.calls.get(&key).is_some_and(|c| c.call_seq == v.call_seq);
        let ends = v.burst == BURST_TERM || v.end;
        if !same {
            if let Some(mut old) = self.calls.remove(&key) {
                out.push(Self::tag(old.builder.terminator(), old.peer_id));
            }
            if ends {
                return out;
            }
            let mut builder = CallBuilder::new(lc_of(v), self.cc, v.slot2, rand::random());
            out.push(Self::tag(builder.header(), v.peer_id));
            self.calls.insert(key, InCall { call_seq: v.call_seq, builder, last: now, peer_id: v.peer_id });
        }
        let call = self.calls.get_mut(&key).expect("just made");
        call.last = now;
        if ends {
            let mut c = self.calls.remove(&key).expect("present");
            out.push(Self::tag(c.builder.terminator(), c.peer_id));
            return out;
        }
        if matches!(v.burst, BURST_TS1 | BURST_TS2) {
            if let Some(frames) = ambe_from_ipsc(&v.raw) {
                // Burst A is the one with the short length word; keep the superframe in step.
                if v.raw[31] == template::VOICE_A[31] && call.builder.voice % 6 != 0 {
                    call.builder.voice += 6 - call.builder.voice % 6;
                }
                out.push(Self::tag(call.builder.voice(&frames), v.peer_id));
            }
        }
        out
    }

    /// End calls that have gone quiet.
    pub fn tick(&mut self, now: Instant) -> Vec<Dmrd> {
        let quiet: Vec<_> = self.calls.iter().filter(|(_, c)| now.duration_since(c.last) >= QUIET).map(|(k, _)| *k).collect();
        quiet
            .into_iter()
            .filter_map(|k| self.calls.remove(&k))
            .map(|mut c| {
                let t = c.builder.terminator();
                Self::tag(t, c.peer_id)
            })
            .collect()
    }
}

struct OutCall {
    stream_id: u32,
    lc: Lc,
    call_seq: u8,
    control: [u8; 4],
    rtp_seq: u16,
    ts: u32,
    last: Instant,
}

/// DMR frames going out as IPSC voice packets; one call per slot.
pub struct Outbound {
    local_id: u32,
    next_seq: u8,
    calls: HashMap<bool, OutCall>,
}

impl Outbound {
    pub fn new(local_id: u32) -> Outbound {
        Outbound { local_id, next_seq: rand::random(), calls: HashMap::new() }
    }

    fn start(&mut self, slot2: bool, d: &Dmrd, lc: Lc, now: Instant) -> Vec<Vec<u8>> {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.calls.insert(slot2, OutCall { stream_id: d.stream_id, lc, call_seq: self.next_seq, control: rand::random(), rtp_seq: rand::random(), ts: rand::random(), last: now });
        template::HEADS.iter().map(|t| self.packet(slot2, t, false)).collect()
    }

    /// One packet from a template, with this call's fields.
    fn packet(&mut self, slot2: bool, tpl: &[u8], terminator: bool) -> Vec<u8> {
        let local_id = self.local_id;
        let c = self.calls.get_mut(&slot2).expect("a call");
        let mut p = tpl.to_vec();
        let lc = c.lc;
        p[0] = if lc.flco() == 3 { PVT_VOICE } else { GROUP_VOICE };
        p[1..5].copy_from_slice(&local_id.to_be_bytes());
        p[5] = c.call_seq;
        p[6..9].copy_from_slice(&lc.0[6..9]);
        p[9..12].copy_from_slice(&lc.0[3..6]);
        p[13..17].copy_from_slice(&c.control);
        p[17] = (p[17] & !(CALL_SLOT2 | CALL_END)) | if slot2 { CALL_SLOT2 } else { 0 } | if terminator { CALL_END } else { 0 };
        p[20..22].copy_from_slice(&c.rtp_seq.to_be_bytes());
        p[22..26].copy_from_slice(&c.ts.to_be_bytes());
        c.rtp_seq = c.rtp_seq.wrapping_add(1);
        c.ts = c.ts.wrapping_add(TS_STEP);
        match p[30] {
            BURST_HEAD | BURST_TERM => {
                p[HEAD_LC_AT..HEAD_LC_AT + 9].copy_from_slice(&lc.0);
                p[HEAD_LC_AT + 9..HEAD_LC_AT + 12].copy_from_slice(&lc_parity(&lc, terminator));
            }
            _ => {
                p[30] = if slot2 { BURST_TS2 } else { BURST_TS1 };
                if p.len() >= BURST_E_LC_AT + 9 {
                    p[BURST_E_LC_AT..BURST_E_LC_AT + 9].copy_from_slice(&lc.0);
                }
            }
        }
        p
    }

    /// The packets for one DMR frame: none, the three headers, a voice packet (after the
    /// headers if the call starts here) or the terminator.
    pub fn frame(&mut self, d: &Dmrd, now: Instant) -> Vec<Vec<u8>> {
        let slot2 = d.slot() == olu_core::Slot::Two;
        let current = self.calls.get(&slot2).is_some_and(|c| c.stream_id == d.stream_id);
        let call_lc = || Lc::new([if d.call_type() == olu_core::CallType::Private { 3 } else { 0 }, 0, 0], d.dst, d.src);
        let mut out = Vec::new();
        match classify(d) {
            Burst::Header(lc) => {
                if !current {
                    out.extend(self.end(slot2));
                    out.extend(self.start(slot2, d, lc.unwrap_or_else(call_lc), now));
                }
            }
            Burst::Voice { frames, .. } => {
                if !current {
                    out.extend(self.end(slot2));
                    out.extend(self.start(slot2, d, call_lc(), now));
                }
                let n = match d.frame_type() {
                    FT_VOICE_SYNC => 0,
                    FT_VOICE => usize::from(d.dtype_vseq()).min(5),
                    _ => return out,
                };
                let mut p = self.packet(slot2, template::VOICE[n], false);
                put_ambe(&mut p, &frames);
                out.push(p);
            }
            Burst::Terminator if current => out.extend(self.end(slot2)),
            Burst::Terminator | Burst::Other => return out,
        }
        if let Some(c) = self.calls.get_mut(&slot2) {
            c.last = now;
        }
        out
    }

    fn end(&mut self, slot2: bool) -> Vec<Vec<u8>> {
        if !self.calls.contains_key(&slot2) {
            return vec![];
        }
        let p = self.packet(slot2, template::TERM, true);
        self.calls.remove(&slot2);
        vec![p]
    }

    /// End calls whose frames stopped without a terminator.
    pub fn tick(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let quiet: Vec<bool> = self.calls.iter().filter(|(_, c)| now.duration_since(c.last) >= QUIET).map(|(k, _)| *k).collect();
        quiet.into_iter().flat_map(|s| self.end(s)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::burst::{classify, Burst, CallBuilder};
    use crate::ipsc::packet::{parse, Ctrl, VoicePkt};
    use crate::ipsc::template;
    use crate::lc::Lc;
    use std::time::{Duration, Instant};

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn voice(p: &[u8]) -> VoicePkt {
        match parse(p) {
            Some(Ctrl::Voice(v)) => v,
            other => panic!("not voice: {other:?}"),
        }
    }

    /// The recording: headers, two superframes, terminator.
    fn recorded_call() -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = template::HEADS.iter().map(|h| h.to_vec()).collect();
        v.extend(template::VOICE.iter().map(|b| b.to_vec()));
        v.extend(SECOND_SUPERFRAME.iter().map(|s| hex(s)));
        v.push(template::TERM.to_vec());
        v
    }

    const SECOND_SUPERFRAME: [&str; 6] = [
        "800004bffd082f7cca00000202000030ac20805d3b0a3beb4dc0000000008a1440a81d6b1e4b352a098b48e0cdaa81f06c66bfb0",
        "800004bffd082f7cca00000202000030ac20805d3b0b3beb4fa0000000008a1906a81a6b524beeaa091c2b68c68a81724184b9680505060612",
        "800004bffd082f7cca00000202000030ac20805d3b0c3beb5180000000008a1906e818f1d60f503a04a490f3df2e819adb04fb780905060516",
        "800004bffd082f7cca00000202000030ac20805d3b0d3beb5360000000008a1906c81670462912b205d6d412e92a81cf8bb890e80f05060f16",
        "800004bffd082f7cca00000202000030ac20805d3b0e3beb5540000000008a2216a8124004c958aa052dfa82584981b209c4d0b0000a0a0c0000000000022f7cca14",
        "800004bffd082f7cca00000202000030ac20805d3b0f3beb5720000000008a19069814fa10ea6e220bc058e098488177610087600000000010",
    ];

    #[test]
    fn silence_frame_converts_to_dmr_silence() {
        // Burst A's first frame is the AMBE+2 silence frame; in DMR's 72-bit form it is the
        // silence frame DMR repeaters and hotspots send.
        let frames = ambe_from_ipsc(template::VOICE_A).unwrap();
        assert_eq!(frames[0], [0xB9, 0xE8, 0x81, 0x52, 0x61, 0x73, 0x00, 0x2A, 0x6B]);
    }

    #[test]
    fn voice_frames_round_trip() {
        for b in template::VOICE.iter().chain(&[template::VOICE_A]) {
            let frames = ambe_from_ipsc(b).unwrap();
            let mut out = b.to_vec();
            put_ambe(&mut out, &frames);
            assert_eq!(out, b.to_vec());
        }
        assert_eq!(ambe_from_ipsc(&template::VOICE_A[..51]), None);
    }

    #[test]
    fn recorded_call_becomes_a_dmr_call() {
        let t0 = Instant::now();
        let mut inb = Inbound::new(1);
        let mut out = Vec::new();
        for (i, p) in recorded_call().iter().enumerate() {
            out.extend(inb.packet(&voice(p), t0 + Duration::from_millis(60 * i as u64)));
        }
        assert_eq!(out.len(), 1 + 12 + 1, "one header, twelve voice bursts, a terminator");
        let lc = match classify(&out[0]) {
            Burst::Header(Some(lc)) => lc,
            other => panic!("first is not a header: {other:?}"),
        };
        assert_eq!((lc.flco(), lc.dst(), lc.src()), (0, 2, 0x2f7cca));
        assert!(matches!(classify(&out[13]), Burst::Terminator));
        let sid = out[0].stream_id;
        for (i, d) in out.iter().enumerate() {
            assert_eq!((d.src, d.dst, d.peer_id, d.stream_id), (0x2f7cca, 2, 0x0004_bffd, sid));
            assert_eq!(d.slot(), olu_core::Slot::Two);
            if (1..13).contains(&i) {
                assert!(matches!(classify(d), Burst::Voice { encrypted: false, .. }));
                assert_eq!(d.dtype_vseq() & 0x0f, if (i - 1) % 6 == 0 { 0 } else { ((i - 1) % 6) as u8 }, "burst {i} position");
            }
        }
        // The embedded LC that DMR equipment reads in bursts B-E is the call's.
        let frags: Vec<[bool; 32]> = (2..6).map(|i| crate::fec::emb::extract(&out[i].payload)).collect();
        assert_eq!(crate::fec::emb::decode(&[frags[0], frags[1], frags[2], frags[3]]).map(Lc), Some(lc));
        assert!(inb.tick(t0 + Duration::from_secs(60)).is_empty(), "nothing left open");
    }

    #[test]
    fn late_entry_starts_call() {
        let t0 = Instant::now();
        let mut inb = Inbound::new(1);
        let out = inb.packet(&voice(template::VOICE_C), t0);
        assert_eq!(out.len(), 2);
        assert!(matches!(classify(&out[0]), Burst::Header(Some(_))));
        assert!(matches!(classify(&out[1]), Burst::Voice { .. }));
        // Silence for longer than a stream may pause ends it.
        let end = inb.tick(t0 + Duration::from_secs(2));
        assert_eq!(end.len(), 1);
        assert!(matches!(classify(&end[0]), Burst::Terminator));
    }

    #[test]
    fn two_slots_two_streams() {
        let t0 = Instant::now();
        let mut inb = Inbound::new(1);
        let mut ts1 = template::VOICE_A.to_vec();
        ts1[17] &= !0x20;
        ts1[30] = 0x0A;
        ts1[1..5].copy_from_slice(&7u32.to_be_bytes());
        let a = inb.packet(&voice(template::VOICE_A), t0);
        let b = inb.packet(&voice(&ts1), t0);
        assert_eq!((a[0].slot(), b[0].slot()), (olu_core::Slot::Two, olu_core::Slot::One));
        assert_ne!(a[0].stream_id, b[0].stream_id);
        assert_eq!(b[1].peer_id, 7);
    }

    #[test]
    fn a_new_call_sequence_is_a_new_stream() {
        let t0 = Instant::now();
        let mut inb = Inbound::new(1);
        let a = inb.packet(&voice(template::VOICE_A), t0);
        let mut next = template::VOICE_B.to_vec();
        next[5] = 9;
        let b = inb.packet(&voice(&next), t0);
        assert!(matches!(classify(&b[0]), Burst::Terminator), "the old call ends");
        assert!(matches!(classify(&b[1]), Burst::Header(_)));
        assert_ne!(a[0].stream_id, b[1].stream_id);
    }

    #[test]
    fn header_checksum_is_the_dmr_one() {
        let lc = Lc(template::HEAD_1[38..47].try_into().unwrap());
        assert_eq!(&template::HEAD_1[47..50], &lc_parity(&lc, false));
        assert_eq!(&template::TERM[47..50], &lc_parity(&lc, true));
    }

    /// A DMR call goes out as the recording, apart from what differs between calls.
    #[test]
    fn outgoing_call_matches_the_recording() {
        let t0 = Instant::now();
        let mut inb = Inbound::new(1);
        let mut dmr = Vec::new();
        let rec = recorded_call();
        for p in &rec {
            dmr.extend(inb.packet(&voice(p), t0));
        }
        let mut outb = Outbound::new(0x0004_bffd);
        let mut sent = Vec::new();
        for d in &dmr {
            sent.extend(outb.frame(d, t0));
        }
        assert_eq!(sent.len(), rec.len());
        for (i, (ours, theirs)) in sent.iter().zip(&rec).enumerate() {
            assert_eq!(ours.len(), theirs.len(), "packet {i} length");
            let mut a = ours.clone();
            let mut b = theirs.clone();
            for p in [&mut a, &mut b] {
                p[5] = 0; // call sequence
                p[13..17].fill(0); // call control
                p[20..26].fill(0); // RTP sequence and timestamp
            }
            assert_eq!(a, b, "packet {i}");
        }
        // RTP sequence and timestamp advance by one packet, 60 ms at 8 kHz, as recorded.
        for w in sent.windows(2) {
            let seq = |p: &Vec<u8>| u16::from_be_bytes([p[20], p[21]]);
            let ts = |p: &Vec<u8>| u32::from_be_bytes([p[22], p[23], p[24], p[25]]);
            assert_eq!(seq(&w[1]), seq(&w[0]).wrapping_add(1));
            assert_eq!(ts(&w[1]), ts(&w[0]).wrapping_add(480));
        }
        assert!(sent.iter().all(|p| p[5] == sent[0][5]), "one call sequence for the call");
    }

    #[test]
    fn outgoing_ids_slot_and_private_calls() {
        let t0 = Instant::now();
        let lc = Lc([3, 0, 0, 0, 0x01, 0x02, 0x12, 0x34, 0x56]); // private call to 258 from 0x123456
        let mut cb = CallBuilder::new(lc, 1, false, 77);
        let mut outb = Outbound::new(312_999);
        let mut sent = outb.frame(&cb.header(), t0);
        sent.extend(outb.frame(&cb.voice(&[[0; 9]; 3]), t0));
        assert_eq!(sent.len(), 4);
        for p in &sent {
            let v = voice(p);
            assert_eq!((v.kind, v.peer_id, v.src, v.dst, v.slot2), (crate::ipsc::packet::PVT_VOICE, 312_999, 0x123456, 258, false));
        }
        assert_eq!(sent[0][38], 3, "the LC's FLCO says private");
        assert_eq!(sent[3][30], 0x0A, "slot 1 voice burst");
        // A stream that stops without a terminator is ended.
        let end = outb.tick(t0 + Duration::from_secs(2));
        assert_eq!(end.len(), 1);
        assert!(voice(&end[0]).end);
        // Frames DMR uses for data are not sent.
        let mut data = cb.header();
        data.bits = (data.bits & 0xF0) | 0x06;
        assert!(outb.frame(&data, t0).is_empty());
    }
}
