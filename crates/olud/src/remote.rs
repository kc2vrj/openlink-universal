//! Remote hostnames for links that dial out (reflector clients, DMR peers, OpenBridge, USRP).
//!
//! A name is looked up at startup; when the lookup fails the system still starts and waits. It is
//! looked up again every few minutes (every few seconds while it has never resolved), and a
//! changed address is handed to the link, which then links again. A literal address is used as
//! is and never looked up again.

use std::net::SocketAddr;
use std::time::Duration;
use tokio::sync::watch;

/// How often a name that resolved is looked up again.
const REFRESH: Duration = Duration::from_secs(300);
/// How often a name that has never resolved is retried.
const RETRY: Duration = Duration::from_secs(10);
/// Longest wait for one lookup.
const LOOKUP: Duration = Duration::from_secs(5);

/// The current address of one remote; `None` until the name first resolves.
pub(crate) type Remote = watch::Receiver<Option<SocketAddr>>;

/// Look a name up; the first address of the link socket's family is taken (a reflector with both
/// A and AAAA records must not be reached over IPv6 from an IPv4 socket), else the first address.
async fn lookup(hostport: String, v6: bool) -> Option<SocketAddr> {
    match tokio::time::timeout(LOOKUP, tokio::net::lookup_host(hostport)).await {
        Ok(Ok(a)) => pick(a, v6),
        _ => None,
    }
}

fn pick(addrs: impl Iterator<Item = SocketAddr>, v6: bool) -> Option<SocketAddr> {
    let all: Vec<SocketAddr> = addrs.collect();
    all.iter().find(|a| a.is_ipv6() == v6).or(all.first()).copied()
}

/// Look `hostport` up now, then keep it current until shutdown. Returns the first address (or
/// `None`, after logging, when the lookup failed) and a receiver for later changes. `v6`: the
/// link's socket is IPv6.
pub(crate) async fn watch(system: &str, hostport: &str, v6: bool, shutdown: watch::Receiver<bool>) -> (Option<SocketAddr>, Remote) {
    watch_with(system, hostport, shutdown, move |h| lookup(h, v6)).await
}

async fn watch_with<F, Fut>(system: &str, hostport: &str, mut shutdown: watch::Receiver<bool>, lookup: F) -> (Option<SocketAddr>, Remote)
where
    F: Fn(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Option<SocketAddr>> + Send,
{
    if let Ok(a) = hostport.parse::<SocketAddr>() {
        let (_tx, rx) = watch::channel(Some(a));
        // The sender is dropped: a literal address never changes.
        return (Some(a), rx);
    }
    let first = lookup(hostport.to_string()).await;
    match first {
        Some(a) => tracing::info!(system, remote = hostport, %a, "resolved"),
        None => tracing::warn!(system, remote = hostport, "did not resolve; the system will link once it does"),
    }
    let (tx, rx) = watch::channel(first);
    let (system, hostport) = (system.to_string(), hostport.to_string());
    tokio::spawn(async move {
        let mut current = first;
        loop {
            let wait = if current.is_some() { REFRESH } else { RETRY };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                r = shutdown.changed() => if r.is_err() || *shutdown.borrow() { return },
                // The link was replaced or stopped.
                _ = tx.closed() => return,
            }
            match lookup(hostport.clone()).await {
                Some(a) if Some(a) != current => {
                    tracing::info!(system = %system, remote = %hostport, %a, "remote address changed");
                    current = Some(a);
                    if tx.send(current).is_err() {
                        return;
                    }
                }
                Some(_) => {}
                // A failed lookup keeps the last address.
                None => tracing::debug!(system = %system, remote = %hostport, "lookup failed; keeping the last address"),
            }
        }
    });
    (first, rx)
}

/// [`watch`] for a system being set up (`listen`: its socket address, which sets the family): keeps the receiver in `slot` and returns the address to
/// start the link with ([`UNRESOLVED`] when the name did not resolve).
pub(crate) async fn start(slot: &mut Option<Remote>, system: &str, hostport: &str, listen: &str, shutdown: &watch::Receiver<bool>) -> SocketAddr {
    let (a, rx) = watch(system, hostport, listen.starts_with('['), shutdown.clone()).await;
    *slot = Some(rx);
    a.unwrap_or(UNRESOLVED)
}

/// Wait for the next address change. Never completes for a remote that cannot change (`None`,
/// or a literal address).
pub(crate) async fn changed(r: &mut Option<Remote>) -> SocketAddr {
    if let Some(rx) = r {
        while rx.changed().await.is_ok() {
            if let Some(a) = *rx.borrow_and_update() {
                return a;
            }
        }
        *r = None;
    }
    std::future::pending().await
}

/// False while the remote's name has never resolved: the link must not try to reach it.
pub(crate) fn ready(r: &Option<Remote>) -> bool {
    r.as_ref().is_none_or(|rx| rx.borrow().is_some())
}

/// Placeholder address for a link whose remote has not resolved yet; nothing is sent to it
/// because the link is not ticked until [`ready`].
pub(crate) const UNRESOLVED: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0));

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn family_preferred() {
        let v6: SocketAddr = "[::1]:5".parse().unwrap();
        let v4: SocketAddr = "127.0.0.1:5".parse().unwrap();
        assert_eq!(pick([v6, v4].into_iter(), false), Some(v4));
        assert_eq!(pick([v6, v4].into_iter(), true), Some(v6));
        assert_eq!(pick([v6].into_iter(), false), Some(v6));
        assert_eq!(pick(std::iter::empty(), false), None);
    }

    #[tokio::test]
    async fn literal_never_changes() {
        let (_stx, srx) = watch::channel(false);
        let (a, r) = watch("t", "127.0.0.1:5", false, srx).await;
        assert_eq!(a, Some("127.0.0.1:5".parse().unwrap()));
        let mut r = Some(r);
        assert!(ready(&r));
        assert!(tokio::time::timeout(Duration::from_millis(50), changed(&mut r)).await.is_err());
        assert!(ready(&None));
    }

    #[tokio::test(start_paused = true)]
    async fn unresolved_then_resolved_then_moved() {
        let (_stx, srx) = watch::channel(false);
        let answer: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
        let a2 = answer.clone();
        let (first, r) = watch_with("t", "reflector.example:5", srx, move |_| {
            let a = *a2.lock().unwrap();
            async move { a }
        })
        .await;
        assert_eq!(first, None);
        let mut r = Some(r);
        assert!(!ready(&r), "an unresolved remote is not ticked");
        let x: SocketAddr = "192.0.2.1:5".parse().unwrap();
        *answer.lock().unwrap() = Some(x);
        assert_eq!(changed(&mut r).await, x, "retried within RETRY");
        assert!(ready(&r));
        // A failed lookup keeps the last address; a new one is handed on after REFRESH.
        *answer.lock().unwrap() = None;
        assert!(tokio::time::timeout(REFRESH * 2, changed(&mut r)).await.is_err());
        let y: SocketAddr = "192.0.2.2:5".parse().unwrap();
        *answer.lock().unwrap() = Some(y);
        assert_eq!(changed(&mut r).await, y);
    }
}
