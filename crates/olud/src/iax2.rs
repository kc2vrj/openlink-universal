//! IAX2 systems in the daemon: one task per endpoint, which may carry many calls.

use crate::bump;
use crate::pass::PassMsg;
use crate::status::Shared;
use olu_core::PcmFrame;
use crate::pages::{PagePlayer, PageRequest, PageResult, Pages, Queue};
use olu_iax2::{Endpoint, Event, Output};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Which configured address a remote hostname feeds.
#[derive(Debug, Clone, Copy)]
pub(crate) enum RemoteUse {
    Dial(usize),
    Register(usize),
    Trunk(usize),
}

/// A system with PBX trunks: its logins and the requests it takes.
pub(crate) struct PageSetup {
    /// Trunk name and the call to place through it (the number is filled in per request).
    pub trunks: Vec<(String, olu_iax2::Dial)>,
    pub rx: mpsc::Receiver<PageRequest>,
    pub pages: Pages,
    /// This system's registration with `pages`.
    pub id: u64,
}

/// Stops taking requests when the task ends, however it ends.
struct Unregister(Pages, String, u64);

impl Drop for Unregister {
    fn drop(&mut self) {
        self.0.remove(&self.1, self.2);
    }
}

/// A call placed for a request.
struct Placed {
    trunk: String,
    exten: String,
    label: String,
    player: PagePlayer,
    done: Option<tokio::sync::oneshot::Sender<PageResult>>,
}

/// Place the call for a request; if it cannot be placed, the request ends there (false).
fn place(name: &str, ep: &mut Endpoint, trunks: &[(String, olu_iax2::Dial)], placed: &mut HashMap<u16, Placed>, r: PageRequest, now: Instant) -> (bool, Vec<Output>) {
    let tried = match trunks.iter().find(|(t, _)| *t == r.trunk) {
        None => Err(format!("no trunk {}", r.trunk)),
        Some((_, d)) if matches!(d.peer, olu_iax2::Target::Addr(a) if a == crate::remote::UNRESOLVED) => Err("the PBX's address has not resolved".to_string()),
        Some((_, d)) => ep.place_call(olu_iax2::Dial { exten: r.exten.clone(), ..d.clone() }, r.ring, now),
    };
    match tried {
        Ok((call, out)) => {
            tracing::info!(system = %name, trunk = %r.trunk, exten = %r.exten, about = %r.label, "calling the PBX");
            placed.insert(call, Placed { trunk: r.trunk, exten: r.exten, label: r.label, player: PagePlayer::new(r.pcm, r.kind, r.plays, now), done: r.done });
            (true, out)
        }
        Err(why) => {
            tracing::warn!(system = %name, trunk = %r.trunk, exten = %r.exten, about = %r.label, error = %why, "call to the PBX not placed");
            if let Some(d) = r.done {
                let _ = d.send(PageResult::Failed(why));
            }
            (false, vec![])
        }
    }
}

/// Place the request occupying a destination's slot, advancing its queue if dialing fails.
fn place_waiting(name: &str, ep: &mut Endpoint, trunks: &[(String, olu_iax2::Dial)], placed: &mut HashMap<u16, Placed>, queue: &mut Queue, mut next: Option<PageRequest>, now: Instant) -> Vec<Output> {
    let mut out = vec![];
    while let Some(r) = next.take() {
        let (trunk, exten) = (r.trunk.clone(), r.exten.clone());
        let (ok, o) = place(name, ep, trunks, placed, r, now);
        out.extend(o);
        if !ok {
            next = queue.finished(&trunk, &exten);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)] // one per channel and shared handle, as in the other system tasks
pub(crate) async fn system_task(
    name: String,
    sock: crate::guard::Socket,
    mut ep: Endpoint,
    mut remotes: Vec<(RemoteUse, crate::remote::Remote)>,
    mut outbox: mpsc::Receiver<(String, PcmFrame)>,
    to_router: mpsc::Sender<PassMsg<PcmFrame>>,
    // Bridged node by node (AllStar virtual nodes): audio carries its node as the room.
    rooms: bool,
    // An AllStar hub: nodes linked to it hear each other and the bridge.
    hub: Option<crate::hub::Setup>,
    page: Option<PageSetup>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let (mut trunks, mut page_rx, _unregister) = match page {
        Some(p) => (p.trunks, Some(p.rx), Some(Unregister(p.pages, name.clone(), p.id))),
        None => (vec![], None, None),
    };
    let mut placed: HashMap<u16, Placed> = HashMap::new();
    let mut queue = Queue::default();
    // Calls placed before a restart have nothing left to play.
    for o in ep.hangup_placed("restarted", Instant::now()) {
        if let Output::Send(a, b) = o {
            let _ = sock.send_to(&b, a).await;
        }
    }
    // Bridged node by node, the hub's audio carries its node as the room.
    let hub_room = hub.as_ref().filter(|_| rooms).map(|h| h.node.clone()).unwrap_or_default();
    let mut hub = hub.map(|h| crate::hub::HubRun::new(&name, h, status.clone()));
    // Callers that were being checked when the endpoint was handed over (a restart): check
    // them again, rather than letting them time out.
    if let Some(h) = hub.as_ref() {
        for (from, src_call, node) in ep.pending_verifications() {
            for o in h.verify(&mut ep, from, src_call, node, Instant::now()) {
                if let Output::Send(a, b) = o {
                    let _ = sock.send_to(&b, a).await;
                }
            }
        }
    }
    let mut buf = vec![0u8; 4096];
    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Set on shutdown: keep running until every call is hung up, or this deadline. An AllStar
    // link says goodbye and waits up to 2 s for the far node to hang up.
    let mut stopping: Option<Instant> = None;
    loop {
        let outputs: Vec<Output> = tokio::select! {
            r = sock.recv_from(&mut buf) => match r {
                Ok((n, from)) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    ep.handle(&buf[..n], from, Instant::now())
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some((room, f)) = outbox.recv(), if stopping.is_none() => {
                match hub.as_mut() {
                    // Mixed for each linked node on the next tick (DTMF goes to all at once).
                    Some(h) if f.dtmf.is_none() => {
                        h.heard(crate::hub::BRIDGE, &f, Instant::now());
                        vec![]
                    }
                    _ => {
                        let node = (rooms && !room.is_empty()).then_some(room.as_str());
                        ep.send_frame_to(node, &f, Instant::now())
                    }
                }
            }
            Some(r) = async { match page_rx.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await } }, if stopping.is_none() => {
                let next = queue.push(r);
                place_waiting(&name, &mut ep, &trunks, &mut placed, &mut queue, next, Instant::now())
            }
            i = async { match hub.as_mut() { Some(h) => h.next().await, None => std::future::pending().await } }, if stopping.is_none() => {
                hub.as_mut().expect("a hub").input(&mut ep, i, Instant::now())
            }
            _ = ticker.tick() => {
                for (u, rx) in &mut remotes {
                    if rx.has_changed().unwrap_or(false) {
                        if let Some(a) = *rx.borrow_and_update() {
                            match *u {
                                RemoteUse::Dial(i) => ep.set_dial_addr(i, a),
                                RemoteUse::Register(i) => ep.set_register_server(i, a),
                                RemoteUse::Trunk(i) => trunks[i].1.peer = olu_iax2::Target::Addr(a),
                            }
                        }
                    }
                }
                let now = Instant::now();
                let mut out = ep.tick(now);
                let calls: Vec<u16> = placed.keys().copied().collect();
                for call in calls {
                    let p = placed.get_mut(&call).expect("listed");
                    for f in p.player.next_frames(now) {
                        out.extend(ep.send_frame_on(call, &f, now));
                    }
                    if p.player.done(now) {
                        out.extend(ep.hangup(call, "played", now));
                    }
                }
                if let Some(h) = hub.as_mut() {
                    let (o, to_bridge, st) = h.tick(&mut ep, now);
                    out.extend(o);
                    for frame in to_bridge {
                        if to_router.try_send(PassMsg { system: name.clone(), room: hub_room.clone(), frame }).is_err() {
                            bump(&status, &name, |s| s.dropped_queue_full += 1);
                        }
                    }
                    if let Some(v) = st {
                        bump(&status, &name, |s| s.hub = v);
                    }
                }
                out
            }
            r = shutdown.changed(), if stopping.is_none() => {
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                let h = crate::handover::of(&status);
                if h.keep(&name) {
                    tracing::info!(system = %name, "handed over to the restarted system");
                    h.put(&name, (sock, ep));
                    return;
                }
                if h.exiting() {
                    // No HANGUP: an AllStar node takes one as a deliberate disconnect and does
                    // not redial its permanent link; a call that goes quiet it redials.
                    tracing::info!(system = %name, "stopped");
                    return;
                }
                stopping = Some(Instant::now() + Duration::from_secs(3));
                ep.shutdown(Instant::now())
            }
        };
        let had_outputs = !outputs.is_empty();
        let mut outputs: std::collections::VecDeque<Output> = outputs.into();
        while let Some(o) = outputs.pop_front() {
            match o {
                // Only asked for with `verify_callers`, which hubs set.
                Output::Verify { from, src_call, node } => match hub.as_ref() {
                    Some(h) => outputs.extend(h.verify(&mut ep, from, src_call, node, Instant::now())),
                    None => outputs.extend(ep.verified(from, src_call, Err("not a hub".into()), Instant::now())),
                },
                // A remote whose name has not resolved yet.
                Output::Send(a, _) if a == crate::remote::UNRESOLVED => {}
                Output::Send(a, b) => {
                    if sock.send_to(&b, a).await.is_ok() {
                        bump(&status, &name, |s| s.tx_packets += 1);
                    }
                }
                Output::Received(frame) if hub.is_some() && frame.dtmf.is_none() => {
                    let src = frame.src.clone();
                    hub.as_mut().expect("a hub").heard(&src, &frame, Instant::now());
                }
                Output::Received(frame) => {
                    let room = if rooms { frame.dst.clone() } else { String::new() };
                    if to_router.try_send(PassMsg { system: name.clone(), room, frame }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(Event::Text { remote, text }) if hub.is_some() && crate::hub::is_hub_text(&text) => {
                    if let Some(o) = hub.as_mut().expect("a hub").text(&mut ep, &remote, &text, Instant::now()) {
                        outputs.extend(o);
                    }
                }
                Output::Event(Event::CallUp { call, .. }) if placed.contains_key(&call) => {
                    tracing::info!(system = %name, call, "the PBX answered");
                    placed.get_mut(&call).expect("present").player.answered(Instant::now());
                }
                Output::Event(Event::CallDown { call, reason, .. }) if placed.contains_key(&call) => {
                    let mut p = placed.remove(&call).expect("present");
                    p.player.far_hangup();
                    let result = if p.player.was_answered() { PageResult::Answered } else { PageResult::unanswered(&reason) };
                    tracing::info!(system = %name, trunk = %p.trunk, exten = %p.exten, about = %p.label, result = %result.as_str(), "call to the PBX ended");
                    if let Some(d) = p.done.take() {
                        let _ = d.send(result);
                    }
                    let next = queue.finished(&p.trunk, &p.exten);
                    outputs.extend(place_waiting(&name, &mut ep, &trunks, &mut placed, &mut queue, next, Instant::now()));
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => match &e {
                    Event::Rejected { .. } | Event::RegistrationFailed { .. } => tracing::warn!(system = %name, event = ?e),
                    _ => tracing::info!(system = %name, event = ?e),
                },
            }
        }
        if let Some(deadline) = stopping {
            if ep.is_idle() || Instant::now() >= deadline {
                tracing::info!(system = %name, "stopped");
                return;
            }
        }
        if had_outputs {
            let calls = ep.calls();
            let up = calls.iter().filter(|c| c.state == olu_iax2::CallState::Up).count();
            let mut state = if up == 0 { "idle".to_string() } else { format!("{up} call(s) up") };
            let regs = ep.registrations();
            if !regs.is_empty() {
                let ok = regs.iter().filter(|r| r.registered).count();
                state.push_str(&format!(", registered {ok}/{}", regs.len()));
            }
            let peers = ep.registered_peers(Instant::now()).len();
            if peers > 0 {
                state.push_str(&format!(", {peers} peer(s) registered"));
            }
            let clients = serde_json::to_value(&calls).unwrap_or_default();
            bump(&status, &name, |s| {
                s.state = state;
                s.clients = clients;
            });
        }
    }
}
