//! A USRP endpoint: one remote peer, no link handshake. A received transmission starts with keyed
//! voice and ends with an unkey, or after `rx_timeout` of silence.
//!
//! Received voice may be PCM or µ-law; it is passed on as PCM. Sequence numbers are tracked:
//! gaps are counted as lost, and a packet older than the last one is dropped as a duplicate or
//! straggler. DTMF packets travel as DTMF frames, inside the current transmission or as a
//! transmission of their own. Gain, in dB, applies to audio in each direction.

use crate::packet::{Kind, Packet, SAMPLES, VOICE_LEN};
use crate::{AudioFrame, Event, Output};
use olu_codec::g711;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub remote: SocketAddr,
    /// Talkgroup word in sent packets.
    pub talkgroup: u32,
    pub rx_timeout: Duration,
    /// Gain applied to received audio, in dB.
    pub rx_gain_db: f32,
    /// Gain applied to sent audio, in dB.
    pub tx_gain_db: f32,
}

impl EndpointConfig {
    pub fn new(remote: SocketAddr) -> EndpointConfig {
        EndpointConfig {
            remote,
            talkgroup: 0,
            rx_timeout: Duration::from_millis(500),
            rx_gain_db: 0.0,
            tx_gain_db: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    Receiving,
    Sending,
}

/// Receive counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Stats {
    /// Packets missing from the sequence.
    pub lost: u64,
    /// Packets that came after a later one, and were dropped.
    pub late: u64,
}

pub struct Endpoint {
    cfg: EndpointConfig,
    tx_seq: u32,
    rx: Option<(u32, Instant)>,
    tx_keyed: bool,
    last_tx: Option<Instant>,
    /// The sequence number expected next, once a packet has been seen.
    rx_seq: Option<u32>,
    stats: Stats,
}

/// Scale 16-bit little-endian PCM by `db`, saturating.
fn apply_gain(pcm: &mut [u8], db: f32) {
    if db == 0.0 {
        return;
    }
    let k = 10f32.powf(db / 20.0);
    for s in pcm.chunks_exact_mut(2) {
        let v = i16::from_le_bytes([s[0], s[1]]) as f32 * k;
        let v = v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        s.copy_from_slice(&v.to_le_bytes());
    }
}

impl Endpoint {
    pub fn new(cfg: EndpointConfig) -> Endpoint {
        Endpoint {
            cfg,
            tx_seq: 0,
            rx: None,
            tx_keyed: false,
            last_tx: None,
            rx_seq: None,
            stats: Stats::default(),
        }
    }

    pub fn state(&self) -> State {
        if self.rx.is_some() {
            State::Receiving
        } else if self.tx_keyed {
            State::Sending
        } else {
            State::Idle
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    fn end_rx(&mut self, tg: u32) -> Option<AudioFrame> {
        self.rx.take().map(|(id, _)| AudioFrame {
            stream_id: id,
            last: true,
            dst: tg.to_string(),
            ..Default::default()
        })
    }

    /// Sequence check: false for a packet to drop. Senders restart at 0 when they restart, and
    /// some never count: a jump back to 0, or any packet when it is 0, starts over.
    fn in_sequence(&mut self, seq: u32) -> bool {
        if let Some(want) = self.rx_seq {
            let ahead = seq.wrapping_sub(want);
            if seq != 0 && ahead >= 0x8000_0000 {
                self.stats.late += 1;
                return false;
            }
            if seq != 0 && ahead < 1000 {
                self.stats.lost += u64::from(ahead);
            }
        }
        self.rx_seq = Some(seq.wrapping_add(1));
        true
    }

    fn voice_in(&mut self, mut pcm: Vec<u8>, tg: u32, now: Instant, out: &mut Vec<Output>) {
        apply_gain(&mut pcm, self.cfg.rx_gain_db);
        let id = match self.rx {
            Some((id, _)) => id,
            None => olu_core::new_stream_id(),
        };
        self.rx = Some((id, now));
        out.push(Output::Received(AudioFrame {
            stream_id: id,
            pcm,
            dst: tg.to_string(),
            ..Default::default()
        }));
    }

    /// Point the endpoint at a new remote address (its hostname resolved differently).
    pub fn set_remote(&mut self, addr: SocketAddr) {
        self.cfg.remote = addr;
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if from != self.cfg.remote {
            return out;
        }
        let Some(p) = Packet::parse(data) else {
            return out;
        };
        if !self.in_sequence(p.seq) {
            return out;
        }
        match p.kind {
            Kind::Voice if p.is_voice() => self.voice_in(p.payload, p.talkgroup, now, &mut out),
            Kind::VoiceUlaw if p.keyup && p.payload.len() == SAMPLES => {
                let pcm = g711::ulaw_to_pcm(&p.payload);
                self.voice_in(pcm, p.talkgroup, now, &mut out);
            }
            Kind::Voice | Kind::VoiceUlaw if !p.keyup => {
                if let Some(f) = self.end_rx(p.talkgroup) {
                    out.push(Output::Received(f));
                }
            }
            Kind::Text => {
                let end = p
                    .payload
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(p.payload.len());
                if let Ok(text) = std::str::from_utf8(&p.payload[..end]) {
                    out.push(Output::Event(Event::Text {
                        text: text.to_string(),
                    }));
                }
            }
            Kind::Dtmf => {
                let Some(d) = p.payload.first().map(|&d| d as char) else {
                    return out;
                };
                if !olu_core::is_dtmf(d) {
                    return out;
                }
                out.push(Output::Event(Event::Dtmf { digit: d }));
                let (id, own) = match self.rx {
                    Some((id, _)) => (id, false),
                    None => (olu_core::new_stream_id(), true),
                };
                let f = AudioFrame {
                    stream_id: id,
                    dst: p.talkgroup.to_string(),
                    dtmf: Some(d),
                    ..Default::default()
                };
                out.push(Output::Received(f.clone()));
                if own {
                    out.push(Output::Received(AudioFrame {
                        last: true,
                        dtmf: None,
                        ..f
                    }));
                }
            }
            _ => {}
        }
        out
    }

    /// Send a routed frame: voice keys up, the last frame unkeys, a DTMF frame sends the digit.
    /// Audio that is not 20 ms of PCM is refused rather than padded.
    pub fn send_frame(&mut self, f: &AudioFrame, now: Instant) -> Vec<Output> {
        let p = if let Some(d) = f.dtmf {
            Packet {
                kind: Kind::Dtmf,
                keyup: self.tx_keyed,
                payload: vec![d as u8],
                ..Packet::unkey(self.tx_seq, self.cfg.talkgroup)
            }
        } else if f.last {
            if !self.tx_keyed {
                return vec![];
            }
            self.tx_keyed = false;
            Packet::unkey(self.tx_seq, self.cfg.talkgroup)
        } else {
            if f.pcm.len() != VOICE_LEN {
                return vec![];
            }
            self.tx_keyed = true;
            let mut pcm = f.pcm.clone();
            apply_gain(&mut pcm, self.cfg.tx_gain_db);
            Packet::voice(self.tx_seq, self.cfg.talkgroup, &pcm)
        };
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.last_tx = Some(now);
        vec![Output::Send(self.cfg.remote, p.encode())]
    }

    /// Call every 100 ms or so: ends a silent receive, and unkeys a transmission whose stream
    /// stopped without a last frame.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self
            .rx
            .is_some_and(|(_, t)| now.duration_since(t) > self.cfg.rx_timeout)
        {
            out.push(Output::Event(Event::RxTimeout));
            if let Some(f) = self.end_rx(0) {
                out.push(Output::Received(f));
            }
        }
        if self.tx_keyed
            && self
                .last_tx
                .is_some_and(|t| now.duration_since(t) > self.cfg.rx_timeout)
        {
            self.tx_keyed = false;
            out.push(Output::Send(
                self.cfg.remote,
                Packet::unkey(self.tx_seq, self.cfg.talkgroup).encode(),
            ));
            self.tx_seq = self.tx_seq.wrapping_add(1);
        }
        out
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        if self.tx_keyed {
            self.tx_keyed = false;
            vec![Output::Send(
                self.cfg.remote,
                Packet::unkey(self.tx_seq, self.cfg.talkgroup).encode(),
            )]
        } else {
            vec![]
        }
    }
}
