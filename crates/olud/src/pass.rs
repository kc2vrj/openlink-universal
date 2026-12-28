//! Same-mode bridge routing in the daemon, shared by every passthrough protocol.

use crate::status::{now_ms, LastHeard, Shared};
use olu_core::BridgeFrame;
use olu_router::bridge::{BridgeEvent, BridgeRouter};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub(crate) struct PassMsg<F> {
    pub system: String,
    pub room: String,
    pub frame: F,
}

pub(crate) type Outbox<F> = mpsc::Sender<(String, F)>;

/// Changes to a running router.
pub(crate) enum Ctl<F> {
    /// A system (or cross bridge leg) joins, with the outbox its frames go to.
    Add(String, Outbox<F>),
    Remove(String),
    /// New bridges (calls on unchanged ones carry on).
    Specs(Vec<olu_router::bridge::BridgeSpec>),
}

pub(crate) async fn router_task<F: BridgeFrame + Send + 'static>(
    protocol: &'static str,
    mut router: BridgeRouter,
    mut rx: mpsc::Receiver<PassMsg<F>>,
    mut ctl: mpsc::UnboundedReceiver<Ctl<F>>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut outboxes: HashMap<String, Outbox<F>> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut gate = crate::overload::StreamGate::default();
    status.write().expect("status lock").pass_bridges.insert(protocol, serde_json::to_value(router.bridges()).unwrap_or_default());
    loop {
        tokio::select! {
            // Changes first: a system joins before any frame for it is routed.
            biased;
            Some(c) = ctl.recv() => match c {
                Ctl::Add(name, tx) => {
                    outboxes.insert(name, tx);
                }
                Ctl::Remove(name) => {
                    outboxes.remove(&name);
                }
                Ctl::Specs(specs) => {
                    router.set_specs(specs, Instant::now());
                    status.write().expect("status lock").pass_bridges.insert(protocol, serde_json::to_value(router.bridges()).unwrap_or_default());
                }
            },
            Some(m) = rx.recv() => {
                let now = Instant::now();
                for d in router.route(&m.system, &m.room, &m.frame, now) {
                    if let Some(tx) = outboxes.get(&d.system) {
                        let (stream, last) = (d.frame.stream_id(), d.frame.is_last());
                        gate.send(tx, &d.system, stream, last, (d.room, d.frame), now).record(&status, &d.system);
                    }
                }
            }
            _ = ticker.tick() => {
                let now = Instant::now();
                router.tick(now);
                gate.tick(now);
            }
            r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { return },
        }
        let events = router.take_events();
        if events.is_empty() {
            continue;
        }
        let mut st = status.write().expect("status lock");
        for e in events {
            match &e {
                BridgeEvent::CallStart { system, room, stream_id, src, dst, .. } => {
                    tracing::info!(protocol, %system, %room, stream_id, %src, %dst, "call start");
                    // The EchoLink node records its overs itself, under its own protocol.
                    if st.systems.get(system).is_some_and(|s| s.mode == "echolink") {
                        continue;
                    }
                    st.push_heard(LastHeard {
                        time_unix_ms: now_ms(),
                        protocol,
                        system: system.clone(),
                        src: 0,
                        dst: 0,
                        src_callsign: Some(src.clone()),
                        dst_callsign: Some(dst.clone()),
                        src_name: None,
                        module: room.chars().next(),
                        slot: 0,
                        call_type: "group".into(),
                        stream_id: *stream_id,
                        duration_ms: None,
                        rssi_dbm: None,
                    });
                }
                BridgeEvent::CallEnd { system, stream_id, duration_ms, .. } => {
                    tracing::info!(protocol, %system, stream_id, duration_ms, "call end");
                    st.end_heard(protocol, system, *stream_id, *duration_ms);
                }
                other => tracing::info!(protocol, event = ?other),
            }
        }
    }
}
