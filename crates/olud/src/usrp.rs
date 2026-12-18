//! USRP systems in the daemon: one task per endpoint.

use crate::bump;
use crate::pass::PassMsg;
use crate::status::{Shared, SystemStatus};
use olu_usrp::{AudioFrame, Endpoint, Event, Output};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

#[allow(clippy::too_many_arguments)] // one per channel and shared handle
pub(crate) async fn system_task(
    name: String,
    sock: crate::guard::Socket,
    mut ep: Endpoint,
    mut remote: Option<crate::remote::Remote>,
    mut outbox: mpsc::Receiver<(String, AudioFrame)>,
    to_router: mpsc::Sender<PassMsg<AudioFrame>>,
    status: Shared,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 2048];
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stopping = false;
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
            Some((_, f)) = outbox.recv() => ep.send_frame(&f, Instant::now()),
            a = crate::remote::changed(&mut remote) => {
                ep.set_remote(a);
                vec![]
            },
            _ = ticker.tick(), if crate::remote::ready(&remote) => ep.tick(Instant::now()),
            r = shutdown.changed() => {
                if r.is_ok() && !*shutdown.borrow() {
                    continue;
                }
                stopping = true;
                ep.shutdown()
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
                    if to_router
                        .try_send(PassMsg {
                            system: name.clone(),
                            room: String::new(),
                            frame,
                        })
                        .is_err()
                    {
                        bump(&status, &name, |s| s.dropped_queue_full += 1);
                    }
                }
                Output::Event(_) if !crate::logs::allow_event(&name) => {}
                Output::Event(e) => match e {
                    Event::RxTimeout => tracing::debug!(system = %name, event = ?e),
                    _ => tracing::info!(system = %name, event = ?e),
                },
            }
        }
        if stopping {
            tracing::info!(system = %name, "stopped");
            return;
        }
        let state = serde_json::to_value(ep.state())
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        let stats = ep.stats();
        bump(&status, &name, |s: &mut SystemStatus| {
            s.state = state;
            s.clients = serde_json::json!({ "lost": stats.lost, "late": stats.late });
        });
    }
}
