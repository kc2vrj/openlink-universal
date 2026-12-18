//! Recent log lines, kept in memory for the API and web UI (`/api/v1/logs`, the event stream).
//!
//! A `tracing` layer copies each event into a bounded ring and a broadcast channel. Nothing is
//! written anywhere else by this module; the usual stderr output is unchanged.

use serde::Serialize;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Lines kept.
pub const CAP: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub time_unix_ms: u128,
    pub level: &'static str,
    pub target: String,
    pub message: String,
}

struct Ring {
    lines: VecDeque<Arc<LogLine>>,
    seq: u64,
}

struct Logs {
    ring: Mutex<Ring>,
    tx: broadcast::Sender<Arc<LogLine>>,
}

fn logs() -> &'static Logs {
    static L: OnceLock<Logs> = OnceLock::new();
    L.get_or_init(|| Logs { ring: Mutex::new(Ring { lines: VecDeque::with_capacity(CAP), seq: 0 }), tx: broadcast::channel(1024).0 })
}

/// Lines after `since` (a `seq`), at `min` level or more severe, at most `limit`, oldest first.
pub fn recent(since: u64, min: Level, limit: usize) -> Vec<Arc<LogLine>> {
    let r = logs().ring.lock().expect("log ring");
    let mut v: Vec<Arc<LogLine>> = r.lines.iter().filter(|l| l.seq > since && level_of(l.level) <= min).cloned().collect();
    if v.len() > limit {
        v.drain(..v.len() - limit);
    }
    v
}

pub fn subscribe() -> broadcast::Receiver<Arc<LogLine>> {
    logs().tx.subscribe()
}

pub fn level_of(s: &str) -> Level {
    match s.to_ascii_lowercase().as_str() {
        "error" => Level::ERROR,
        "warn" => Level::WARN,
        "debug" => Level::DEBUG,
        "trace" => Level::TRACE,
        _ => Level::INFO,
    }
}

fn level_name(l: &Level) -> &'static str {
    match *l {
        Level::ERROR => "error",
        Level::WARN => "warn",
        Level::INFO => "info",
        Level::DEBUG => "debug",
        Level::TRACE => "trace",
    }
}

/// Record a line (also used by tests).
pub fn push(level: &Level, target: &str, message: String) {
    let l = logs();
    let line = {
        let mut r = l.ring.lock().expect("log ring");
        r.seq += 1;
        let line = Arc::new(LogLine { seq: r.seq, time_unix_ms: crate::status::now_ms(), level: level_name(level), target: target.to_string(), message });
        if r.lines.len() >= CAP {
            r.lines.pop_front();
        }
        r.lines.push_back(line.clone());
        line
    };
    let _ = l.tx.send(line);
}

/// The layer to add to the subscriber. Only INFO and more severe are kept: debug output would
/// push useful lines out of the ring.
pub struct RingLayer;

impl<S: Subscriber> Layer<S> for RingLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let m = event.metadata();
        if *m.level() > Level::INFO {
            return;
        }
        let mut v = Fields(String::new());
        event.record(&mut v);
        push(m.level(), m.target(), v.0);
    }
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, f: &Field, value: &dyn std::fmt::Debug) {
        if f.name() == "message" {
            let rest = std::mem::take(&mut self.0);
            let _ = write!(self.0, "{value:?}");
            if !rest.is_empty() {
                self.0.push(' ');
                self.0.push_str(&rest);
            }
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = write!(self.0, "{}={value:?}", f.name());
        }
    }

    fn record_str(&mut self, f: &Field, value: &str) {
        if f.name() == "message" {
            self.record_debug(f, &format_args!("{value}"));
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = write!(self.0, "{}={value}", f.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn events_are_captured_with_fields() {
        let sub = tracing_subscriber::registry().with(RingLayer);
        tracing::subscriber::with_default(sub, || {
            tracing::info!(system = "LOC", n = 3, "unique-marker started");
            tracing::debug!("not kept");
        });
        let got = recent(0, Level::TRACE, CAP);
        let l = got.iter().rev().find(|l| l.message.contains("unique-marker")).expect("captured");
        assert_eq!(l.message, "unique-marker started system=LOC n=3");
        assert_eq!(l.level, "info");
        assert!(!got.iter().any(|l| l.message == "not kept"));
    }
}

/// Protocol event lines (links, rejections) one system may log per `EVENT_WINDOW`; the rest are
/// counted and reported in one line, so a flood of bad logins cannot flood the log.
pub const EVENT_LINES: u32 = 20;
pub const EVENT_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

struct EventBudget {
    start: std::time::Instant,
    used: u32,
    suppressed: u64,
}

/// True if `system` may log one more protocol event now.
pub fn allow_event(system: &str) -> bool {
    allow_event_at(system, std::time::Instant::now())
}

fn allow_event_at(system: &str, now: std::time::Instant) -> bool {
    static BUDGETS: OnceLock<Mutex<std::collections::HashMap<String, EventBudget>>> = OnceLock::new();
    let mut m = BUDGETS.get_or_init(Default::default).lock().expect("event budgets");
    let b = m.entry(system.to_string()).or_insert(EventBudget { start: now, used: 0, suppressed: 0 });
    if now.saturating_duration_since(b.start) >= EVENT_WINDOW {
        if b.suppressed > 0 {
            tracing::warn!(%system, suppressed = b.suppressed, window_secs = EVENT_WINDOW.as_secs(), "protocol event lines suppressed (too many)");
        }
        *b = EventBudget { start: now, used: 0, suppressed: 0 };
    }
    if b.used < EVENT_LINES {
        b.used += 1;
        true
    } else {
        b.suppressed += 1;
        false
    }
}

#[cfg(test)]
mod budget_tests {
    #[test]
    fn event_lines_are_budgeted_per_system() {
        let t0 = std::time::Instant::now();
        let n = (0..100).filter(|_| super::allow_event_at("budget-test-A", t0)).count();
        assert_eq!(n, super::EVENT_LINES as usize);
        assert!(super::allow_event_at("budget-test-B", t0));
        assert!(super::allow_event_at("budget-test-A", t0 + super::EVENT_WINDOW));
    }
}
