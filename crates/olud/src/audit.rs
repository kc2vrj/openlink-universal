//! Audit log: who changed what, from where, and whether it worked.
//!
//! Entries go to `api.audit_file` (JSON lines, appended) when set, and to a bounded in-memory list
//! for the API. Logins (including failures), configuration changes, reloads, system changes and
//! user or token changes are recorded. Passwords, tokens and configuration contents never are.

use crate::control::blocking_io;
use crate::status::{now_ms, Bus};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

pub const CAP: usize = 1000;

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub time_unix_ms: u128,
    pub user: String,
    pub client: String,
    pub action: String,
    pub target: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

pub struct Audit {
    file: Option<PathBuf>,
    recent: Mutex<VecDeque<Entry>>,
    bus: Bus,
}

impl Audit {
    pub fn new(file: Option<PathBuf>, bus: Bus) -> Audit {
        Audit { file, recent: Mutex::new(VecDeque::new()), bus }
    }

    pub fn record(&self, user: &str, client: &str, action: &str, target: &str, ok: bool, detail: &str) {
        let e = Entry { time_unix_ms: now_ms(), user: user.into(), client: client.into(), action: action.into(), target: target.into(), ok, detail: detail.into() };
        tracing::info!(user, client, action, target, ok, detail, "audit");
        if let Some(p) = &self.file {
            let line = serde_json::to_string(&e).unwrap_or_default();
            let r = blocking_io(|| {
                rotate(p, ROTATE_BYTES, KEEP);
                std::fs::OpenOptions::new().create(true).append(true).open(p).and_then(|mut f| writeln!(f, "{line}"))
            });
            if let Err(err) = r {
                tracing::error!(file = %p.display(), error = %err, "audit log not written");
            }
        }
        self.bus.emit("audit", serde_json::to_value(&e).unwrap_or_default());
        let mut r = self.recent.lock().expect("audit");
        if r.len() >= CAP {
            r.pop_back();
        }
        r.push_front(e);
    }

    /// Newest first.
    pub fn recent(&self, limit: usize) -> Vec<Entry> {
        self.recent.lock().expect("audit").iter().take(limit).cloned().collect()
    }
}

/// The audit file is rotated past this size; `KEEP` old files (`.1` newest) are kept.
const ROTATE_BYTES: u64 = 16 << 20;
const KEEP: u32 = 5;

fn rotate(p: &std::path::Path, max: u64, keep: u32) {
    if std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) < max {
        return;
    }
    let old = |n: u32| {
        let mut s = p.as_os_str().to_owned();
        s.push(format!(".{n}"));
        std::path::PathBuf::from(s)
    };
    for n in (1..keep).rev() {
        let _ = std::fs::rename(old(n), old(n + 1));
    }
    if let Err(e) = std::fs::rename(p, old(1)) {
        tracing::error!(file = %p.display(), error = %e, "audit log not rotated");
    }
}

#[cfg(test)]
mod rotate_tests {
    #[test]
    fn rotates_and_keeps_a_few() {
        let dir = std::env::temp_dir().join(format!("olu-audit-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("audit.log");
        for i in 0..8 {
            std::fs::write(&p, format!("{i}{}", "x".repeat(20))).unwrap();
            super::rotate(&p, 10, 3);
        }
        assert!(!p.exists());
        assert_eq!(std::fs::read_to_string(dir.join("audit.log.1")).unwrap().chars().next(), Some('7'));
        assert_eq!(std::fs::read_to_string(dir.join("audit.log.3")).unwrap().chars().next(), Some('5'));
        assert!(!dir.join("audit.log.4").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
