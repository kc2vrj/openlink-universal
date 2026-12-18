//! The peer role: join an IPSC network through its master, then link with every member.
//!
//! The peer registers with the master and keeps it alive, asks it for the member list, then
//! registers with and keeps alive each member. Its voice goes to the master and every listed
//! member; voice is taken from the master and listed members.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::acl::AclSet;
use crate::hbp::Dmrd;
use crate::ipsc::packet::*;
use crate::ipsc::voice::{Inbound, Outbound};
use crate::ipsc::{IpscStatus, Member};
use crate::{Event, Output};

#[derive(Debug, Clone)]
pub struct IpscPeerConfig {
    pub local: Local,
    pub auth: Auth,
    pub master: SocketAddr,
    /// How often registrations and keepalives go out.
    pub keepalive: Duration,
    /// Keepalives in a row left unanswered before the master or a member is dropped.
    pub max_missed: u32,
    pub acls: Vec<AclSet>,
}

/// A link to the master or a member.
#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub(crate) addr: SocketAddr,
    pub(crate) registered: bool,
    pub(crate) outstanding: bool,
    pub(crate) missed: u32,
}

impl Link {
    pub(crate) fn new(addr: SocketAddr) -> Link {
        Link { addr, registered: false, outstanding: false, missed: 0 }
    }
    /// It answered: nothing is outstanding.
    pub(crate) fn heard(&mut self) {
        self.outstanding = false;
        self.missed = 0;
    }
    /// A keepalive is due: count one missed if the last went unanswered. True when it has now
    /// missed too many.
    pub(crate) fn due(&mut self, max_missed: u32) -> bool {
        if self.outstanding {
            self.missed += 1;
        }
        self.outstanding = true;
        self.missed >= max_missed
    }
}

/// Voice in and out for one IPSC system, shared by both roles.
pub(crate) struct Voice {
    pub(crate) inbound: Inbound,
    pub(crate) outbound: Outbound,
}

impl Voice {
    pub(crate) fn new(local: &Local) -> Voice {
        Voice { inbound: Inbound::new(1), outbound: Outbound::new(local.peer_id) }
    }

    /// Voice from a member, as frames for the router: slots this end does not link are dropped.
    pub(crate) fn receive(&mut self, local: &Local, acls: &[AclSet], v: &VoicePkt, now: Instant) -> Vec<Output> {
        if !(if v.slot2 { local.ts2 } else { local.ts1 }) {
            return vec![];
        }
        self.inbound.packet(v, now).into_iter().filter(|d| AclSet::check_all(acls, d).is_ok()).map(Output::Received).collect()
    }

    /// A frame from the router, as packets (unsigned) for every member.
    pub(crate) fn send(&mut self, local: &Local, d: &Dmrd, now: Instant) -> Vec<Vec<u8>> {
        let slot2 = d.slot() == olu_core::Slot::Two;
        if !(if slot2 { local.ts2 } else { local.ts1 }) {
            return vec![];
        }
        self.outbound.frame(d, now)
    }

    /// Calls ended by silence, both ways.
    pub(crate) fn tick(&mut self, acls: &[AclSet], now: Instant) -> (Vec<Output>, Vec<Vec<u8>>) {
        let inb = self.inbound.tick(now).into_iter().filter(|d| AclSet::check_all(acls, d).is_ok()).map(Output::Received).collect();
        (inb, self.outbound.tick(now))
    }
}

pub struct IpscPeer {
    pub(crate) cfg: IpscPeerConfig,
    master_id: Option<u32>,
    master: Link,
    list_received: bool,
    members: BTreeMap<u32, Link>,
    next_due: Option<Instant>,
    voice: Voice,
}

impl IpscPeer {
    pub fn new(cfg: IpscPeerConfig) -> IpscPeer {
        let master = Link::new(cfg.master);
        let voice = Voice::new(&cfg.local);
        IpscPeer { cfg, master_id: None, master, list_received: false, members: BTreeMap::new(), next_due: None, voice }
    }

    fn send(&self, to: SocketAddr, pkt: Vec<u8>) -> Output {
        Output::Send(to, self.cfg.auth.sign(pkt))
    }

    fn linked(&self) -> bool {
        self.master_id.is_some()
    }

    fn lose(&mut self, reason: &str, out: &mut Vec<Output>) {
        if self.master_id.take().is_some() {
            out.push(Output::Event(Event::UplinkLost { reason: reason.into() }));
        }
        self.master = Link::new(self.cfg.master);
        self.members.clear();
        self.list_received = false;
    }

    /// Point at a new master address (its hostname resolved differently): start over there.
    pub fn set_master(&mut self, addr: SocketAddr) -> Vec<Output> {
        let mut out = Vec::new();
        if addr != self.cfg.master {
            self.cfg.master = addr;
            self.lose("master address changed", &mut out);
            self.next_due = None;
        }
        out
    }

    /// Call often (every half second or so): sends registrations and keepalives when due and
    /// ends calls that went quiet.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let (mut out, pkts) = self.voice.tick(&self.cfg.acls, now);
        out.extend(self.to_all(pkts));
        if self.next_due.is_some_and(|d| now < d) {
            return out;
        }
        self.next_due = Some(now + self.cfg.keepalive);
        let l = self.cfg.local;
        if !self.linked() {
            out.push(self.send(self.cfg.master, build_master_reg_req(&l)));
            return out;
        }
        if self.master.due(self.cfg.max_missed) {
            self.lose("keepalives unanswered", &mut out);
            out.push(self.send(self.cfg.master, build_master_reg_req(&l)));
            return out;
        }
        out.push(self.send(self.cfg.master, build_master_alive_req(&l)));
        if !self.list_received {
            out.push(self.send(self.cfg.master, build_peer_list_req(&l)));
        }
        let max = self.cfg.max_missed;
        let mut sends = Vec::new();
        for (id, m) in self.members.iter_mut() {
            if m.registered {
                if m.due(max) {
                    *m = Link::new(m.addr);
                    out.push(Output::Event(Event::PeerRemoved { peer_id: *id, reason: "keepalives unanswered".into() }));
                    sends.push((m.addr, build_peer_reg_req(&l)));
                } else {
                    sends.push((m.addr, build_peer_alive_req(&l)));
                }
            } else {
                sends.push((m.addr, build_peer_reg_req(&l)));
            }
        }
        out.extend(sends.into_iter().map(|(a, p)| self.send(a, p)));
        out
    }

    fn to_all(&self, pkts: Vec<Vec<u8>>) -> Vec<Output> {
        if !self.linked() {
            return vec![];
        }
        let mut out = Vec::new();
        for p in pkts {
            let signed = self.cfg.auth.sign(p);
            out.push(Output::Send(self.cfg.master, signed.clone()));
            out.extend(self.members.values().map(|m| Output::Send(m.addr, signed.clone())));
        }
        out
    }

    fn take_list(&mut self, peers: Vec<ListedPeer>, out: &mut Vec<Output>) {
        let l = self.cfg.local;
        let listed: Vec<ListedPeer> = peers.into_iter().filter(|p| p.peer_id != l.peer_id && Some(p.peer_id) != self.master_id).collect();
        let gone: Vec<u32> = self.members.keys().filter(|id| !listed.iter().any(|p| p.peer_id == **id)).copied().collect();
        for id in gone {
            self.members.remove(&id);
            out.push(Output::Event(Event::PeerRemoved { peer_id: id, reason: "no longer listed by the master".into() }));
        }
        for p in listed {
            let addr = SocketAddr::V4(p.addr);
            let m = self.members.entry(p.peer_id).or_insert_with(|| Link::new(addr));
            if m.addr != addr {
                *m = Link::new(addr);
            }
            if !m.registered {
                out.push(Output::Send(addr, self.cfg.auth.sign(build_peer_reg_req(&l))));
            }
        }
        self.list_received = true;
    }

    pub fn handle(&mut self, data: &[u8], from: SocketAddr, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let Some(c) = self.cfg.auth.verify(data).and_then(parse) else { return out };
        let l = self.cfg.local;
        let from_master = from == self.cfg.master;
        match c {
            Ctrl::MasterRegReply { peer_id, .. } if from_master && peer_id != l.peer_id => {
                if self.master_id.is_none() {
                    out.push(Output::Event(Event::UplinkConnected));
                    out.push(self.send(self.cfg.master, build_peer_list_req(&l)));
                }
                self.master_id = Some(peer_id);
                self.master.registered = true;
                self.master.heard();
            }
            Ctrl::MasterAliveReply { peer_id } if Some(peer_id) == self.master_id => self.master.heard(),
            Ctrl::PeerListReply { peer_id, peers } if Some(peer_id) == self.master_id => self.take_list(peers, &mut out),
            Ctrl::PeerRegReq { peer_id } | Ctrl::PeerAliveReq { peer_id } if peer_id != l.peer_id && self.linked() => {
                let reply = if matches!(c, Ctrl::PeerRegReq { .. }) { build_peer_reg_reply(&l) } else { build_peer_alive_reply(&l) };
                match self.members.get_mut(&peer_id) {
                    Some(m) => {
                        m.addr = from;
                        out.push(self.send(from, reply));
                    }
                    // Not listed yet: the master's list is out of date.
                    None => out.push(self.send(self.cfg.master, build_peer_list_req(&l))),
                }
            }
            Ctrl::PeerRegReply { peer_id } => {
                if let Some(m) = self.members.get_mut(&peer_id) {
                    m.heard();
                    if !m.registered {
                        m.registered = true;
                        out.push(Output::Event(Event::PeerConnected { peer_id, callsign: String::new() }));
                    }
                }
            }
            Ctrl::PeerAliveReply { peer_id } => {
                if let Some(m) = self.members.get_mut(&peer_id) {
                    m.heard();
                }
            }
            Ctrl::DeRegReq { peer_id } if Some(peer_id) == self.master_id => {
                out.push(self.send(from, build_de_reg_reply(&l)));
                self.lose("the master deregistered us", &mut out);
                self.next_due = None;
            }
            Ctrl::DeRegReq { peer_id } if self.members.remove(&peer_id).is_some() => {
                out.push(self.send(from, build_de_reg_reply(&l)));
                out.push(Output::Event(Event::PeerRemoved { peer_id, reason: "deregistered".into() }));
            }
            Ctrl::Voice(v) if v.peer_id != l.peer_id && (Some(v.peer_id) == self.master_id || self.members.contains_key(&v.peer_id)) => {
                out.extend(self.voice.receive(&l, &self.cfg.acls, &v, now));
            }
            _ => {}
        }
        out
    }

    /// A frame from the router: to the master and every member.
    pub fn send_dmrd(&mut self, d: &Dmrd, now: Instant) -> Vec<Output> {
        if !self.linked() {
            return vec![];
        }
        let l = self.cfg.local;
        let pkts = self.voice.send(&l, d, now);
        self.to_all(pkts)
    }

    /// Leaving: deregister with the master and every member.
    pub fn shutdown(&mut self) -> Vec<Output> {
        let l = self.cfg.local;
        let mut to = vec![self.cfg.master];
        to.extend(self.members.values().map(|m| m.addr));
        to.into_iter().map(|a| self.send(a, build_de_reg_req(&l))).collect()
    }

    pub fn status(&self) -> IpscStatus {
        IpscStatus {
            state: if self.linked() { "linked".into() } else { "registering".into() },
            master_id: self.master_id,
            members: self.members.iter().map(|(id, m)| Member { peer_id: *id, addr: m.addr, registered: m.registered, missed: m.missed }).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::burst::CallBuilder;
    use crate::ipsc::template;
    use crate::lc::Lc;
    use std::net::{Ipv4Addr, SocketAddrV4};

    const KEY: &str = "1A2B3C";
    const MASTER_ID: u32 = 900;
    const ME: u32 = 312_999;

    fn master_addr() -> SocketAddr {
        "203.0.113.1:50000".parse().unwrap()
    }
    fn member_addr(n: u8) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(198, 51, 100, n), 50000))
    }
    fn auth() -> Auth {
        Auth::from_hex(KEY).unwrap()
    }
    fn them(id: u32) -> Local {
        Local { peer_id: id, ts1: true, ts2: true, auth: true, master: id == MASTER_ID }
    }
    fn signed(p: Vec<u8>) -> Vec<u8> {
        auth().sign(p)
    }
    fn peer() -> IpscPeer {
        IpscPeer::new(IpscPeerConfig {
            local: Local { peer_id: ME, ts1: true, ts2: true, auth: true, master: false },
            auth: auth(),
            master: master_addr(),
            keepalive: Duration::from_secs(5),
            max_missed: 3,
            acls: vec![],
        })
    }
    /// What was sent, to whom, read back.
    fn sent(out: &[Output]) -> Vec<(SocketAddr, Ctrl)> {
        out.iter()
            .filter_map(|o| match o {
                Output::Send(a, p) => Some((*a, parse(auth().verify(p).expect("signed")).expect("parses"))),
                _ => None,
            })
            .collect()
    }
    fn received(out: &[Output]) -> Vec<Dmrd> {
        out.iter().filter_map(|o| if let Output::Received(d) = o { Some(d.clone()) } else { None }).collect()
    }
    fn listed(id: u32, n: u8) -> ListedPeer {
        let SocketAddr::V4(a) = member_addr(n) else { unreachable!() };
        ListedPeer { peer_id: id, addr: a, mode: 0x6a }
    }
    fn me_listed() -> ListedPeer {
        ListedPeer { peer_id: ME, addr: SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 50001), mode: 0x6a }
    }

    /// Registered with the master, which lists members 1 and 2.
    fn joined(t: Instant) -> IpscPeer {
        let mut p = peer();
        p.tick(t);
        p.handle(&signed(build_master_reg_reply(&them(MASTER_ID), 3)), master_addr(), t);
        p.handle(&signed(build_peer_list_reply(&them(MASTER_ID), &[listed(1, 1), me_listed(), listed(2, 2)])), master_addr(), t);
        p
    }

    fn voice_from(id: u32, tpl: &[u8]) -> Vec<u8> {
        let mut v = tpl.to_vec();
        v[1..5].copy_from_slice(&id.to_be_bytes());
        signed(v)
    }

    #[test]
    fn registers_then_keeps_the_master_alive() {
        let t = Instant::now();
        let mut p = peer();
        let out = sent(&p.tick(t));
        assert_eq!(out, vec![(master_addr(), Ctrl::MasterRegReq { peer_id: ME, mode: p.cfg.local.mode_byte() })]);
        assert!(sent(&p.tick(t + Duration::from_millis(500))).is_empty(), "nothing until the next keepalive is due");
        let out = p.handle(&signed(build_master_reg_reply(&them(MASTER_ID), 0)), master_addr(), t);
        assert!(out.contains(&Output::Event(Event::UplinkConnected)));
        assert_eq!(p.status().master_id, Some(MASTER_ID));
        let out = sent(&p.tick(t + Duration::from_secs(5)));
        assert!(out.contains(&(master_addr(), Ctrl::MasterAliveReq { peer_id: ME })));
    }

    #[test]
    fn asks_for_the_list_and_links_with_every_member() {
        let t = Instant::now();
        let mut p = peer();
        p.tick(t);
        let out = sent(&p.handle(&signed(build_master_reg_reply(&them(MASTER_ID), 3)), master_addr(), t));
        assert!(out.contains(&(master_addr(), Ctrl::PeerListReq { peer_id: ME })));
        let out = sent(&p.handle(&signed(build_peer_list_reply(&them(MASTER_ID), &[listed(1, 1), me_listed(), listed(2, 2)])), master_addr(), t));
        assert_eq!(out, vec![(member_addr(1), Ctrl::PeerRegReq { peer_id: ME }), (member_addr(2), Ctrl::PeerRegReq { peer_id: ME })]);
        let out = p.handle(&signed(build_peer_reg_reply(&them(1))), member_addr(1), t);
        assert!(out.contains(&Output::Event(Event::PeerConnected { peer_id: 1, callsign: String::new() })));
        let st = p.status();
        assert_eq!(st.members.iter().map(|m| (m.peer_id, m.registered)).collect::<Vec<_>>(), vec![(1, true), (2, false)]);
        // Next round: keepalive to the registered member, registration again to the other.
        let out = sent(&p.tick(t + Duration::from_secs(5)));
        assert!(out.contains(&(member_addr(1), Ctrl::PeerAliveReq { peer_id: ME })));
        assert!(out.contains(&(member_addr(2), Ctrl::PeerRegReq { peer_id: ME })));
    }

    #[test]
    fn answers_members() {
        let t = Instant::now();
        let mut p = joined(t);
        let out = sent(&p.handle(&signed(build_peer_reg_req(&them(2))), member_addr(2), t));
        assert_eq!(out, vec![(member_addr(2), Ctrl::PeerRegReply { peer_id: ME })]);
        let out = sent(&p.handle(&signed(build_peer_alive_req(&them(2))), member_addr(2), t));
        assert_eq!(out, vec![(member_addr(2), Ctrl::PeerAliveReply { peer_id: ME })]);
        // Someone the master has not listed yet: ask the master for the list.
        let out = sent(&p.handle(&signed(build_peer_reg_req(&them(3))), member_addr(3), t));
        assert_eq!(out, vec![(master_addr(), Ctrl::PeerListReq { peer_id: ME })]);
    }

    #[test]
    fn losing_the_master_starts_over() {
        let t = Instant::now();
        let mut p = joined(t);
        let mut lost = false;
        for i in 1..=4 {
            let out = p.tick(t + Duration::from_secs(5 * i));
            lost |= out.contains(&Output::Event(Event::UplinkLost { reason: "keepalives unanswered".into() }));
            if lost {
                assert!(sent(&out).contains(&(master_addr(), Ctrl::MasterRegReq { peer_id: ME, mode: p.cfg.local.mode_byte() })));
                break;
            }
        }
        assert!(lost);
        assert!(p.status().members.is_empty());
        assert_eq!(p.status().master_id, None);
    }

    #[test]
    fn voice_from_members_and_master_is_received() {
        let t = Instant::now();
        let mut p = joined(t);
        let out = received(&p.handle(&voice_from(2, template::VOICE_A), member_addr(2), t));
        assert_eq!(out.len(), 2, "header and burst");
        assert_eq!(out[1].peer_id, 2);
        let out = received(&p.handle(&voice_from(MASTER_ID, template::VOICE_A), master_addr(), t));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn voice_from_an_unlisted_sender_is_dropped() {
        let t = Instant::now();
        let mut p = joined(t);
        assert!(p.handle(&voice_from(77, template::VOICE_A), member_addr(9), t).is_empty());
    }

    #[test]
    fn bad_hash_is_dropped() {
        let t = Instant::now();
        let mut p = joined(t);
        let mut v = voice_from(2, template::VOICE_A);
        v[40] ^= 1;
        assert!(p.handle(&v, member_addr(2), t).is_empty());
        assert!(p.handle(template::VOICE_A, member_addr(2), t).is_empty(), "unsigned");
        let other = Auth::from_hex("FFFF").unwrap().sign(build_peer_alive_req(&them(2)));
        assert!(p.handle(&other, member_addr(2), t).is_empty());
    }

    #[test]
    fn own_id_is_dropped() {
        let t = Instant::now();
        let mut p = joined(t);
        assert!(p.handle(&voice_from(ME, template::VOICE_A), member_addr(2), t).is_empty());
        assert!(p.handle(&signed(build_peer_reg_req(&them(ME))), member_addr(2), t).is_empty());
    }

    #[test]
    fn a_silent_member_does_not_stop_voice() {
        let t = Instant::now();
        let mut p = joined(t);
        p.handle(&signed(build_peer_reg_reply(&them(1))), member_addr(1), t);
        // Member 2 never answers; member 1 keeps answering.
        for i in 1..=6 {
            let now = t + Duration::from_secs(5 * i);
            p.tick(now);
            p.handle(&signed(build_master_alive_reply(&them(MASTER_ID))), master_addr(), now);
            p.handle(&signed(build_peer_alive_reply(&them(1))), member_addr(1), now);
        }
        let st = p.status();
        assert_eq!(st.state, "linked");
        assert_eq!(st.members.iter().map(|m| (m.peer_id, m.registered)).collect::<Vec<_>>(), vec![(1, true), (2, false)]);
        let lc = Lc::new([0, 0, 0], 9, 1234567);
        let mut cb = CallBuilder::new(lc, 1, false, 5);
        let to: Vec<SocketAddr> = sent(&p.send_dmrd(&cb.header(), t)).into_iter().map(|(a, _)| a).collect();
        assert_eq!(to.len(), 3 * 3, "three headers each to the master and both members");
        assert!(to.contains(&member_addr(2)), "an unanswering member is still sent voice: it may hear us");
    }

    #[test]
    fn voice_goes_to_master_and_members_only_when_linked() {
        let t = Instant::now();
        let mut cb = CallBuilder::new(Lc::new([0, 0, 0], 9, 1234567), 1, true, 5);
        let mut p = peer();
        assert!(p.send_dmrd(&cb.header(), t).is_empty(), "not registered yet");
        let mut p = joined(t);
        let out = sent(&p.send_dmrd(&cb.voice(&[[0; 9]; 3]), t));
        assert_eq!(out.len(), 4 * 3, "headers and the burst, to three places");
        assert!(out.iter().all(|(_, c)| matches!(c, Ctrl::Voice(v) if v.peer_id == ME && v.slot2)));
    }

    #[test]
    fn unlinked_slot_is_neither_sent_nor_received() {
        let t = Instant::now();
        let mut p = peer();
        p.cfg.local.ts1 = false;
        p.tick(t);
        p.handle(&signed(build_master_reg_reply(&them(MASTER_ID), 0)), master_addr(), t);
        let mut cb = CallBuilder::new(Lc::new([0, 0, 0], 9, 1234567), 1, false, 5);
        assert!(p.send_dmrd(&cb.header(), t).is_empty());
        let mut ts1 = template::VOICE_A.to_vec();
        ts1[17] &= !0x20;
        assert!(received(&p.handle(&voice_from(MASTER_ID, &ts1), master_addr(), t)).is_empty());
    }

    #[test]
    fn shutdown_deregisters_everywhere() {
        let t = Instant::now();
        let mut p = joined(t);
        let to: Vec<SocketAddr> = sent(&p.shutdown()).into_iter().filter(|(_, c)| matches!(c, Ctrl::DeRegReq { .. })).map(|(a, _)| a).collect();
        assert_eq!(to, vec![master_addr(), member_addr(1), member_addr(2)]);
    }

    #[test]
    fn a_new_master_address_starts_over() {
        let t = Instant::now();
        let mut p = joined(t);
        let other: SocketAddr = "203.0.113.2:50000".parse().unwrap();
        assert!(p.set_master(other).contains(&Output::Event(Event::UplinkLost { reason: "master address changed".into() })));
        assert!(sent(&p.tick(t)).contains(&(other, Ctrl::MasterRegReq { peer_id: ME, mode: p.cfg.local.mode_byte() })));
    }
}
