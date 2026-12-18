//! OpenBridge: stateless DMRD exchange between networks, authenticated with HMAC-SHA1 over the
//! 53-byte frame. The peer-ID field carries the sender's NETWORK_ID. Packets must come from the
//! configured target address. Without BOTH_SLOTS only slot 1 is accepted (BrandMeister/DMR+
//! convention), except unit calls.

use crate::acl::AclSet;
use crate::hbp::{Dmrd, DMRD_LEN};
use crate::{DropReason, Output};
use hmac::{Hmac, Mac};
use olu_core::{CallType, Slot};
use sha1::Sha1;
use std::net::SocketAddr;

pub const HMAC_LEN: usize = 20;

/// HBLink3 keys OpenBridge HMACs with at most the first 20 bytes of the passphrase (it pads
/// shorter ones with NULs, which HMAC does anyway). A longer passphrase is cut the same way, so
/// both ends agree.
pub const PASSPHRASE_MAX: usize = 20;

#[derive(Debug, Clone)]
pub struct OpenBridgeConfig {
    pub network_id: u32,
    pub passphrase: Vec<u8>,
    pub target: SocketAddr,
    pub both_slots: bool,
    pub acls: Vec<AclSet>,
}

pub struct OpenBridge {
    cfg: OpenBridgeConfig,
}

impl OpenBridge {
    pub fn new(mut cfg: OpenBridgeConfig) -> OpenBridge {
        cfg.passphrase.truncate(PASSPHRASE_MAX);
        OpenBridge { cfg }
    }

    pub fn target(&self) -> SocketAddr {
        self.cfg.target
    }

    /// Point at a new target address (its hostname resolved differently).
    pub fn set_target(&mut self, addr: SocketAddr) {
        self.cfg.target = addr;
    }

    fn mac(&self, data: &[u8]) -> [u8; HMAC_LEN] {
        let mut m = <Hmac<Sha1> as Mac>::new_from_slice(&self.cfg.passphrase).expect("HMAC takes any key length");
        m.update(data);
        m.finalize().into_bytes().into()
    }

    /// Verify and accept an incoming datagram.
    pub fn receive(&self, data: &[u8], from: SocketAddr) -> Result<Dmrd, DropReason> {
        if from != self.cfg.target || data.len() != DMRD_LEN + HMAC_LEN || &data[..4] != b"DMRD" {
            return Err(DropReason::BadAuth);
        }
        let (frame, tag) = data.split_at(DMRD_LEN);
        let mut m = <Hmac<Sha1> as Mac>::new_from_slice(&self.cfg.passphrase).expect("any key length");
        m.update(frame);
        m.verify_slice(tag).map_err(|_| DropReason::BadAuth)?;
        let d = Dmrd::parse(frame).map_err(|_| DropReason::BadAuth)?;
        if d.slot() != Slot::One && !self.cfg.both_slots && d.call_type() != CallType::Private {
            return Err(DropReason::WrongSlot);
        }
        AclSet::check_all(&self.cfg.acls, &d)?;
        Ok(d)
    }

    /// Encode a frame for the target: NETWORK_ID in the peer field, 53 bytes, then the HMAC.
    /// Without BOTH_SLOTS the slot bit is cleared.
    pub fn send(&self, d: &Dmrd) -> Output {
        let mut f = d.clone();
        f.peer_id = self.cfg.network_id;
        if !self.cfg.both_slots {
            f.set_slot(Slot::One);
        }
        let mut b = f.encode(false);
        let tag = self.mac(&b);
        b.extend_from_slice(&tag);
        Output::Send(self.cfg.target, b)
    }
}

#[cfg(test)]
mod passphrase_tests {
    use super::*;

    #[test]
    fn long_passphrases_are_cut_to_20_bytes_like_hblink3() {
        let target: SocketAddr = "127.0.0.1:62040".parse().unwrap();
        let cfg = |p: &[u8]| OpenBridgeConfig { network_id: 1, passphrase: p.to_vec(), target, both_slots: false, acls: vec![] };
        let long = OpenBridge::new(cfg(b"abcdefghijklmnopqrstuvwx"));
        let cut = OpenBridge::new(cfg(b"abcdefghijklmnopqrst"));
        let padded = OpenBridge::new(cfg(b"abcdefghijklmnopqrst\0\0"));
        assert_eq!(long.mac(b"frame"), cut.mac(b"frame"));
        assert_eq!(padded.mac(b"frame"), cut.mac(b"frame"));
        assert_ne!(OpenBridge::new(cfg(b"abcdefghijklmnopqrsX")).mac(b"frame"), cut.mac(b"frame"));
    }
}
