//! State kept across restarts (recent calls) and callsigns for radio IDs, end to end: a local
//! stand-in serves a RadioID-format user list; a simulated repeater calls; olud restarts.

use olu_dmr::fec::emb;
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::lc::{write_full, Lc, LcKind, LC_OPT_GROUP};
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::Output;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::time::timeout;

#[allow(dead_code)]
struct Repeater {
    sock: UdpSocket,
    client: PeerClient,
    master: SocketAddr,
}

#[allow(dead_code)]
impl Repeater {
    async fn connect(id: u32, master: SocketAddr, pass: &str) -> Repeater {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client = PeerClient::new(PeerClientConfig {
            radio_id: id,
            master,
            passphrase: pass.into(),
            config: PeerConfig { callsign: format!("TEST{}", id % 100), ..Default::default() },
            options: None,
            loose: false,
            max_missed: 3,
            acls: vec![],
        });
        let mut r = Repeater { sock, client, master };
        let outs = r.client.tick(Instant::now());
        r.send_all(outs).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while r.client.state() != UplinkState::Connected {
            assert!(Instant::now() < deadline, "repeater {id} did not connect");
            let mut buf = [0u8; 512];
            if let Ok(Ok((n, from))) = timeout(Duration::from_millis(500), r.sock.recv_from(&mut buf)).await {
                let outs = r.client.handle(&buf[..n], from, Instant::now());
                r.send_all(outs).await;
            }
        }
        r
    }

    async fn send_all(&self, outs: Vec<Output>) {
        for o in outs {
            if let Output::Send(a, b) = o {
                self.sock.send_to(&b, a).await.unwrap();
            }
        }
    }

    async fn send_call(&self, frames: &[Dmrd]) {
        for f in frames {
            self.send_all(self.client.send_dmrd(f)).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Collect DMRD frames from the master for `dur`.
    async fn collect(&mut self, dur: Duration) -> Vec<Dmrd> {
        let mut got = vec![];
        let end = Instant::now() + dur;
        let mut buf = [0u8; 512];
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            // Keepalives: a long test would otherwise be dropped by the master.
            let outs = self.client.tick(Instant::now());
            self.send_all(outs).await;
            match timeout(left.min(Duration::from_millis(500)), self.sock.recv_from(&mut buf)).await {
                Ok(Ok((n, from))) => {
                    assert_eq!(from, self.master);
                    for o in self.client.handle(&buf[..n], from, Instant::now()) {
                        if let Output::Received(d) = o {
                            got.push(d);
                        }
                    }
                }
                Ok(Err(_)) => break,
                Err(_) => continue,
            }
        }
        got
    }
}

fn call(src: u32, dst: u32, ts2: bool, stream: u32) -> Vec<Dmrd> {
    let s = if ts2 { 0x80 } else { 0 };
    let lc = Lc::new(LC_OPT_GROUP, dst, src);
    let mk = |bits: u8, seq: u8, payload: [u8; 33]| Dmrd { seq, src, dst, peer_id: 0, bits: s | bits, stream_id: stream, payload, ber: None, rssi: None };
    let mut v = vec![];
    let mut h = [0u8; 33];
    write_full(&lc, LcKind::Header, &mut h);
    v.push(mk(0x21, 0, h));
    let frags = emb::encode(&lc.0);
    for n in 0..6u8 {
        let mut p = [0x33u8; 33];
        if (1..=4).contains(&n) {
            emb::insert(&mut p, &frags[(n - 1) as usize]);
        }
        v.push(mk(if n == 0 { 0x10 } else { n }, n + 1, p));
    }
    let mut t = [0u8; 33];
    write_full(&lc, LcKind::Terminator, &mut t);
    v.push(mk(0x22, 7, t));
    v
}



async fn user_list() -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let mut body = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\r\n");
    for i in 0..1500 {
        body.push_str(&format!("{},N{i}TST,User,,Town,State,Country\r\n", 1_000_000 + i));
    }
    body.push_str("3100001,KC2TST,Pat,,Edison,New Jersey,United States\r\n");
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
        }
    });
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn callsigns_label_calls_and_recent_calls_survive_a_restart() {
    let dir = std::env::temp_dir().join(format!("olu-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let list = user_list().await;
    let cfg = format!(
        r#"version = 1
[global]
data_dir = "{}"
callsign_lookup = true
callsign_url = "http://{list}/user.csv"
[api]
enabled = false
[[system]]
name = "M"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
repeat = true
"#,
        dir.display()
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    // The list is fetched (no copy yet) and loaded.
    let t0 = Instant::now();
    while h.status.read().unwrap().callsigns.is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(10), "user list not loaded");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(dir.join("radioid-users.csv").exists());
    let a = Repeater::connect(3_100_001, h.addrs["M"], "pw").await;
    a.send_call(&call(3_100_001, 9, false, 77)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let heard = h.status.read().unwrap().last_heard.clone();
    assert_eq!(heard.len(), 1);
    assert_eq!((heard[0].src_callsign.as_deref(), heard[0].src_name.as_deref()), (Some("KC2TST"), Some("Pat")));
    let json = serde_json::to_value(&heard[0]).unwrap();
    assert_eq!(json["src_callsign"], "KC2TST");
    h.stop().await;
    assert!(dir.join("lastheard.json").exists());
    #[cfg(unix)]
    for f in ["lastheard.json", "radioid-users.csv"] {
        use std::os::unix::fs::PermissionsExt;
        // Owner-only, whatever the umask (containers set none).
        assert_eq!(std::fs::metadata(dir.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
    }

    // Restarted: the call is still there, ended; the list loads from the kept copy.
    let h = olud::start(olu_config::Config::from_toml(&cfg.replace(&format!("http://{list}"), "http://127.0.0.1:9")).unwrap()).await.unwrap();
    let heard = h.status.read().unwrap().last_heard.clone();
    assert_eq!(heard.len(), 1);
    assert_eq!((heard[0].src, heard[0].dst, heard[0].src_callsign.as_deref()), (3_100_001, 9, Some("KC2TST")));
    assert!(heard[0].duration_ms.is_some());
    let t0 = Instant::now();
    while h.status.read().unwrap().callsigns.lookup(3_100_001).is_none() {
        assert!(t0.elapsed() < Duration::from_secs(10), "kept list not loaded");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    h.stop().await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A repeater's own signal readings go with its call: live, averaged at the end, and kept over a
/// restart. A hotspot that sends none (zeros) shows none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeaters_signal_strength_goes_with_its_call() {
    let dir = std::env::temp_dir().join(format!("olu-signal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = format!(
        "version = 1\n[global]\ndata_dir = \"{}\"\n[api]\nenabled = false\n[[system]]\nname = \"M\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"pw\"\nrepeat = true\n",
        dir.display()
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let mut events = h.status.read().unwrap().bus.subscribe();
    let a = Repeater::connect(3_100_001, h.addrs["M"], "pw").await;
    let mut frames = call(3_100_001, 9, false, 77);
    for (i, f) in frames.iter_mut().enumerate() {
        f.rssi = Some(if i % 2 == 0 { 80 } else { 90 });
    }
    a.send_call(&frames).await;
    a.send_call(&call(3_100_001, 9, true, 78)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let read = |st: &olud::status::Status| st.last_heard.iter().map(|h| (h.stream_id, h.rssi_dbm)).collect::<Vec<_>>();
    assert_eq!(read(&h.status.read().unwrap()), [(78, None), (77, Some(-85))]);
    let mut live = vec![];
    while let Ok(e) = events.try_recv() {
        if matches!(e.kind, "call_start" | "call_signal" | "call_end") {
            live.push((e.kind, e.data["stream_id"].as_u64().unwrap(), e.data["rssi_dbm"].as_i64()));
        }
    }
    assert_eq!(live[..2], [("call_start", 77, None), ("call_signal", 77, Some(-80))]);
    assert!(live.contains(&("call_end", 77, Some(-85))) && live.contains(&("call_end", 78, None)), "{live:?}");
    h.stop().await;
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    assert_eq!(read(&h.status.read().unwrap()), [(78, None), (77, Some(-85))]);
    h.stop().await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A save whose caller goes away right after it starts (a browser that drops the request) still
/// finishes: the new configuration runs and is on disk, and the old engine is not left stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_finishes_when_the_caller_goes_away() {
    let dir = std::env::temp_dir().join(format!("olu-apply-drop-{}-{}", std::process::id(), rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("olu.toml");
    let sys = |name: &str| format!("\n[[system]]\nname = \"{name}\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"{name}\"\n");
    let old = format!("version = 1\n[api]\nenabled = false\n{}", sys("ONE"));
    std::fs::write(&path, &old).unwrap();
    let h = olud::run(&path).await.unwrap();
    let new = format!("{old}{}", sys("TWO"));
    {
        let d = h.daemon.clone();
        let fut = Box::pin(async move { d.apply(&new, true).await });
        // Start it, then give up on it.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1), fut).await;
    }
    let mut done = false;
    for _ in 0..200 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        if h.daemon.cur.read().unwrap().addrs.contains_key("TWO") {
            done = true;
            break;
        }
    }
    assert!(done, "the dropped apply was finished");
    {
        let c = h.daemon.cur.read().unwrap();
        assert!(c.addrs.contains_key("ONE") && c.text.contains("\"TWO\""));
    }
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"TWO\""), "the file holds the new configuration");
    h.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// After olud is told to stop, an apply does not start an engine again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_apply_after_stop() {
    let cfg = "version = 1\n[api]\nenabled = false\n[[system]]\nname = \"ONE\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"ONE\"\n";
    let h = olud::start(olu_config::Config::from_toml(cfg).unwrap()).await.unwrap();
    let d = h.daemon.clone();
    h.stop().await;
    let e = d.apply(cfg, false).await.unwrap_err();
    assert!(e.contains("stopping"), "{e}");
}
