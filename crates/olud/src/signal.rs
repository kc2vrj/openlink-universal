//! Received signal strength of DMR calls, from the repeaters and hotspots that heard them.
//!
//! A repeater adds two bytes to a DMRD frame: bit errors, and RSSI as dBm without its sign (0: not
//! measured). OpenBridge frames have no room for either.

use olu_dmr::hbp::Dmrd;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often a call on air reports its strength.
const EVERY: Duration = Duration::from_secs(1);
/// A stream without frames for this long is forgotten (the router ends calls well before).
const STALE: Duration = Duration::from_secs(30);

#[derive(Default, Clone, Copy)]
struct Sum {
    dbm: i64,
    frames: i64,
}

impl Sum {
    fn add(&mut self, dbm: i16) {
        self.dbm += i64::from(dbm);
        self.frames += 1;
    }

    fn mean(self) -> Option<i16> {
        (self.frames > 0).then(|| (self.dbm as f64 / self.frames as f64).round() as i16)
    }
}

struct Meter {
    call: Sum,
    /// Since the last report.
    recent: Sum,
    reported: Instant,
    last: Instant,
}

/// The strength of each call on air, by system and stream.
#[derive(Default)]
pub struct Meters(HashMap<(String, u32), Meter>);

/// What a frame says about its own reception, in dBm.
pub fn rssi_dbm(f: &Dmrd) -> Option<i16> {
    f.rssi.filter(|r| *r != 0).map(|r| -i16::from(r))
}

impl Meters {
    /// A frame came in from `system`. Returns the call's strength when it is time to show it: with
    /// its first measured frame, then once a second.
    pub fn frame(&mut self, system: &str, stream_id: u32, dbm: i16, now: Instant) -> Option<i16> {
        let mut first = false;
        let m = self.0.entry((system.to_string(), stream_id)).or_insert_with(|| {
            first = true;
            Meter { call: Sum::default(), recent: Sum::default(), reported: now, last: now }
        });
        m.call.add(dbm);
        m.recent.add(dbm);
        m.last = now;
        if !first && now.duration_since(m.reported) < EVERY {
            return None;
        }
        m.reported = now;
        std::mem::take(&mut m.recent).mean()
    }

    /// The call ended: its average.
    pub fn end(&mut self, system: &str, stream_id: u32) -> Option<i16> {
        self.0.remove(&(system.to_string(), stream_id))?.call.mean()
    }

    pub fn tick(&mut self, now: Instant) {
        self.0.retain(|_, m| now.duration_since(m.last) < STALE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_shows_its_strength_each_second_and_its_average_at_the_end() {
        let (mut m, t) = (Meters::default(), Instant::now());
        let at = |ms: u64| t + Duration::from_millis(ms);
        assert_eq!(m.frame("M", 7, -80, at(0)), Some(-80));
        assert_eq!(m.frame("M", 7, -90, at(500)), None);
        assert_eq!(m.frame("M", 7, -100, at(1000)), Some(-95));
        // The same stream on another system is another call.
        assert_eq!(m.frame("N", 7, -50, at(1000)), Some(-50));
        assert_eq!(m.end("M", 7), Some(-90));
        assert_eq!(m.end("M", 7), None);
        assert_eq!(m.end("N", 7), Some(-50));
        m.frame("M", 8, -80, t);
        m.tick(t + STALE);
        assert!(m.0.is_empty());
    }

    #[test]
    fn zero_or_nothing_is_not_a_measurement() {
        let f = |rssi| Dmrd { seq: 0, src: 1, dst: 2, peer_id: 3, bits: 0, stream_id: 4, payload: [0; 33], ber: Some(0), rssi };
        assert_eq!([rssi_dbm(&f(None)), rssi_dbm(&f(Some(0))), rssi_dbm(&f(Some(87)))], [None, None, Some(-87)]);
    }
}
