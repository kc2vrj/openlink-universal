//! The built-in DMR echo ("parrot"): each transmission bridged to it is recorded and, a moment
//! after it ends, played back to the same talkgroup at the original pace, so a station hears
//! how it sounds through the network.

use crate::status::Shared;
use crate::bump;
use crate::RouterMsg;
use olu_dmr::hbp::Dmrd;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// DMR sends one burst every 60 ms.
pub const BURST: Duration = Duration::from_millis(60);
/// A recording whose sender stops without a terminator is closed after this long.
const LOST: Duration = Duration::from_millis(1500);
/// Transmissions recorded at once, and waiting to be played.
const MAX_RECORDING: usize = 8;
const MAX_QUEUED: usize = 8;

struct Recording {
    frames: Vec<Dmrd>,
    last: Instant,
    full: bool,
}

struct Playback {
    frames: VecDeque<Dmrd>,
    stream_id: u32,
    next: Instant,
}

/// Records and plays back, without I/O: feed it frames and ask it what to send.
pub struct Parrot {
    delay: Duration,
    max_frames: usize,
    recording: HashMap<u32, Recording>,
    queue: VecDeque<(Instant, Vec<Dmrd>)>,
    playing: Option<Playback>,
}

impl Parrot {
    pub fn new(delay: Duration, max: Duration) -> Parrot {
        let max_frames = (max.as_millis() / BURST.as_millis()).max(1) as usize + 2;
        Parrot { delay, max_frames, recording: HashMap::new(), queue: VecDeque::new(), playing: None }
    }

    /// A frame bridged to the echo.
    pub fn heard(&mut self, d: Dmrd, now: Instant) {
        if !self.recording.contains_key(&d.stream_id) {
            // Only from the start of a call (a header or the first voice burst), and not more
            // at once than we can play back.
            if d.is_terminator() || self.recording.len() >= MAX_RECORDING {
                return;
            }
            self.recording.insert(d.stream_id, Recording { frames: Vec::new(), last: now, full: false });
        }
        let r = self.recording.get_mut(&d.stream_id).expect("inserted above");
        r.last = now;
        let end = d.is_terminator();
        let stream = d.stream_id;
        if r.frames.len() < self.max_frames {
            r.frames.push(d);
        } else {
            r.full = true;
        }
        if end {
            self.close(stream, now);
        }
    }

    fn close(&mut self, stream: u32, now: Instant) {
        let Some(r) = self.recording.remove(&stream) else { return };
        // Too short to be speech (a kerchunk is still worth hearing: one burst or more).
        if !r.frames.iter().any(|f| !f.is_voice_header() && !f.is_terminator()) || self.queue.len() >= MAX_QUEUED {
            return;
        }
        let mut frames = r.frames;
        if r.full || !frames.last().is_some_and(Dmrd::is_terminator) {
            // Cut short, or the terminator was lost: end the playback with a terminator built
            // from the header's link control.
            let first = frames[0].clone();
            let lc = frames.iter().find_map(|f| match olu_dmr::burst::classify(f) {
                olu_dmr::burst::Burst::Header(Some(lc)) => Some(lc),
                _ => None,
            });
            let lc = lc.unwrap_or_else(|| olu_dmr::lc::Lc::new(olu_dmr::lc::LC_OPT_GROUP, first.dst, first.src));
            let cc = frames.iter().find_map(|f| olu_dmr::burst::slot_type(&f.payload)).map_or(1, |s| s.0);
            let mut t = olu_dmr::burst::CallBuilder::new(lc, cc, first.slot() == olu_core::Slot::Two, first.stream_id).terminator();
            t.peer_id = first.peer_id;
            t.bits = (t.bits & !0x40) | (first.bits & 0x40);
            frames.push(t);
        }
        self.queue.push_back((now + self.delay, frames));
    }

    /// Frames due now. Call at least every burst (60 ms).
    pub fn poll(&mut self, now: Instant) -> Vec<Dmrd> {
        let lost: Vec<u32> = self.recording.iter().filter(|(_, r)| now.saturating_duration_since(r.last) >= LOST).map(|(id, _)| *id).collect();
        for id in lost {
            self.close(id, now);
        }
        if self.playing.is_none() && self.queue.front().is_some_and(|(at, _)| now >= *at) {
            let (_, frames) = self.queue.pop_front().expect("checked");
            self.playing = Some(Playback { frames: frames.into(), stream_id: olu_core::new_stream_id(), next: now });
        }
        let mut out = vec![];
        if let Some(p) = &mut self.playing {
            while now >= p.next {
                let Some(mut f) = p.frames.pop_front() else { break };
                f.stream_id = p.stream_id;
                out.push(f);
                p.next += BURST;
            }
            if p.frames.is_empty() {
                self.playing = None;
            }
        }
        // Sequence numbers count up within the played stream.
        out
    }

    pub fn busy(&self) -> bool {
        self.playing.is_some() || !self.queue.is_empty() || !self.recording.is_empty()
    }
}

pub(crate) async fn task(name: String, mut parrot: Parrot, mut rx: mpsc::Receiver<Dmrd>, to_router: mpsc::Sender<RouterMsg>, status: Shared, mut shutdown: watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seq: u8 = 0;
    let mut last_stream = 0;
    bump(&status, &name, |s| s.state = "ready".into());
    loop {
        tokio::select! {
            d = rx.recv() => match d {
                Some(d) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    parrot.heard(d, Instant::now());
                }
                None => return,
            },
            _ = tick.tick() => {
                for mut f in parrot.poll(Instant::now()) {
                    if f.stream_id != last_stream {
                        last_stream = f.stream_id;
                        seq = 0;
                    }
                    f.seq = seq;
                    seq = seq.wrapping_add(1);
                    if to_router.try_send(RouterMsg { system: name.clone(), frame: f, bridge: None, rssi_dbm: None }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    } else {
                        bump(&status, &name, |s| s.tx_packets += 1);
                    }
                }
                let state = if parrot.busy() { "recording or playing" } else { "ready" };
                bump(&status, &name, |s| if s.state != state { s.state = state.into() });
            },
            _ = shutdown.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olu_dmr::burst::{classify, Burst, CallBuilder};
    use olu_dmr::lc::{Lc, LC_OPT_GROUP};

    fn call(stream: u32, bursts: usize, terminator: bool) -> Vec<Dmrd> {
        let mut b = CallBuilder::new(Lc::new(LC_OPT_GROUP, 9999, 3_100_001), 1, true, stream);
        let mut v = vec![b.header()];
        for i in 0..bursts {
            v.push(b.voice(&[[i as u8; 9]; 3]));
        }
        if terminator {
            v.push(b.terminator());
        }
        v
    }

    /// Runs the parrot from `t0` for `ms`, polling every 20 ms; returns what it sent, with times.
    fn run(p: &mut Parrot, t0: Instant, ms: u64) -> Vec<(u64, Dmrd)> {
        (0..=ms / 20).flat_map(|i| p.poll(t0 + Duration::from_millis(i * 20)).into_iter().map(move |f| (i * 20, f))).collect()
    }

    #[test]
    fn plays_a_transmission_back_after_the_delay_at_its_pace() {
        let t0 = Instant::now();
        let mut p = Parrot::new(Duration::from_secs(1), Duration::from_secs(60));
        for (i, f) in call(77, 12, true).into_iter().enumerate() {
            p.heard(f, t0 + BURST * i as u32);
        }
        let ended = BURST * 13;
        let out = run(&mut p, t0, 5000);
        assert_eq!(out.len(), 14, "header, 12 voice bursts, terminator");
        let first = out[0].0;
        assert!(Duration::from_millis(first) >= ended + Duration::from_secs(1) - Duration::from_millis(20));
        assert!(out.iter().all(|(_, f)| f.stream_id == out[0].1.stream_id && f.stream_id != 77));
        // Same talkgroup, source and slot; voice unchanged, 60 ms apart.
        assert!(out.iter().all(|(_, f)| f.dst == 9999 && f.src == 3_100_001 && f.slot() == olu_core::Slot::Two));
        assert_eq!(classify(&out[3].1), Burst::Voice { frames: [[2; 9]; 3], encrypted: false });
        assert_eq!(out[13].0 - out[1].0, 12 * 60);
        assert!(out[13].1.is_terminator());
        assert!(!p.busy());
    }

    #[test]
    fn a_lost_terminator_or_an_overlong_call_still_ends_properly() {
        let t0 = Instant::now();
        let mut p = Parrot::new(Duration::from_millis(500), Duration::from_secs(1));
        for (i, f) in call(5, 40, false).into_iter().enumerate() {
            p.heard(f, t0 + BURST * i as u32);
        }
        let out = run(&mut p, t0, 8000);
        // 1 s of voice kept (about 17 bursts + 2), then a terminator made from the header.
        assert!(out.len() <= 20 && out.len() >= 15, "{}", out.len());
        let last = &out.last().unwrap().1;
        assert!(last.is_terminator());
        assert_eq!(classify(last), Burst::Terminator);
        assert_eq!((last.dst, last.src), (9999, 3_100_001));
    }

    #[test]
    fn calls_queue_and_play_one_at_a_time() {
        let t0 = Instant::now();
        let mut p = Parrot::new(Duration::from_millis(100), Duration::from_secs(60));
        for (i, (a, b)) in call(1, 5, true).into_iter().zip(call(2, 5, true)).enumerate() {
            p.heard(a, t0 + BURST * i as u32);
            p.heard(b, t0 + BURST * i as u32);
        }
        // A terminator alone, mid-call frames of unknown streams: nothing recorded.
        p.heard(call(3, 1, true).pop().unwrap(), t0);
        let out = run(&mut p, t0, 5000);
        let ids: Vec<u32> = out.iter().map(|(_, f)| f.stream_id).collect();
        let first = ids[0];
        let switch = ids.iter().position(|i| *i != first).unwrap();
        assert_eq!(switch, 7);
        assert!(ids[switch..].iter().all(|i| *i == ids[switch]));
        assert_eq!(out.len(), 14);
        // The second starts only after the first has ended.
        assert!(out[switch].0 >= out[switch - 1].0);
    }
}
