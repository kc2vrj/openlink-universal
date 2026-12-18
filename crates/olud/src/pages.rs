//! Calls to a PBX on request: weather alerts played to a page group or a phone. An `iax2`
//! system with trunks takes [`PageRequest`]s; [`PagePlayer`] times what each call plays.

use olu_config::WeatherCallKind;
use olu_core::PcmFrame;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// 20 ms of 8 kHz audio.
const FRAME: usize = 160;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// From answer to the first word: a page group opens its speakers at once; a person needs a
/// moment to put the phone to their ear.
const PAGE_LEAD: Duration = Duration::from_millis(500);
const PHONE_LEAD: Duration = Duration::from_millis(1500);
/// Between plays, and from the end to the hangup.
const BETWEEN: Duration = Duration::from_secs(2);
const TAIL: Duration = Duration::from_secs(1);

/// A call to place and what to play on it.
#[derive(Debug)]
pub struct PageRequest {
    pub trunk: String,
    pub exten: String,
    pub kind: WeatherCallKind,
    pub ring: Duration,
    pub plays: u8,
    /// 8 kHz audio.
    pub pcm: Arc<Vec<i16>>,
    /// What it is about (an area's name), for the log.
    pub label: String,
    pub done: Option<oneshot::Sender<PageResult>>,
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageResult {
    Answered,
    NoAnswer,
    Busy,
    Failed(String),
}

impl PageResult {
    /// From the reason a call ended, for a call that was never answered.
    pub fn unanswered(reason: &str) -> PageResult {
        match reason {
            "no answer" => PageResult::NoAnswer,
            "busy" => PageResult::Busy,
            r => PageResult::Failed(r.to_string()),
        }
    }

    pub fn as_str(&self) -> String {
        match self {
            PageResult::Answered => "answered".into(),
            PageResult::NoAnswer => "no answer".into(),
            PageResult::Busy => "busy".into(),
            PageResult::Failed(r) => format!("failed: {r}"),
        }
    }
}

/// The running `iax2` systems that take page requests, by name.
#[derive(Clone, Default)]
pub struct Pages(Arc<RwLock<HashMap<String, Taker>>>);

/// A system's registration and where its requests go.
type Taker = (u64, mpsc::Sender<PageRequest>);

impl std::fmt::Debug for Pages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.read().expect("pages lock").keys()).finish()
    }
}

impl Pages {
    /// A system takes requests from now on; the number is its registration, for [`Pages::remove`].
    pub fn register(&self, system: &str, tx: mpsc::Sender<PageRequest>) -> u64 {
        let id = rand::random();
        self.0.write().expect("pages lock").insert(system.to_string(), (id, tx));
        id
    }

    /// The system stopped; a restarted one that registered since is kept.
    pub fn remove(&self, system: &str, id: u64) {
        let mut m = self.0.write().expect("pages lock");
        if m.get(system).is_some_and(|(x, _)| *x == id) {
            m.remove(system);
        }
    }

    pub fn send(&self, system: &str, r: PageRequest) -> Result<(), String> {
        let tx = self.0.read().expect("pages lock").get(system).map(|(_, tx)| tx.clone()).ok_or_else(|| format!("PBX system {system} not running"))?;
        tx.try_send(r).map_err(|_| format!("PBX system {system} is not taking calls"))
    }
}

/// The shared page systems of a running daemon.
pub(crate) fn of(status: &crate::status::Shared) -> Pages {
    status.read().expect("status lock").pages.clone()
}

/// Requests for the same number wait for the call before them: one call per number at a time.
#[derive(Default)]
pub struct Queue {
    busy: HashMap<(String, String), VecDeque<PageRequest>>,
}

impl Queue {
    /// The request to place now, or None if it waits for a call to the same number.
    pub fn push(&mut self, r: PageRequest) -> Option<PageRequest> {
        match self.busy.get_mut(&(r.trunk.clone(), r.exten.clone())) {
            Some(q) => {
                q.push_back(r);
                None
            }
            None => {
                self.busy.insert((r.trunk.clone(), r.exten.clone()), VecDeque::new());
                Some(r)
            }
        }
    }

    /// A call to this number ended: the next request for it, if any.
    pub fn finished(&mut self, trunk: &str, exten: &str) -> Option<PageRequest> {
        let key = (trunk.to_string(), exten.to_string());
        let next = self.busy.get_mut(&key).and_then(VecDeque::pop_front);
        if next.is_none() {
            self.busy.remove(&key);
        }
        next
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Ringing,
    /// Waiting to play: from answer, or between plays.
    Wait(Instant),
    Playing,
    /// Played; hang up at this time.
    Tail(Instant),
    Done,
}

/// What one call plays, and when.
pub struct PagePlayer {
    pcm: Arc<Vec<i16>>,
    plays: u8,
    lead: Duration,
    step: Step,
    played: u8,
    pos: usize,
    next: Instant,
    stream: u32,
    answered: bool,
}

impl PagePlayer {
    pub fn new(pcm: Arc<Vec<i16>>, kind: WeatherCallKind, plays: u8, now: Instant) -> PagePlayer {
        let lead = match kind {
            WeatherCallKind::Page => PAGE_LEAD,
            WeatherCallKind::Phone => PHONE_LEAD,
        };
        PagePlayer { pcm, plays: plays.max(1), lead, step: Step::Ringing, played: 0, pos: 0, next: now, stream: rand::random(), answered: false }
    }

    pub fn answered(&mut self, now: Instant) {
        if self.step == Step::Ringing {
            self.answered = true;
            self.step = Step::Wait(now + self.lead);
        }
    }

    pub fn was_answered(&self) -> bool {
        self.answered
    }

    /// The far end hung up: nothing more to play.
    pub fn far_hangup(&mut self) {
        self.step = Step::Done;
    }

    /// The frames due by `now`, 20 ms apart; the end of each play is a frame marked `last`.
    pub fn next_frames(&mut self, now: Instant) -> Vec<PcmFrame> {
        let mut out = vec![];
        loop {
            match self.step {
                Step::Wait(t) if now >= t => {
                    self.step = Step::Playing;
                    self.pos = 0;
                    self.next = t;
                    self.stream = self.stream.wrapping_add(1);
                }
                Step::Playing if now >= self.next => {
                    if self.pos >= self.pcm.len() {
                        out.push(PcmFrame { stream_id: self.stream, last: true, ..Default::default() });
                        self.played += 1;
                        let end = self.next;
                        self.step = if self.played >= self.plays { Step::Tail(end + TAIL) } else { Step::Wait(end + BETWEEN) };
                        continue;
                    }
                    let mut chunk: Vec<i16> = self.pcm[self.pos..(self.pos + FRAME).min(self.pcm.len())].to_vec();
                    chunk.resize(FRAME, 0);
                    self.pos += FRAME;
                    out.push(PcmFrame { stream_id: self.stream, pcm: chunk.iter().flat_map(|s| s.to_le_bytes()).collect(), ..Default::default() });
                    self.next += FRAME_TIME;
                }
                _ => return out,
            }
        }
    }

    /// Everything played (and the short tail after it): hang up.
    pub fn done(&self, now: Instant) -> bool {
        match self.step {
            Step::Tail(t) => now >= t,
            Step::Done => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(exten: &str) -> PageRequest {
        PageRequest { trunk: "office".into(), exten: exten.into(), kind: WeatherCallKind::Page, ring: Duration::from_secs(45), plays: 1, pcm: Arc::new(vec![100; 800]), label: "Test County".into(), done: None }
    }

    /// Steps the player in 20 ms ticks for `ms`: (offset from start in ms, frame) of each frame.
    fn run(p: &mut PagePlayer, t0: Instant, ms: u64) -> Vec<(u64, PcmFrame)> {
        let mut out = vec![];
        for i in 0..=ms / 20 {
            out.extend(p.next_frames(t0 + Duration::from_millis(i * 20)).into_iter().map(|f| (i * 20, f)));
        }
        out
    }

    #[test]
    fn page_plays_once_then_hangs_up() {
        let t0 = Instant::now();
        // 800 samples: five 20 ms frames.
        let mut p = PagePlayer::new(Arc::new(vec![100; 800]), WeatherCallKind::Page, 1, t0);
        assert!(p.next_frames(t0 + Duration::from_secs(10)).is_empty(), "nothing while ringing");
        p.answered(t0);
        let f = run(&mut p, t0, 3000);
        let voice: Vec<u64> = f.iter().filter(|(_, x)| !x.last).map(|(t, _)| *t).collect();
        assert_eq!(voice, [500, 520, 540, 560, 580]);
        assert_eq!(f.iter().filter(|(_, x)| x.last).count(), 1);
        assert!(f.iter().all(|(_, x)| x.last || x.pcm.len() == 320));
        assert!(!p.done(t0 + Duration::from_millis(1500)));
        assert!(p.done(t0 + Duration::from_millis(1600)));
    }

    #[test]
    fn phone_waits_then_plays_twice() {
        let t0 = Instant::now();
        let mut p = PagePlayer::new(Arc::new(vec![100; 800]), WeatherCallKind::Phone, 2, t0);
        p.answered(t0);
        let f = run(&mut p, t0, 8000);
        let voice: Vec<u64> = f.iter().filter(|(_, x)| !x.last).map(|(t, _)| *t).collect();
        // First play from 1.5 s; it ends at 1.6 s, the second starts 2 s later.
        assert_eq!(voice[..5], [1500, 1520, 1540, 1560, 1580]);
        assert_eq!(voice[5..], [3600, 3620, 3640, 3660, 3680]);
        let streams: Vec<u32> = f.iter().filter(|(_, x)| !x.last).map(|(_, x)| x.stream_id).collect();
        assert_ne!(streams[0], streams[5], "each play is its own stream");
        assert!(p.done(t0 + Duration::from_millis(4700)));
    }

    #[test]
    fn far_hangup_stops_the_play() {
        let t0 = Instant::now();
        let mut p = PagePlayer::new(Arc::new(vec![100; 8000]), WeatherCallKind::Page, 1, t0);
        p.answered(t0);
        assert!(!run(&mut p, t0, 600).is_empty());
        p.far_hangup();
        assert!(p.next_frames(t0 + Duration::from_secs(5)).is_empty());
        assert!(p.done(t0 + Duration::from_millis(600)));
        assert!(p.was_answered());
    }

    #[test]
    fn second_alert_waits_for_the_first_call() {
        let mut q = Queue::default();
        assert!(q.push(req("8000")).is_some());
        assert!(q.push(req("201")).is_some(), "another number is called at once");
        assert!(q.push(req("8000")).is_none(), "the same number waits");
        assert!(q.finished("office", "8000").is_some());
        assert!(q.finished("office", "8000").is_none());
        assert!(q.push(req("8000")).is_some(), "free again");
    }

    #[test]
    fn pages_send_to_a_missing_system_fails() {
        let p = Pages::default();
        assert!(p.send("PBX", req("8000")).unwrap_err().contains("not running"));
        let (tx, mut rx) = mpsc::channel(4);
        let id = p.register("PBX", tx);
        p.send("PBX", req("8000")).unwrap();
        assert_eq!(rx.try_recv().unwrap().exten, "8000");
        // An old registration going away leaves a newer one alone.
        let (tx2, _rx2) = mpsc::channel(4);
        let id2 = p.register("PBX", tx2);
        p.remove("PBX", id);
        assert!(p.send("PBX", req("8000")).is_ok());
        p.remove("PBX", id2);
        assert!(p.send("PBX", req("8000")).is_err());
    }

    #[test]
    fn results_read_well() {
        assert_eq!(PageResult::unanswered("no answer"), PageResult::NoAnswer);
        assert_eq!(PageResult::unanswered("busy"), PageResult::Busy);
        assert_eq!(PageResult::unanswered("rejected: bad secret").as_str(), "failed: rejected: bad secret");
    }
}
