//! The master role: admit members and hand out the member list.
//!
//! Peers register here and keep it alive; whenever membership changes every member gets the new
//! list. The master is a member too: its voice goes to every peer. It never sends one peer's
//! voice on to the others, because each member sends its own voice to everyone.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::acl::AclSet;
use crate::hbp::Dmrd;
use crate::ipsc::packet::*;
use crate::ipsc::peer::Voice;
use crate::ipsc::{IpscStatus, Member};
use crate::{Event, Output};

#[derive(Debug, Clone)]
pub struct IpscMasterConfig {
    pub local: Local,
    pub auth: Auth,
    pub max_peers: usize,
    /// Peer IDs that may join; empty: any with the key.
    pub allowed: Vec<u32>,
    /// A peer not heard from for this long is dropped.
    pub timeout: Duration,
    pub acls: Vec<AclSet>,
}

struct Registered {
    addr: SocketAddr,
    mode: u8,
    last: Instant,
}

pub struct IpscMaster {
    pub(crate) cfg: IpscMasterConfig,
    peers: BTreeMap<u32, Registered>,
    voice: Voice,
}

impl IpscMaster {
    pub fn new(cfg: IpscMasterConfig) -> IpscMaster {
        let voice = Voice::new(&cfg.local);
        IpscMaster { cfg, peers: BTreeMap::new(), voice }
    }

    fn send(&self, to: SocketAddr, pkt: Vec<u8>) -> Output {
        Output::Send(to, self.cfg.auth.sign(pkt))
    }

    /// The member list, to every member.
    fn list_to_all(&self) -> Vec<Output> {
        let listed: Vec<ListedPeer> = self
            .peers
            .iter()
            .filter_map(|(id, p)| match p.addr {
                SocketAddr::V4(a) => Some(ListedPeer { peer_id: *id, addr: a, mode: p.mode }),
                SocketAddr::V6(_) => None,
            })
            .collect();
        let pkt = self.cfg.auth.sign(build_peer_list_reply(&self.cfg.local, &listed));
        self.peers.values().map(|p| Output::Send(p.addr, pkt.clone())).collect()
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let Some(c) = self.cfg.auth.verify(data).and_then(parse) else { return out };
        let l = self.cfg.local;
        let known = |id: u32| self.peers.contains_key(&id);
        match c {
            Ctrl::MasterRegReq { peer_id, mode } if peer_id != l.peer_id => {
                if !self.cfg.allowed.is_empty() && !self.cfg.allowed.contains(&peer_id) {
                    out.push(Output::Event(Event::LoginRejected { peer_id, reason: "not in allowed_peers".into() }));
                    return out;
                }
                if !known(peer_id) && self.peers.len() >= self.cfg.max_peers {
                    out.push(Output::Event(Event::LoginRejected { peer_id, reason: "master full".into() }));
                    return out;
                }
                let changed = self.peers.get(&peer_id).is_none_or(|p| p.addr != from || p.mode != mode);
                let new = !known(peer_id);
                self.peers.insert(peer_id, Registered { addr: from, mode, last: now });
                out.push(self.send(from, build_master_reg_reply(&l, self.peers.len() as u16)));
                if new {
                    out.push(Output::Event(Event::PeerConnected { peer_id, callsign: String::new() }));
                }
                if changed {
                    out.extend(self.list_to_all());
                }
            }
            Ctrl::MasterAliveReq { peer_id } if known(peer_id) => {
                let p = self.peers.get_mut(&peer_id).expect("known");
                p.last = now;
                p.addr = from;
                out.push(self.send(from, build_master_alive_reply(&l)));
            }
            Ctrl::PeerListReq { peer_id } if known(peer_id) => out.extend(self.list_to_all()),
            Ctrl::PeerRegReq { peer_id } if known(peer_id) => out.push(self.send(from, build_peer_reg_reply(&l))),
            Ctrl::PeerAliveReq { peer_id } if known(peer_id) => out.push(self.send(from, build_peer_alive_reply(&l))),
            Ctrl::DeRegReq { peer_id } if known(peer_id) => {
                self.peers.remove(&peer_id);
                out.push(self.send(from, build_de_reg_reply(&l)));
                out.push(Output::Event(Event::PeerRemoved { peer_id, reason: "deregistered".into() }));
                out.extend(self.list_to_all());
            }
            Ctrl::Voice(v) if v.peer_id != l.peer_id && known(v.peer_id) => {
                if let Some(p) = self.peers.get_mut(&v.peer_id) {
                    p.last = now;
                }
                out.extend(self.voice.receive(&l, &self.cfg.acls, &v, now));
            }
            _ => {}
        }
        out
    }

    /// Call often: drops peers gone quiet and ends calls that stopped.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let (mut out, pkts) = self.voice.tick(&self.cfg.acls, now);
        out.extend(self.to_all(pkts));
        let gone: Vec<u32> = self.peers.iter().filter(|(_, p)| now.duration_since(p.last) > self.cfg.timeout).map(|(id, _)| *id).collect();
        if !gone.is_empty() {
            for id in gone {
                self.peers.remove(&id);
                out.push(Output::Event(Event::PeerRemoved { peer_id: id, reason: "keepalives stopped".into() }));
            }
            out.extend(self.list_to_all());
        }
        out
    }

    fn to_all(&self, pkts: Vec<Vec<u8>>) -> Vec<Output> {
        let mut out = Vec::new();
        for p in pkts {
            let signed = self.cfg.auth.sign(p);
            out.extend(self.peers.values().map(|r| Output::Send(r.addr, signed.clone())));
        }
        out
    }

    /// A frame from the router: to every peer.
    pub fn send_dmrd(&mut self, d: &Dmrd, now: Instant) -> Vec<Output> {
        if self.peers.is_empty() {
            return vec![];
        }
        let l = self.cfg.local;
        let pkts = self.voice.send(&l, d, now);
        self.to_all(pkts)
    }

    pub fn shutdown(&mut self) -> Vec<Output> {
        let l = self.cfg.local;
        self.peers.values().map(|p| self.send(p.addr, build_de_reg_req(&l))).collect()
    }

    pub fn status(&self) -> IpscStatus {
        IpscStatus {
            state: format!("{} peers", self.peers.len()),
            master_id: Some(self.cfg.local.peer_id),
            members: self.peers.iter().map(|(id, p)| Member { peer_id: *id, addr: p.addr, registered: true, missed: 0 }).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::burst::CallBuilder;
    use crate::ipsc::template;
    use crate::lc::Lc;
    use std::net::Ipv4Addr;

    const ME: u32 = 312_998;

    fn auth() -> Auth {
        Auth::from_hex("ABCDEF").unwrap()
    }
    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(198, 51, 100, n), 50000 + u16::from(n)))
    }
    fn peer_local(id: u32) -> Local {
        Local { peer_id: id, ts1: true, ts2: true, auth: true, master: false }
    }
    fn signed(p: Vec<u8>) -> Vec<u8> {
        auth().sign(p)
    }
    fn master(max_peers: usize, allowed: Vec<u32>) -> IpscMaster {
        IpscMaster::new(IpscMasterConfig {
            local: Local { peer_id: ME, ts1: true, ts2: true, auth: true, master: true },
            auth: auth(),
            max_peers,
            allowed,
            timeout: Duration::from_secs(100),
            acls: vec![],
        })
    }
    fn sent(out: &[Output]) -> Vec<(SocketAddr, Ctrl)> {
        out.iter()
            .filter_map(|o| match o {
                Output::Send(a, p) => Some((*a, parse(auth().verify(p).expect("signed")).expect("parses"))),
                _ => None,
            })
            .collect()
    }
    fn register(m: &mut IpscMaster, id: u32, n: u8, t: Instant) -> Vec<Output> {
        m.handle(&signed(build_master_reg_req(&peer_local(id))), addr(n), t)
    }
    fn lists(out: &[Output]) -> Vec<(SocketAddr, Vec<u32>)> {
        sent(out)
            .into_iter()
            .filter_map(|(a, c)| match c {
                Ctrl::PeerListReply { peers, .. } => Some((a, peers.iter().map(|p| p.peer_id).collect())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn registers_a_peer_and_replies() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        let out = register(&mut m, 1, 1, t);
        let s = sent(&out);
        assert_eq!(s[0], (addr(1), Ctrl::MasterRegReply { peer_id: ME, mode: m.cfg.local.mode_byte(), num_peers: 1 }));
        assert!(out.contains(&Output::Event(Event::PeerConnected { peer_id: 1, callsign: String::new() })));
        let out = sent(&m.handle(&signed(build_master_alive_req(&peer_local(1))), addr(1), t));
        assert_eq!(out, vec![(addr(1), Ctrl::MasterAliveReply { peer_id: ME })]);
        assert_eq!(m.status().members.len(), 1);
    }

    #[test]
    fn the_list_goes_to_everyone_on_join_and_leave() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        register(&mut m, 1, 1, t);
        let out = register(&mut m, 2, 2, t);
        assert_eq!(lists(&out), vec![(addr(1), vec![1, 2]), (addr(2), vec![1, 2])]);
        let out = m.handle(&signed(build_de_reg_req(&peer_local(1))), addr(1), t);
        assert!(sent(&out).contains(&(addr(1), Ctrl::DeRegReply { peer_id: ME })));
        assert_eq!(lists(&out), vec![(addr(2), vec![2])]);
        // Asked for: sent to everyone.
        let out = m.handle(&signed(build_peer_list_req(&peer_local(2))), addr(2), t);
        assert_eq!(lists(&out), vec![(addr(2), vec![2])]);
        // A registration again from the same place changes nothing.
        assert!(lists(&register(&mut m, 2, 2, t)).is_empty());
    }

    #[test]
    fn a_full_master_turns_peers_away() {
        let t = Instant::now();
        let mut m = master(1, vec![]);
        register(&mut m, 1, 1, t);
        let out = register(&mut m, 2, 2, t);
        assert!(sent(&out).is_empty());
        assert!(matches!(&out[..], [Output::Event(Event::LoginRejected { peer_id: 2, .. })]));
    }

    #[test]
    fn the_allow_list_is_enforced() {
        let t = Instant::now();
        let mut m = master(15, vec![5]);
        assert!(sent(&register(&mut m, 1, 1, t)).is_empty());
        assert!(!sent(&register(&mut m, 5, 5, t)).is_empty());
    }

    #[test]
    fn a_quiet_peer_is_removed() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        register(&mut m, 1, 1, t);
        register(&mut m, 2, 2, t);
        m.handle(&signed(build_master_alive_req(&peer_local(2))), addr(2), t + Duration::from_secs(90));
        let out = m.tick(t + Duration::from_secs(101));
        assert!(out.contains(&Output::Event(Event::PeerRemoved { peer_id: 1, reason: "keepalives stopped".into() })));
        assert_eq!(lists(&out), vec![(addr(2), vec![2])]);
    }

    #[test]
    fn voice_from_a_peer_is_received_and_not_relayed() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        register(&mut m, 1, 1, t);
        register(&mut m, 2, 2, t);
        let mut v = template::VOICE_A.to_vec();
        v[1..5].copy_from_slice(&1u32.to_be_bytes());
        let out = m.handle(&signed(v.clone()), addr(1), t);
        assert!(out.iter().all(|o| matches!(o, Output::Received(_))), "nothing sent on");
        assert_eq!(out.len(), 2);
        // Not registered: dropped.
        v[1..5].copy_from_slice(&3u32.to_be_bytes());
        assert!(m.handle(&signed(v), addr(3), t).is_empty());
    }

    #[test]
    fn own_voice_goes_to_every_peer() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        assert!(m.send_dmrd(&CallBuilder::new(Lc::new([0, 0, 0], 9, 7), 1, true, 1).header(), t).is_empty());
        register(&mut m, 1, 1, t);
        register(&mut m, 2, 2, t);
        let mut cb = CallBuilder::new(Lc::new([0, 0, 0], 9, 7), 1, true, 2);
        let to: Vec<SocketAddr> = sent(&m.send_dmrd(&cb.header(), t)).into_iter().map(|(a, _)| a).collect();
        assert_eq!(to, vec![addr(1), addr(2), addr(1), addr(2), addr(1), addr(2)]);
    }

    #[test]
    fn unknown_and_unsigned_packets_are_ignored() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        assert!(m.handle(&signed(build_master_alive_req(&peer_local(4))), addr(4), t).is_empty());
        assert!(m.handle(&build_master_reg_req(&peer_local(4)), addr(4), t).is_empty());
        assert!(m.handle(&signed(build_master_reg_req(&peer_local(ME))), addr(4), t).is_empty());
        assert!(m.status().members.is_empty());
    }

    #[test]
    fn shutdown_deregisters_every_peer() {
        let t = Instant::now();
        let mut m = master(15, vec![]);
        register(&mut m, 1, 1, t);
        register(&mut m, 2, 2, t);
        let to: Vec<SocketAddr> = sent(&m.shutdown()).into_iter().map(|(a, _)| a).collect();
        assert_eq!(to, vec![addr(1), addr(2)]);
    }
    /// Random packets of every type and length, correctly signed, from peers known and unknown:
    /// nothing panics, in either role.
    #[test]
    fn random_packets_do_no_harm() {
        use crate::ipsc::peer::{IpscPeer, IpscPeerConfig};
        let t = Instant::now();
        let mut m = master(15, vec![]);
        register(&mut m, 1, 1, t);
        let mut p = IpscPeer::new(IpscPeerConfig { local: peer_local(9), auth: auth(), master: addr(1), keepalive: Duration::from_secs(5), max_missed: 3, acls: vec![] });
        p.tick(t);
        p.handle(&signed(build_master_reg_reply(&peer_local(1), 2)), addr(1), t);
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let types = [0x05, 0x61, 0x70, 0x80, 0x81, 0x83, 0x85, 0x90, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0x9B, 0xFF];
        for i in 0..20_000u64 {
            let len = (next() % 80) as usize;
            let mut pkt: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if !pkt.is_empty() {
                pkt[0] = types[(next() % types.len() as u64) as usize];
            }
            if pkt.len() >= 5 && next() % 2 == 0 {
                pkt[1..5].copy_from_slice(&[0, 0, 0, 1 + (next() % 3) as u8]);
            }
            if pkt.len() > 30 && next() % 2 == 0 {
                pkt[30] = [0x01, 0x02, 0x0A, 0x8A][(next() % 4) as usize];
            }
            let now = t + Duration::from_millis(i * 7);
            let data = signed(pkt);
            m.handle(&data, addr(1 + (next() % 3) as u8), now);
            p.handle(&data, addr(1 + (next() % 3) as u8), now);
            if i % 100 == 0 {
                m.tick(now);
                p.tick(now);
            }
        }
    }
}
