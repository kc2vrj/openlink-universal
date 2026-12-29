//! Status reports to the AllStar stats server, which builds the network's list of active nodes
//! and who is linked to whom: every minute the linked nodes and counters, and a short report
//! whenever the hub keys or unkeys.

use std::time::{Duration, Instant};
use tokio::sync::watch;

const URL: &str = "https://stats.allstarlink.org/uhandler";
/// Between full reports.
const EVERY: Duration = Duration::from_secs(60);
/// How often the hub's state is looked at.
const LOOK: Duration = Duration::from_secs(1);
const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (AllStar stats)");

/// Key-ups and time keyed, as the reports carry them.
#[derive(Debug)]
pub(crate) struct Talk {
    keyed: bool,
    /// When `keyed` last changed (starts at the start).
    changed_at: Instant,
    keyups: u32,
    keyed_for: Duration,
}

impl Talk {
    pub(crate) fn new(now: Instant) -> Talk {
        Talk { keyed: false, changed_at: now, keyups: 0, keyed_for: Duration::ZERO }
    }

    /// The hub is (or is not) keyed at `now`; true when that is a change (a key report is due).
    pub(crate) fn observe(&mut self, keyed: bool, now: Instant) -> bool {
        if keyed == self.keyed {
            return false;
        }
        if self.keyed {
            self.keyed_for += now.saturating_duration_since(self.changed_at);
        } else {
            self.keyups += 1;
        }
        self.keyed = keyed;
        self.changed_at = now;
        true
    }

    fn tx_secs(&self, now: Instant) -> u64 {
        (self.keyed_for + if self.keyed { now.saturating_duration_since(self.changed_at) } else { Duration::ZERO }).as_secs()
    }

    /// `&keyed=..&keytime=..`
    fn key_pairs(&self, now: Instant) -> String {
        format!("&keyed={}&keytime={}", self.keyed as u8, now.saturating_duration_since(self.changed_at).as_secs())
    }
}

/// The start of every report.
fn head(node: &str, unix: u64, seq: u32) -> String {
    format!("{URL}?node={node}&time={unix}&seqno={seq}")
}

/// A full report: `links` are (node, linked); a node still connecting is reported as such.
pub(crate) fn link_report(node: &str, unix: u64, seq: u32, links: &[(String, bool)], uptime: Duration, talk: &Talk, now: Instant) -> String {
    let nodes: Vec<String> = links.iter().map(|(n, up)| format!("{}{n}", if *up { 'T' } else { 'C' })).collect();
    format!(
        "{}&nodes={}&apprptvers={}&apprptuptime={}&totalkerchunks=0&totalkeyups={}&totaltxtime={}&timeouts=0&totalexecdcommands=0{}",
        head(node, unix, seq),
        nodes.join(","),
        env!("CARGO_PKG_VERSION"),
        uptime.as_secs(),
        talk.keyups,
        talk.tx_secs(now),
        talk.key_pairs(now)
    )
}

pub(crate) fn key_report(node: &str, unix: u64, seq: u32, talk: &Talk, now: Instant) -> String {
    format!("{}{}", head(node, unix, seq), talk.key_pairs(now))
}

/// The hub's linked nodes and whether anyone is talking through it, from its published status.
fn observed(hub: &serde_json::Value) -> (Vec<(String, bool)>, bool) {
    let nodes = hub.get("nodes").and_then(|n| n.as_array()).cloned().unwrap_or_default();
    let links = nodes.iter().filter_map(|n| Some((n.get("node")?.as_str()?.to_string(), n.get("linked").and_then(|l| l.as_bool()).unwrap_or(false)))).collect();
    let keyed = hub.get("bridge_keyed").and_then(|k| k.as_bool()).unwrap_or(false) || nodes.iter().any(|n| n.get("keyed").and_then(|k| k.as_bool()).unwrap_or(false));
    (links, keyed)
}

fn get(url: String) {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).user_agent(USER_AGENT).build();
    if let Err(e) = agent.get(&url).call() {
        tracing::debug!(error = %e, "AllStar stats report not taken");
    }
}

/// Report hub `system` (node `node`) to the stats server until `stop`.
pub(crate) async fn task(system: String, node: String, status: crate::status::Shared, mut stop: watch::Receiver<bool>) {
    let start = Instant::now();
    let mut talk = Talk::new(start);
    let mut seq: u32 = 0;
    let mut next_full = start + Duration::from_secs(5);
    loop {
        tokio::select! {
            _ = tokio::time::sleep(LOOK) => {}
            _ = stop.changed() => break,
        }
        if *stop.borrow() {
            break;
        }
        let now = Instant::now();
        let hub = status.read().expect("status lock").systems.get(&system).map(|s| s.hub.clone()).unwrap_or_default();
        let (links, keyed) = observed(&hub);
        let unix = (crate::status::now_ms() / 1000) as u64;
        let mut urls = vec![];
        if talk.observe(keyed, now) {
            seq = seq.wrapping_add(1);
            urls.push(key_report(&node, unix, seq, &talk, now));
        }
        if now >= next_full {
            next_full = now + EVERY;
            seq = seq.wrapping_add(1);
            urls.push(link_report(&node, unix, seq, &links, now - start, &talk, now));
        }
        for u in urls {
            tokio::task::spawn_blocking(move || get(u));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_report_matches_the_stats_format() {
        let t0 = Instant::now();
        let mut talk = Talk::new(t0);
        talk.observe(true, t0 + Duration::from_secs(10));
        talk.observe(false, t0 + Duration::from_secs(13));
        let now = t0 + Duration::from_secs(20);
        let links = vec![("41002".to_string(), true), ("2000".to_string(), false)];
        let u = link_report("41001", 1_797_000_000, 7, &links, Duration::from_secs(20), &talk, now);
        assert_eq!(
            u,
            format!("https://stats.allstarlink.org/uhandler?node=41001&time=1797000000&seqno=7&nodes=T41002,C2000&apprptvers={}&apprptuptime=20&totalkerchunks=0&totalkeyups=1&totaltxtime=3&timeouts=0&totalexecdcommands=0&keyed=0&keytime=7", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn no_links_is_an_empty_list() {
        let t0 = Instant::now();
        let u = link_report("41004", 1, 1, &[], Duration::ZERO, &Talk::new(t0), t0);
        assert!(u.contains("&nodes=&apprptvers="), "{u}");
    }

    #[test]
    fn key_reports_on_each_change_only() {
        let t0 = Instant::now();
        let mut talk = Talk::new(t0);
        assert!(!talk.observe(false, t0));
        assert!(talk.observe(true, t0 + Duration::from_secs(1)));
        assert!(!talk.observe(true, t0 + Duration::from_secs(2)));
        let u = key_report("41001", 5, 2, &talk, t0 + Duration::from_secs(4));
        assert_eq!(u, "https://stats.allstarlink.org/uhandler?node=41001&time=5&seqno=2&keyed=1&keytime=3");
        assert!(talk.observe(false, t0 + Duration::from_secs(6)));
        assert_eq!((talk.keyups, talk.tx_secs(t0 + Duration::from_secs(9))), (1, 5));
    }

    #[test]
    fn reads_the_hub_status() {
        let hub = serde_json::json!({ "nodes": [ { "node": "41002", "linked": true, "keyed": false }, { "node": "2000", "linked": false } ], "bridge_keyed": false });
        assert_eq!(observed(&hub), (vec![("41002".to_string(), true), ("2000".to_string(), false)], false));
        let talking = serde_json::json!({ "nodes": [ { "node": "41002", "linked": true, "keyed": true } ] });
        assert!(observed(&talking).1);
        assert!(observed(&serde_json::json!({ "bridge_keyed": true })).1);
        assert_eq!(observed(&serde_json::Value::Null), (vec![], false));
    }
}
