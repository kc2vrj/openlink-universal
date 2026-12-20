//! End-to-end on 127.0.0.1: olud with two Homebrew masters and an OpenBridge system, driven by
//! simulated repeaters over real UDP sockets. No external network is touched.

use olu_dmr::fec::emb;
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::lc::{read_full, write_full, Lc, LcKind, LC_OPT_GROUP};
use olu_dmr::openbridge::{OpenBridge, OpenBridgeConfig};
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::Output;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::time::timeout;

struct Repeater {
    sock: UdpSocket,
    client: PeerClient,
    master: SocketAddr,
}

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
            match timeout(left, self.sock.recv_from(&mut buf)).await {
                Ok(Ok((n, from))) => {
                    assert_eq!(from, self.master);
                    for o in self.client.handle(&buf[..n], from, Instant::now()) {
                        if let Output::Received(d) = o {
                            got.push(d);
                        }
                    }
                }
                _ => break,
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

async fn http_get(addr: SocketAddr, path: &str) -> serde_json::Value {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
    let mut body = String::new();
    s.read_to_string(&mut body).await.unwrap();
    let json = body.split("\r\n\r\n").nth(1).expect("HTTP body");
    serde_json::from_str(json).unwrap()
}

#[tokio::test]
async fn master_keeps_peers_on_bridge_edit_but_reauthenticates_on_key_rotation() {
    use olu_dmr::hbp::Packet;
    let file = std::env::temp_dir().join(format!("olu-master-test-{}-{}", std::process::id(), rand::random::<u64>()));
    std::fs::write(&file, "alpha").unwrap();
    let cfg = format!(r#"
version = 1
[api]
enabled = false
[[system]]
name = "MASTER"
mode = "master"
listen = "127.0.0.1:0"
passphrase_file = "{}"
[[system]]
name = "REF"
mode = "dstar-reflector"
listen = "127.0.0.1:0"
callsign = "XRF999"
modules = "ABC"
[[system]]
name = "HUB"
mode = "dstar-reflector"
listen = "127.0.0.1:0"
callsign = "XRF998"
modules = "ABC"
[[dstar_bridge]]
name = "Test"
members = ["REF:A", "HUB:B"]
"#, file.display());
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let peer_id = 1234567;
    let peer = Repeater::connect(peer_id, h.addrs["MASTER"], "alpha").await;
    let changed = cfg.replace("HUB:B", "HUB:C");
    h.daemon.apply(&changed, false).await.unwrap();
    let mut buf = [0; 512];
    peer.sock.send_to(&Packet::Ping { peer_id }.encode(), peer.master).await.unwrap();
    let (n, addr) = timeout(Duration::from_secs(2), peer.sock.recv_from(&mut buf)).await.unwrap().unwrap();
    assert_eq!(addr, peer.master);
    assert_eq!(&buf[..n], Packet::Pong { peer_id }.encode());

    std::fs::write(&file, "bravo").unwrap();
    h.daemon.apply(&changed, false).await.unwrap();
    std::fs::remove_file(file).unwrap();
    let (n, _) = timeout(Duration::from_secs(2), peer.sock.recv_from(&mut buf)).await.unwrap().unwrap();
    assert_eq!(&buf[..n], Packet::MasterClose { peer_id }.encode());
    assert!(h.status.read().unwrap().systems["MASTER"].peers.is_empty());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn masters_bridge_and_openbridge_end_to_end() {
    // The OpenBridge partner socket must exist before the config names it as target.
    let partner_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let partner_addr = partner_sock.local_addr().unwrap();

    let cfg = format!(
        r#"
version = 1
[global]
ping_time_secs = 1
max_missed = 3
[api]
listen = "127.0.0.1:0"

[[system]]
name = "MASTER-A"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "alpha"

[[system]]
name = "MASTER-B"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "bravo"

[[system]]
name = "OBP-1"
mode = "openbridge"
listen = "127.0.0.1:0"
network_id = 3129100
target = "{partner_addr}"
passphrase = "obkey"
acl = {{ tg_ts1 = "DENY:999" }}

[[bridge]]
name = "STATEWIDE"
[[bridge.rule]]
system = "MASTER-A"
ts = 1
tgid = 1
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "MASTER-B"
ts = 2
tgid = 3100
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "OBP-1"
ts = 1
tgid = 3100
active = true
timeout_secs = 0
timer_type = "NONE"
"#
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let ma = h.addrs["MASTER-A"];
    let mb = h.addrs["MASTER-B"];
    let ob_addr = h.addrs["OBP-1"];

    let ra = Repeater::connect(3_120_001, ma, "alpha").await;
    let mut rb = Repeater::connect(3_120_002, mb, "bravo").await;

    // A call on MASTER-A TS1 TG1 must reach MASTER-B on TS2 TG3100 and OpenBridge on TS1 TG3100.
    ra.send_call(&call(3_120_101, 1, false, 0xA1B2C3D4)).await;
    let got = rb.collect(Duration::from_millis(800)).await;
    assert_eq!(got.len(), 8, "header + 6 bursts + terminator: {got:?}");
    assert!(got.iter().all(|d| d.dst == 3100 && d.slot() == olu_core::Slot::Two && d.src == 3_120_101 && d.peer_id == 3_120_002));
    let hdr = read_full(&got[0].payload, LcKind::Header).expect("rewritten header LC decodes");
    assert_eq!(hdr.dst(), 3100);

    // OpenBridge partner verifies the HMAC with the same key and sees TS1 TG3100 from network 3129100.
    let partner = OpenBridge::new(OpenBridgeConfig { network_id: 1, passphrase: b"obkey".to_vec(), target: ob_addr, both_slots: false, acls: vec![] });
    let mut buf = [0u8; 256];
    let mut ob_frames = vec![];
    while let Ok(Ok((n, from))) = timeout(Duration::from_millis(300), partner_sock.recv_from(&mut buf)).await {
        ob_frames.push(partner.receive(&buf[..n], from).expect("valid HMAC from olud"));
    }
    assert_eq!(ob_frames.len(), 8);
    assert!(ob_frames.iter().all(|d| d.dst == 3100 && d.peer_id == 3_129_100 && d.slot() == olu_core::Slot::One));

    // And the reverse: OpenBridge → MASTER-B (MASTER-A is TS1 TG1, so it gets TG1).
    let back = call(2_000_001, 3100, false, 0x0B0B0B0B);
    for f in &back {
        if let Output::Send(a, b) = partner.send(f) {
            partner_sock.send_to(&b, a).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let got = rb.collect(Duration::from_millis(800)).await;
    assert_eq!(got.len(), 8);
    assert!(got.iter().all(|d| d.src == 2_000_001 && d.dst == 3100));

    // A call the talkgroup rules refuse is dropped, and not counted as malformed.
    for f in &call(2_000_001, 999, false, 0x0C0C0C0C) {
        if let Output::Send(a, b) = partner.send(f) {
            partner_sock.send_to(&b, a).await.unwrap();
        }
    }

    // A bad OpenBridge HMAC is dropped.
    let forged = match OpenBridge::new(OpenBridgeConfig { network_id: 1, passphrase: b"wrong".to_vec(), target: ob_addr, both_slots: false, acls: vec![] }).send(&back[0]) {
        Output::Send(_, b) => b,
        _ => unreachable!(),
    };
    partner_sock.send_to(&forged, ob_addr).await.unwrap();
    assert!(rb.collect(Duration::from_millis(300)).await.is_empty());

    // API reflects the state.
    let api = h.api_addr.unwrap();
    assert_eq!(http_get(api, "/api/v1/health").await["status"], "ok");
    let systems = http_get(api, "/api/v1/systems").await;
    assert_eq!(systems["MASTER-A"]["peers"][0]["peer_id"], 3_120_001);
    assert_eq!(systems["MASTER-B"]["peers"][0]["callsign"], "TEST2");
    assert_eq!(systems["OBP-1"]["dropped_malformed"], 1);
    assert_eq!(systems["OBP-1"]["dropped_filtered"], 8);
    let heard = http_get(api, "/api/v1/lastheard").await;
    assert!(heard.as_array().unwrap().iter().any(|e| e["src"] == 3_120_101 && e["dst"] == 1 && e["duration_ms"].is_u64()));
    let bridges = http_get(api, "/api/v1/bridges").await;
    assert_eq!(bridges[0]["name"], "STATEWIDE");

    h.stop().await;
}

/// A save that adds a talkgroup bridge and changes an unrelated system restarts that system
/// only: repeaters stay logged in, a call in progress gets through whole, and the new bridge
/// routes at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saves_leave_running_dmr_alone() {
    let rule = |sys: &str, ts: u8, tg: u32| format!("[[bridge.rule]]\nsystem = \"{sys}\"\nts = {ts}\ntgid = {tg}\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n");
    let base = format!(
        "version = 1\n[global]\nping_time_secs = 1\nmax_missed = 3\n[api]\nenabled = false\n\
         [[system]]\nname = \"MASTER-A\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"alpha\"\n\
         [[system]]\nname = \"MASTER-B\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"bravo\"\n\
         [[system]]\nname = \"Y\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"Y\"\n\
         [[bridge]]\nname = \"STATEWIDE\"\n{}{}",
        rule("MASTER-A", 1, 1),
        rule("MASTER-B", 2, 3100)
    );
    let h = olud::start(olu_config::Config::from_toml(&base).unwrap()).await.unwrap();
    let ra = Repeater::connect(3_120_001, h.addrs["MASTER-A"], "alpha").await;
    let mut rb = Repeater::connect(3_120_002, h.addrs["MASTER-B"], "bravo").await;

    // Half a call, then the save, then the rest of the call.
    let c = call(3_120_101, 1, false, 0x5AFE0001);
    ra.send_call(&c[..4]).await;
    let next = base.replace("reflector_name = \"Y\"", "reflector_name = \"Z\"") + &format!("[[bridge]]\nname = \"LOCAL\"\n{}{}", rule("MASTER-A", 2, 9), rule("MASTER-B", 1, 9));
    let r = h.daemon.apply(&next, false).await.unwrap();
    assert!(r.applied && r.live, "{r:?}");
    assert_eq!(r.restarted, vec!["Y".to_string()]);
    ra.send_call(&c[4..]).await;
    let got = rb.collect(Duration::from_millis(800)).await;
    assert_eq!(got.len(), 8, "the call in progress arrives whole: {got:?}");
    assert!(got.iter().all(|d| d.stream_id == 0x5AFE0001 && d.dst == 3100));
    assert_eq!(rb.client.state(), UplinkState::Connected, "the repeater was not logged out");
    assert_eq!(ra.client.state(), UplinkState::Connected);

    // The new talkgroup bridge works straight away (on TS1 at MASTER-B: TS2 there is in its
    // hang time after TG 3100).
    ra.send_call(&call(3_120_101, 9, true, 0x5AFE0002)).await;
    let got = rb.collect(Duration::from_millis(800)).await;
    assert_eq!(got.len(), 8, "{got:?}");
    assert!(got.iter().all(|d| d.dst == 9 && d.slot() == olu_core::Slot::One));

    // Changing one master restarts that master alone (its repeater is told to go).
    let r = h.daemon.apply(&next.replace("\"bravo\"", "\"bravo2\""), false).await.unwrap();
    assert_eq!(r.restarted, vec!["MASTER-B".to_string()]);
    let mut buf = [0u8; 512];
    let (n, _) = timeout(Duration::from_secs(2), rb.sock.recv_from(&mut buf)).await.unwrap().unwrap();
    assert!(buf[..n].starts_with(b"MSTCL"), "{:?}", &buf[..n.min(8)]);
    h.stop().await;
}
