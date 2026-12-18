//! P25 systems in the daemon: one task per reflector or client link.

use crate::bump;
use crate::pass::PassMsg;
use crate::status::{Shared, SystemStatus};
use olu_p25::client::Client;
use olu_p25::reflector::Reflector;
use olu_p25::{DataFrame, Event, Output};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub(crate) enum P25Machine {
    Reflector(Reflector),
    Client(Client),
}

#[allow(clippy::too_many_arguments)] // one per channel and shared handle
pub(crate) async fn system_task(
    name: String,
    sock: crate::guard::Socket,
    mut machine: P25Machine,
    mut remote: Option<crate::remote::Remote>,
    mut outbox: mpsc::Receiver<(String, DataFrame)>,
    to_router: mpsc::Sender<PassMsg<DataFrame>>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 2048];
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stopping = false;
    loop {
        let outputs: Vec<Output> = tokio::select! {
            r = sock.recv_from(&mut buf) => match r {
                Ok((n, from)) => {
                    bump(&status, &name, |s| s.rx_packets += 1);
                    match &mut machine {
                        P25Machine::Reflector(r) => r.handle(&buf[..n], from, Instant::now()),
                        P25Machine::Client(c) => c.handle(&buf[..n], from, Instant::now()),
                    }
                }
                Err(e) => {
                    tracing::debug!(system = %name, error = %e, "recv error");
                    vec![]
                }
            },
            Some((_, f)) = outbox.recv() => match &mut machine {
                P25Machine::Reflector(r) => r.send_to_room(&f, Instant::now()),
                P25Machine::Client(c) => c.send_frame(&f),
            },
            a = crate::remote::changed(&mut remote) => {
                if let P25Machine::Client(c) = &mut machine {
                    c.set_reflector(a);
                }
                vec![]
            },
            _ = ticker.tick(), if crate::remote::ready(&remote) => match &mut machine {
                P25Machine::Reflector(r) => r.tick(Instant::now()),
                P25Machine::Client(c) => c.tick(Instant::now()),
            },
            r = shutdown.changed() => {
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                stopping = true;
                match &mut machine {
                    P25Machine::Reflector(_) => vec![],
                    P25Machine::Client(c) => c.shutdown(),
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
                Output::Received(frame) => {
                    if to_router.try_send(PassMsg { system: name.clone(), room: String::new(), frame: *frame }).is_err() {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => match e {
                    Event::LinkRejected { .. } | Event::Unlinked { .. } | Event::CallBlocked { .. } => tracing::warn!(system = %name, event = ?e),
                    _ => tracing::info!(system = %name, event = ?e),
                },
            }
        }
        if stopping {
            tracing::info!(system = %name, "stopped");
            return;
        }
        let (state, clients) = match &machine {
            P25Machine::Reflector(r) => {
                let c: Vec<_> = r.clients().cloned().collect();
                (format!("TG {}: {} gateways", r.tg(), c.len()), serde_json::to_value(c).unwrap_or_default())
            }
            P25Machine::Client(c) => {
                let s = serde_json::to_value(c.state()).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                (format!("{s} (TG {})", c.tg()), serde_json::Value::Null)
            }
        };
        bump(&status, &name, |s: &mut SystemStatus| {
            s.state = state;
            s.clients = crate::with_since(&s.clients, clients);
        });
    }
}
