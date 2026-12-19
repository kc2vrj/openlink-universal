//! D-STAR (DExtra) systems in the daemon: one task per reflector or client link.

use crate::bump;
use crate::pass::PassMsg;
use crate::status::{Shared, SystemStatus};
use olu_dstar::client::{Client, LinkState};
use olu_dstar::reflector::Reflector;
use olu_dstar::{DvFrame, Event, Output};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub(crate) enum DstarMachine {
    Reflector(Reflector),
    Client(Client),
}

// The next engine can bind this same port as soon as we return. Consume the old
// link's reply here, retrying lost UDP unlinks before the next module connects.
async fn disconnect(name: &str, sock: &crate::guard::Socket, client: &mut Client, buf: &mut [u8]) {
    // XLX can defer registering a pending connection for up to two seconds.
    let attempts = if client.state() == LinkState::Connecting { 8 } else { 3 };
    let packets = client.shutdown();
    let [Output::Send(addr, packet)] = packets.as_slice() else { return };
    for attempt in 1..=attempts {
        if let Err(error) = sock.send_to(packet, *addr).await {
            tracing::warn!(system = %name, %error, "sending D-STAR unlink");
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        while let Ok(Ok((n, from))) = tokio::time::timeout_at(deadline, sock.recv_from(buf)).await {
            if client.confirms_unlink(&buf[..n], from) {
                tracing::info!(system = %name, attempt, "D-STAR unlink confirmed");
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
        }
    }
    tracing::warn!(system = %name, attempts, "D-STAR unlink unconfirmed");
}

#[allow(clippy::too_many_arguments)] // one per channel and shared handle
pub(crate) async fn system_task(
    name: String,
    sock: crate::guard::Socket,
    mut machine: DstarMachine,
    mut remote: Option<crate::remote::Remote>,
    mut outbox: mpsc::Receiver<(String, DvFrame)>,
    to_router: mpsc::Sender<PassMsg<DvFrame>>,
    status: Shared,
    mut dprs: Option<crate::dprs::Tap>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 2048];
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stopping = false;
    loop {
        let mut ingress = None;
        let outputs: Vec<Output> = tokio::select! {
            r = sock.recv_from(&mut buf) => match r {
                Ok((n, from)) => {
                    ingress = Some(from);
                    bump(&status, &name, |s| s.rx_packets += 1);
                    match &mut machine {
                        DstarMachine::Reflector(r) => r.handle(&buf[..n], from, Instant::now()),
                        DstarMachine::Client(c) => c.handle(&buf[..n], from, Instant::now()),
                    }
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some((room, f)) = outbox.recv() => match &mut machine {
                DstarMachine::Reflector(r) => r.send_to_module(room.bytes().next().unwrap_or(b' '), &f, Instant::now()),
                DstarMachine::Client(c) => c.send_frame(&f),
            },
            a = crate::remote::changed(&mut remote) => {
                if let DstarMachine::Client(c) = &mut machine {
                    c.set_reflector(a);
                }
                vec![]
            },
            _ = ticker.tick(), if crate::remote::ready(&remote) => match &mut machine {
                DstarMachine::Reflector(r) => r.tick(Instant::now()),
                DstarMachine::Client(c) => c.tick(Instant::now()),
            },
            r = shutdown.changed() => {
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                let h = crate::handover::of(&status);
                if h.keep(&name) {
                    tracing::info!(system = %name, "handed over to the restarted system");
                    h.put(&name, (sock, machine));
                    return;
                }
                stopping = true;
                match &mut machine {
                    // Linked stations see the reflector go quiet and relink when it is back.
                    DstarMachine::Reflector(_) if h.exiting() => vec![],
                    DstarMachine::Reflector(r) => r.shutdown(),
                    DstarMachine::Client(c) => {
                        disconnect(&name, &sock, c, &mut buf).await;
                        vec![]
                    }
                }
            }
        };
        for o in outputs {
            match o {
                Output::Send(a, b) => {
                    if sock.send_to(&b, a).await.is_ok() {
                        bump(&status, &name, |s| s.tx_packets += 1);
                    }
                }
                Output::Received { module, frame } => {
                    if let (Some(tap), Some(from)) = (&mut dprs, ingress) {
                        tap.receive(&machine, from, module, &frame);
                    }
                    if to_router.try_send(PassMsg { system: name.clone(), room: (module as char).to_string(), frame }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => match e {
                    Event::LinkRejected { .. } | Event::Unlinked { .. } => tracing::warn!(system = %name, event = ?e),
                    _ => tracing::info!(system = %name, event = ?e),
                },
            }
        }
        if stopping {
            tracing::info!(system = %name, "stopped");
            return;
        }
        let (state, clients) = match &machine {
            DstarMachine::Reflector(r) => {
                let c: Vec<_> = r.clients().cloned().collect();
                (format!("{} stations", c.len()), serde_json::to_value(c).unwrap_or_default())
            }
            DstarMachine::Client(c) => {
                let s = serde_json::to_value(c.state()).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                (match c.reflector_callsign() { Some(r) if s == "linked" => format!("{s} ({r})"), _ => s }, serde_json::Value::Null)
            }
        };
        bump(&status, &name, |s: &mut SystemStatus| {
            s.state = state;
            s.clients = crate::with_since(&s.clients, clients);
        });
    }
}
