//! Subscriber and talkgroup ACLs applied to DMRD traffic (global, then per system).

use crate::hbp::Dmrd;
use olu_core::{Acl, Slot};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AclSet {
    pub subscriber: Acl,
    pub tg_ts1: Acl,
    pub tg_ts2: Acl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    SubscriberAcl,
    TalkgroupAcl,
    WrongSlot,
    BadAuth,
    NotRegistered,
}

impl Default for AclSet {
    fn default() -> AclSet {
        let all = Acl::permit_all(olu_core::DMR_ID_MAX);
        AclSet { subscriber: all.clone(), tg_ts1: all.clone(), tg_ts2: all }
    }
}

impl AclSet {
    /// Check source and destination. TG ACLs apply to group and private calls alike.
    pub fn check(&self, d: &Dmrd) -> Result<(), DropReason> {
        if !self.subscriber.check(d.src) {
            return Err(DropReason::SubscriberAcl);
        }
        let tg = match d.slot() {
            Slot::One => &self.tg_ts1,
            Slot::Two => &self.tg_ts2,
        };
        if !tg.check(d.dst) {
            return Err(DropReason::TalkgroupAcl);
        }
        Ok(())
    }

    /// Check a list of ACL sets (e.g. global then system); the first failure wins.
    pub fn check_all(sets: &[AclSet], d: &Dmrd) -> Result<(), DropReason> {
        sets.iter().try_for_each(|s| s.check(d))
    }
}
