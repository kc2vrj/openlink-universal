//! A receive jitter buffer for 8 kHz PCM: frames go in with the sender's timestamp, and come out
//! in timestamp order, at a fixed delay after the first frame of a talkspurt arrived.
//!
//! Late frames (their time has already been played) are dropped. A short gap in the timestamps
//! is filled with silence, so the output keeps the sender's timing; a long gap, or a jump in
//! the sender's clock, starts a new playout timeline instead.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// PCM bytes per millisecond (8 kHz, 16-bit).
const BYTES_PER_MS: usize = 16;
/// Gaps up to this long are played as silence; longer ones rebase the timeline.
const MAX_FILL_MS: i64 = 120;
/// A frame due further than this from now means the sender's clock jumped: rebase.
const MAX_SKEW_MS: i64 = 1000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct JitterStats {
    pub late: u64,
    pub filled_ms: u64,
    pub rebased: u64,
}

pub struct JitterBuffer {
    delay: Duration,
    /// Frames waiting, by unwrapped timestamp (ms) and then arrival: a sender that stamps two
    /// frames alike still gets both played, in the order they came.
    frames: BTreeMap<(i64, u64), Vec<u8>>,
    arrivals: u64,
    /// Timeline: this sender timestamp plays at this instant.
    base: Option<(i64, Instant)>,
    /// Played up to this timestamp; None before the first frame of a talkspurt is played.
    next_ts: Option<i64>,
    /// For unwrapping 32-bit timestamps.
    last_raw: Option<u32>,
    epoch: i64,
    pub stats: JitterStats,
}

impl JitterBuffer {
    pub fn new(delay: Duration) -> JitterBuffer {
        JitterBuffer { delay, frames: BTreeMap::new(), arrivals: 0, base: None, next_ts: None, last_raw: None, epoch: 0, stats: JitterStats::default() }
    }

    fn unwrap(&mut self, raw: u32) -> i64 {
        if let Some(last) = self.last_raw {
            // A small step back is reordering; a huge one is the counter wrapping.
            if raw < last && last - raw > 0x8000_0000 {
                self.epoch += 1 << 32;
            } else if raw > last && raw - last > 0x8000_0000 {
                // A reordered frame from before a wrap.
                return self.epoch - (1 << 32) + i64::from(raw);
            }
        }
        self.last_raw = Some(raw);
        self.epoch + i64::from(raw)
    }

    fn due(&self, ts: i64) -> Option<Instant> {
        let (bts, at) = self.base?;
        let off = ts - bts;
        Some(if off >= 0 { at + Duration::from_millis(off as u64) } else { at.checked_sub(Duration::from_millis((-off) as u64)).unwrap_or(at) })
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Forget the timeline: the next frame starts a new talkspurt.
    pub fn reset(&mut self) {
        self.frames.clear();
        self.base = None;
        self.next_ts = None;
    }

    pub fn push(&mut self, ts: u32, pcm: Vec<u8>, now: Instant) {
        if pcm.is_empty() {
            return;
        }
        let ts = self.unwrap(ts);
        match self.base {
            None => self.base = Some((ts, now + self.delay)),
            Some(_) => {
                let due = self.due(ts).expect("base set");
                let skew = if due > now { due.duration_since(now).as_millis() as i64 } else { -(now.duration_since(due).as_millis() as i64) };
                if !(-MAX_SKEW_MS..=MAX_SKEW_MS).contains(&skew) {
                    // The sender's clock jumped: start again from this frame.
                    self.stats.rebased += 1;
                    self.frames.clear();
                    self.base = Some((ts, now + self.delay));
                    self.next_ts = None;
                } else if self.next_ts.is_some_and(|n| ts < n) {
                    self.stats.late += 1;
                    return;
                }
            }
        }
        self.arrivals += 1;
        self.frames.insert((ts, self.arrivals), pcm);
    }

    /// Frames due by `now`, in order, with silence where a short gap was.
    pub fn pop_due(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = vec![];
        while let Some((&key, _)) = self.frames.iter().next() {
            let ts = key.0;
            if self.due(ts).is_some_and(|d| d > now) {
                break;
            }
            let pcm = self.frames.remove(&key).expect("present");
            if let Some(next) = self.next_ts {
                let gap = ts - next;
                if gap > 0 && gap <= MAX_FILL_MS {
                    self.stats.filled_ms += gap as u64;
                    out.push(vec![0; gap as usize * BYTES_PER_MS]);
                } else if gap > MAX_FILL_MS {
                    // A long silence inside the stream: shift the timeline instead of filling.
                    self.stats.rebased += 1;
                    if let Some((bts, at)) = self.base {
                        self.base = Some((bts + gap, at));
                    }
                }
            }
            // A frame stamped like the one before it still moves playback on.
            let start = self.next_ts.map_or(ts, |n| n.max(ts));
            self.next_ts = Some(start + (pcm.len() / BYTES_PER_MS) as i64);
            out.push(pcm);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(n: u8) -> Vec<u8> {
        vec![n; 320]
    }

    #[test]
    fn reorders_and_delays() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new(Duration::from_millis(60));
        // Arrival order 0, 40, 20, 60 ms, all within the delay.
        jb.push(1000, frame(0), t);
        jb.push(1040, frame(2), t + Duration::from_millis(5));
        jb.push(1020, frame(1), t + Duration::from_millis(10));
        assert!(jb.pop_due(t + Duration::from_millis(59)).is_empty(), "held for the delay");
        let a = jb.pop_due(t + Duration::from_millis(60));
        assert_eq!(a, vec![frame(0)]);
        jb.push(1060, frame(3), t + Duration::from_millis(70));
        let b = jb.pop_due(t + Duration::from_millis(120));
        assert_eq!(b, vec![frame(1), frame(2), frame(3)]);
    }

    #[test]
    fn late_frames_dropped_gaps_filled() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new(Duration::from_millis(40));
        jb.push(0, frame(0), t);
        jb.push(40, frame(2), t);
        let out = jb.pop_due(t + Duration::from_millis(100));
        // 0..20 is frame 0, 20..40 is missing: silence, then frame 2.
        assert_eq!(out, vec![frame(0), vec![0; 320], frame(2)]);
        assert_eq!(jb.stats.filled_ms, 20);
        // Frame 1 arrives after its slot was played.
        jb.push(20, frame(1), t + Duration::from_millis(100));
        assert_eq!(jb.stats.late, 1);
        assert!(jb.pop_due(t + Duration::from_millis(200)).is_empty());
    }

    #[test]
    fn same_timestamp_twice_and_early_stamps() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new(Duration::from_millis(60));
        // A sender stamps its first frame 100 and the next ones 45, 65, 85, 105, 105, 125.
        for (i, ts) in [100u32, 45, 65, 85, 105, 105, 125].into_iter().enumerate() {
            jb.push(ts, frame(i as u8), t + Duration::from_millis(5 * i as u64));
        }
        let out = jb.pop_due(t + Duration::from_millis(500));
        // Nothing is lost: by timestamp, the two alike in arrival order.
        assert_eq!(out.iter().filter(|f| f.len() == 320).count(), 7);
        assert_eq!(out.iter().filter(|f| f.len() == 320).map(|f| f[0]).collect::<Vec<_>>(), [1, 2, 3, 0, 4, 5, 6]);
        assert_eq!(jb.stats.late, 0);
    }

    #[test]
    fn clock_jump_and_wrap() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new(Duration::from_millis(20));
        jb.push(u32::MAX - 19, frame(0), t);
        jb.push(0, frame(1), t + Duration::from_millis(20));
        assert_eq!(jb.pop_due(t + Duration::from_millis(60)), vec![frame(0), frame(1)]);
        // The sender's clock leaps 10 minutes: a new timeline, not a 10-minute wait.
        jb.push(600_000, frame(2), t + Duration::from_millis(80));
        assert_eq!(jb.pop_due(t + Duration::from_millis(100)), vec![frame(2)]);
        assert_eq!(jb.stats.rebased, 1);
    }
}
