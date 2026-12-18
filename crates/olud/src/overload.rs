//! Overloaded queues: drop whole calls rather than random frames, and never play late audio.

use crate::status::{Shared, SystemStatus};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, error::TrySendError};

/// Audio that waited longer than this in a queue is too late to play.
pub(crate) const MAX_AGE: Duration = Duration::from_millis(500);
/// A dropped stream that never sent its last frame is forgotten after this.
const FORGET: Duration = Duration::from_secs(30);

/// What became of a frame offered to a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    Queued,
    /// The queue was full (the rest of the stream is dropped too).
    Full,
    /// Part of a stream already being dropped on this path.
    Skipped,
    /// The receiver has gone.
    Closed,
}

impl Sent {
    /// Add this outcome to a system's drop counters.
    pub(crate) fn count(self, s: &mut SystemStatus) {
        match self {
            Sent::Queued => {}
            Sent::Full | Sent::Skipped => s.dropped_queue_full += 1,
            Sent::Closed => s.dropped_queue_closed += 1,
        }
    }

    pub(crate) fn record(self, status: &Shared, system: &str) {
        if self != Sent::Queued {
            crate::bump(status, system, |s| self.count(s));
        }
    }
}

/// Per destination and stream: once a frame of a stream cannot be queued, the rest of that
/// stream is dropped on that path too, so a call loses its tail instead of random frames in
/// the middle (headers included). Its last frame is still offered, so the far end ends the
/// call cleanly.
#[derive(Default)]
pub(crate) struct StreamGate {
    dropped: HashMap<(String, u32), Instant>,
}

impl StreamGate {
    pub(crate) fn send<T>(&mut self, tx: &mpsc::Sender<T>, dest: &str, stream: u32, last: bool, item: T, now: Instant) -> Sent {
        if !self.dropped.is_empty() {
            let key = (dest.to_string(), stream);
            if self.dropped.contains_key(&key) {
                if !last {
                    return Sent::Skipped;
                }
                self.dropped.remove(&key);
            }
        }
        match tx.try_send(item) {
            Ok(()) => Sent::Queued,
            Err(TrySendError::Full(_)) => {
                if !last {
                    self.dropped.insert((dest.to_string(), stream), now);
                }
                Sent::Full
            }
            Err(TrySendError::Closed(_)) => Sent::Closed,
        }
    }

    /// Forget dropped streams that never ended.
    pub(crate) fn tick(&mut self, now: Instant) {
        self.dropped.retain(|_, at| now.duration_since(*at) < FORGET);
    }
}

/// Stamp each item with the time it was queued, on the calling runtime, and pass it on to a
/// queue of the same size. When that queue is full this waits, so the overload backs up into
/// `rx`'s sender (where a [`StreamGate`] drops whole streams) and the stamps stay true.
pub(crate) fn stamped<T: Send + 'static>(mut rx: mpsc::Receiver<T>, size: usize) -> mpsc::Receiver<(T, Instant)> {
    let (tx, out) = mpsc::channel(size);
    tokio::spawn(async move {
        while let Some(t) = rx.recv().await {
            if tx.send((t, Instant::now())).await.is_err() {
                return;
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_queue_drops_the_rest_of_the_stream_but_not_its_end() {
        let (tx, mut rx) = mpsc::channel::<(u32, u32)>(2);
        let mut g = StreamGate::default();
        let now = Instant::now();
        assert_eq!(g.send(&tx, "A", 7, false, (7, 0), now), Sent::Queued);
        assert_eq!(g.send(&tx, "A", 7, false, (7, 1), now), Sent::Queued);
        assert_eq!(g.send(&tx, "A", 7, false, (7, 2), now), Sent::Full);
        // Room again, but the stream stays dropped on this path...
        rx.recv().await.unwrap();
        rx.recv().await.unwrap();
        assert_eq!(g.send(&tx, "A", 7, false, (7, 3), now), Sent::Skipped);
        // ...other paths and streams are not affected...
        assert_eq!(g.send(&tx, "B", 7, false, (7, 3), now), Sent::Queued);
        assert_eq!(g.send(&tx, "A", 8, false, (8, 0), now), Sent::Queued);
        rx.recv().await.unwrap();
        rx.recv().await.unwrap();
        // ...and its last frame still goes, which ends the drop.
        assert_eq!(g.send(&tx, "A", 7, true, (7, 9), now), Sent::Queued);
        assert!(g.dropped.is_empty());
        drop(rx);
        assert_eq!(g.send(&tx, "A", 9, false, (9, 0), now), Sent::Closed);
    }

    #[test]
    fn unfinished_drops_are_forgotten() {
        let (tx, _rx) = mpsc::channel::<u8>(1);
        let mut g = StreamGate::default();
        let t0 = Instant::now();
        g.send(&tx, "A", 1, false, 0, t0);
        g.send(&tx, "A", 1, false, 0, t0);
        assert_eq!(g.dropped.len(), 1);
        g.tick(t0 + FORGET + Duration::from_secs(1));
        assert!(g.dropped.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stamps_are_the_time_queued() {
        let (tx, rx) = mpsc::channel::<u8>(4);
        let mut out = stamped(rx, 4);
        tx.send(1).await.unwrap();
        tokio::task::yield_now().await;
        let queued = Instant::now();
        tokio::time::advance(Duration::from_millis(700)).await;
        let (v, at) = out.recv().await.unwrap();
        assert_eq!(v, 1);
        assert!(at <= queued && queued.duration_since(at) < Duration::from_millis(50));
    }
}
