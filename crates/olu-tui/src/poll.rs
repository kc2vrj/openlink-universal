//! Fetches what the current page shows, every two seconds or at once when woken.

use crate::app::{fetches, Role, Update, TABS};
use crate::client::Client;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

pub const PERIOD: Duration = Duration::from_secs(2);

/// Runs until `tx`'s receiver or `wake`'s sender is dropped. `tab` is an index into `TABS`.
pub fn spawn(client: Client, role: Role, tab: Arc<AtomicUsize>, wake: Receiver<()>, tx: Sender<Update>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut since = 0u64;
        loop {
            let t = TABS[tab.load(Ordering::Relaxed).min(TABS.len() - 1)];
            for (key, path) in fetches(t, role) {
                if tx.send(Update::Data(key, client.get(path))).is_err() {
                    return;
                }
            }
            // Logs are kept from the start, whichever page is open.
            if let Ok(v) = client.get(&format!("/api/v1/logs?since={since}&limit=500")) {
                let lines = v.as_array().cloned().unwrap_or_default();
                if let Some(s) = lines.iter().filter_map(|l| l["seq"].as_u64()).max() {
                    since = s;
                }
                if !lines.is_empty() && tx.send(Update::Logs(lines)).is_err() {
                    return;
                }
            }
            match wake.recv_timeout(PERIOD) {
                Ok(()) => while wake.try_recv().is_ok() {},
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    })
}
