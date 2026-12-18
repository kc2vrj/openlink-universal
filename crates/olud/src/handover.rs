//! Keeping live links across an engine restart.
//!
//! A change to `[global]` or `[codecs]` stops every system and starts them again (other changes
//! restart only the systems they touch, see `engine`). A system whose own
//! settings (and the `[global]` ones) did not change hands its socket and protocol state to its
//! successor instead of saying goodbye: linked D-STAR and M17 stations, reflector links and
//! AllStar calls carry on as if nothing happened.
//!
//! When olud itself stops, reflectors and IAX2 systems leave without a goodbye: linked hotspots
//! and AllStar nodes see the link go quiet, which their reconnect logic treats as a network
//! fault and retries, where a goodbye would be taken as a deliberate disconnect.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

#[derive(Default)]
pub struct Handover {
    /// Systems to hand over at the coming stop.
    plan: Mutex<HashSet<String>>,
    /// What stopped systems left for their successors.
    store: Mutex<HashMap<String, Box<dyn Any + Send>>>,
    /// Set when olud is stopping for good.
    exiting: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Handover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("handover::Handover")
    }
}

fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

impl Handover {
    /// Before stopping the engine to apply `new`: the enabled systems whose settings are the
    /// same in both, if `[global]` is the same too.
    pub fn plan(&self, old: &olu_config::Config, new: &olu_config::Config) {
        let mut p = self.plan.lock().expect("handover plan");
        p.clear();
        if json(&old.global) != json(&new.global) {
            return;
        }
        for s in old.systems.iter().filter(|s| s.enabled) {
            if new.systems.iter().any(|n| n.name == s.name && json(n) == json(s)) {
                p.insert(s.name.clone());
            }
        }
    }

    /// Whether a stopping system should hand over rather than say goodbye.
    pub fn keep(&self, name: &str) -> bool {
        self.plan.lock().expect("handover plan").contains(name)
    }

    /// A stopping system leaves its socket and state.
    pub fn put<T: Any + Send>(&self, name: &str, v: T) {
        self.store.lock().expect("handover store").insert(name.to_string(), Box::new(v));
    }

    /// A starting system takes what its predecessor left, if it is of the right kind.
    pub fn take<T: Any + Send>(&self, name: &str) -> Option<T> {
        let b = self.store.lock().expect("handover store").remove(name)?;
        b.downcast::<T>().ok().map(|b| *b)
    }

    /// After a start (or a failed one): drop the plan and anything not taken.
    pub fn finish(&self) {
        self.plan.lock().expect("handover plan").clear();
        self.store.lock().expect("handover store").clear();
    }

    pub fn set_exiting(&self) {
        self.exiting.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// olud is stopping for good: leave quietly (see the module documentation).
    pub fn exiting(&self) -> bool {
        self.exiting.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The shared handover of a running daemon.
pub(crate) fn of(status: &crate::status::Shared) -> std::sync::Arc<Handover> {
    status.read().expect("status lock").handover.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unchanged_systems_are_kept() {
        let base = "version = 1\n[[system]]\nname = \"A\"\nmode = \"m17-reflector\"\nlisten = \"127.0.0.1:0\"\ncallsign = \"M17-AAA\"\nmodules = \"ABC\"\n\n[[system]]\nname = \"B\"\nmode = \"m17-reflector\"\nlisten = \"127.0.0.1:0\"\ncallsign = \"M17-BBB\"\nmodules = \"ABC\"\n";
        let old = olu_config::Config::from_toml(base).unwrap();
        let new = olu_config::Config::from_toml(&base.replace("M17-BBB", "M17-CCC")).unwrap();
        let h = Handover::default();
        h.plan(&old, &new);
        assert!(h.keep("A") && !h.keep("B"));
        h.put("A", 7u32);
        assert_eq!(h.take::<String>("A"), None, "wrong kind is not handed over");
        h.put("A", 7u32);
        assert_eq!(h.take::<u32>("A"), Some(7));
        h.finish();
        assert!(!h.keep("A"));
        // A [global] change hands nothing over.
        let g = olu_config::Config::from_toml(&base.replace("version = 1\n", "version = 1\n[global]\nmax_pps_per_source = 5\n")).unwrap();
        h.plan(&old, &g);
        assert!(!h.keep("A"));
    }
}
