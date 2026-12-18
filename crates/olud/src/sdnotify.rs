//! systemd readiness and watchdog (`Type=notify`, `WatchdogSec=`), without a library: one
//! datagram per message to `$NOTIFY_SOCKET`. Does nothing when not started by systemd.

use crate::status::Shared;
use std::time::Duration;

/// Sends `msg` (e.g. `READY=1`); false when there is no notify socket or sending failed.
pub fn notify(msg: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};
        let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return false };
        let path = path.to_string_lossy().into_owned();
        let addr = match path.strip_prefix('@') {
            Some(name) => SocketAddr::from_abstract_name(name.as_bytes()),
            None => SocketAddr::from_pathname(&path),
        };
        let Ok(addr) = addr else { return false };
        UnixDatagram::unbound().and_then(|s| s.send_to_addr(msg.as_bytes(), &addr)).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = msg;
        false
    }
}

/// The watchdog period systemd asked for, if it is meant for this process.
pub fn watchdog_period() -> Option<Duration> {
    let usec: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
    if let Some(pid) = std::env::var("WATCHDOG_PID").ok().and_then(|p| p.parse::<u32>().ok()) {
        if pid != std::process::id() {
            return None;
        }
    }
    (usec > 0).then(|| Duration::from_micros(usec))
}

/// Tells systemd we are ready and, under a watchdog, keeps telling it we are alive for as long
/// as the runtime runs tasks and the shared status can be read (a stuck lock or a wedged
/// runtime stops the pings, and systemd restarts the service).
pub fn ready(status: Shared) {
    notify("READY=1");
    let Some(period) = watchdog_period() else { return };
    tracing::info!(period_secs = period.as_secs_f32(), "systemd watchdog on");
    tokio::spawn(async move {
        let mut t = tokio::time::interval(period / 3);
        loop {
            t.tick().await;
            let s = status.clone();
            let probe = tokio::task::spawn_blocking(move || drop(s.read()));
            if matches!(tokio::time::timeout(period / 4, probe).await, Ok(Ok(()))) {
                notify("WATCHDOG=1");
            } else {
                tracing::error!("status lock not available: withholding the watchdog ping");
            }
        }
    });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn sends_to_the_notify_socket() {
        let dir = std::env::temp_dir().join(format!("olu-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("notify");
        let rx = std::os::unix::net::UnixDatagram::bind(&p).unwrap();
        std::env::set_var("NOTIFY_SOCKET", &p);
        assert!(super::notify("READY=1"));
        let mut b = [0u8; 32];
        let n = rx.recv(&mut b).unwrap();
        assert_eq!(&b[..n], b"READY=1");
        std::env::set_var("WATCHDOG_USEC", "20000000");
        std::env::set_var("WATCHDOG_PID", "1");
        assert_eq!(super::watchdog_period(), None);
        std::env::set_var("WATCHDOG_PID", std::process::id().to_string());
        assert_eq!(super::watchdog_period(), Some(std::time::Duration::from_secs(20)));
        std::env::remove_var("NOTIFY_SOCKET");
        std::env::remove_var("WATCHDOG_USEC");
        std::env::remove_var("WATCHDOG_PID");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
