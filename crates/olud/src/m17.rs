//! M17 systems in the daemon: one task per reflector or client link, and the M17 bridge router.

use crate::bump;
use crate::pass::PassMsg;
use crate::status::{Shared, SystemStatus};
use olu_m17::client::Client;
use olu_m17::reflector::Reflector;
use olu_m17::{Event, Output, StreamFrame};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub(crate) enum M17Machine {
    Reflector(Reflector),
    Client(Client),
}


#[allow(clippy::too_many_arguments)] // one per channel and shared handle
pub(crate) async fn system_task(
    name: String,
    sock: crate::guard::Socket,
    mut machine: M17Machine,
    mut remote: Option<crate::remote::Remote>,
    mut outbox: mpsc::Receiver<(String, StreamFrame)>,
    to_router: mpsc::Sender<PassMsg<StreamFrame>>,
    status: Shared,
    mut dprs: Option<crate::dprs::M17Tap>,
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
                    let now = Instant::now();
                    bump(&status, &name, |s| s.rx_packets += 1);
                    match &mut machine {
                        M17Machine::Reflector(r) => r.handle(&buf[..n], from, now),
                        M17Machine::Client(c) => c.handle(&buf[..n], from, now),
                    }
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some((room, f)) = outbox.recv() => match &mut machine {
                M17Machine::Reflector(r) => r.send_to_module(room.chars().next().unwrap_or(' '), &f, Instant::now()),
                M17Machine::Client(c) => c.send_frame(&f),
            },
            a = crate::remote::changed(&mut remote) => {
                if let M17Machine::Client(c) = &mut machine {
                    c.set_reflector(a);
                }
                vec![]
            },
            _ = ticker.tick(), if crate::remote::ready(&remote) => match &mut machine {
                M17Machine::Reflector(r) => r.tick(Instant::now()),
                M17Machine::Client(c) => c.tick(Instant::now()),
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
                    M17Machine::Reflector(_) if h.exiting() => vec![],
                    M17Machine::Reflector(r) => r.shutdown(),
                    M17Machine::Client(c) => c.shutdown(),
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
                    if to_router.try_send(PassMsg { system: name.clone(), room: module.to_string(), frame }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => log_event(&name, &e),
            }
        }
        if stopping {
            tracing::info!(system = %name, "stopped");
            return;
        }
        refresh(&status, &name, &machine);
    }
}

fn log_event(system: &str, e: &Event) {
    match e {
        Event::LinkRejected { .. } | Event::Unlinked { .. } => tracing::warn!(%system, event = ?e),
        _ => tracing::info!(%system, event = ?e),
    }
}

fn refresh(status: &Shared, name: &str, machine: &M17Machine) {
    let (state, clients) = match machine {
        M17Machine::Reflector(r) => {
            let c: Vec<_> = r.clients().cloned().collect();
            (format!("{} clients", c.len()), serde_json::to_value(c).unwrap_or_default())
        }
        M17Machine::Client(c) => (serde_json::to_value(c.state()).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(), serde_json::Value::Null),
    };
    bump(status, name, |s: &mut SystemStatus| {
        s.state = state;
        s.clients = crate::with_since(&s.clients, clients);
    });
}
