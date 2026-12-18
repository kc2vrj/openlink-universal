//! End-to-end on 127.0.0.1: an IPSC peer and an IPSC master in one daemon, each bridged to a
//! Homebrew master with a simulated repeater on it. A call from one repeater crosses the IPSC
//! link and reaches the other. No external network is touched.

use olu_codec::ambe2::params_to_dmr;
use olu_dmr::burst::{classify, Burst, CallBuilder};
use olu_dmr::hbp::{Dmrd, PeerConfig};
use olu_dmr::lc::Lc;
use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
use olu_dmr::Output;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::timeout;

struct Repeater {
    sock: UdpSocket,
    client: PeerClient,
}

impl Repeater {
    async fn connect(id: u32, master: SocketAddr) -> Repeater {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client = PeerClient::new(PeerClientConfig {
            radio_id: id,
            master,
            passphrase: b"passw0rd".to_vec(),
            config: PeerConfig { callsign: "N0CALL".into(), ..Default::default() },
            options: None,
            loose: false,
            max_missed: 3,
            acls: vec![],
        });
        let mut r = Repeater { sock, client };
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

    async fn collect(&mut self, dur: Duration) -> Vec<Dmrd> {
        let mut got = vec![];
        let end = Instant::now() + dur;
        let mut buf = [0u8; 512];
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match timeout(left, self.sock.recv_from(&mut buf)).await {
                Ok(Ok((n, from))) => {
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

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Voice frames that survive the trip through IPSC's 49-bit form unchanged.
fn frames(n: u8) -> [[u8; 9]; 3] {
    let f = |k: u8| params_to_dmr(&[n, k, 0x5A, n ^ k, 0x0F, 0xF0, 0x80]);
    [f(1), f(2), f(3)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_crosses_an_ipsc_link() {
    let ipsc_port = free_udp_port();
    let cfg = format!(
        r#"
version = 1
[api]
enabled = false

[[system]]
name = "H1"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "passw0rd"

[[system]]
name = "H2"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "passw0rd"

[[system]]
name = "IM"
mode = "ipsc-master"
listen = "127.0.0.1:{ipsc_port}"
peer_id = 312998
keepalive_secs = 1
passphrase = "1A2B3C"

[[system]]
name = "IP"
mode = "ipsc-peer"
listen = "127.0.0.1:0"
master = "127.0.0.1:{ipsc_port}"
peer_id = 312999
keepalive_secs = 1
passphrase = "1A2B3C"

[[bridge]]
name = "OUT"
[[bridge.rule]]
system = "H1"
ts = 2
tgid = 9
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "IP"
ts = 2
tgid = 9
active = true
timeout_secs = 0
timer_type = "NONE"

[[bridge]]
name = "IN"
[[bridge.rule]]
system = "IM"
ts = 2
tgid = 9
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "H2"
ts = 2
tgid = 9
active = true
timeout_secs = 0
timer_type = "NONE"
"#
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    // The IPSC peer registers with the IPSC master.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let linked = h.status.read().unwrap().systems.get("IP").is_some_and(|s| s.state == "linked");
        let joined = h.status.read().unwrap().systems.get("IM").is_some_and(|s| s.peers.iter().any(|p| p.peer_id == 312_999));
        if linked && joined {
            break;
        }
        assert!(Instant::now() < deadline, "IPSC peer did not register");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let tx = Repeater::connect(1_234_501, h.addrs["H1"]).await;
    let mut rx = Repeater::connect(1_234_502, h.addrs["H2"]).await;
    let lc = Lc::new([0, 0, 0], 9, 1_234_567);
    let mut cb = CallBuilder::new(lc, 1, true, 0xABCD);
    let mut call = vec![cb.header()];
    for n in 0..12 {
        call.push(cb.voice(&frames(n)));
    }
    call.push(cb.terminator());
    for f in &call {
        tx.send_all(tx.client.send_dmrd(f)).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let got = rx.collect(Duration::from_secs(3)).await;
    let voice: Vec<[[u8; 9]; 3]> = got.iter().filter_map(|d| if let Burst::Voice { frames, .. } = classify(d) { Some(frames) } else { None }).collect();
    assert!(matches!(classify(&got[0]), Burst::Header(Some(l)) if l.dst() == 9 && l.src() == 1_234_567), "{:?}", got.first());
    assert_eq!(voice, (0..12).map(frames).collect::<Vec<_>>());
    assert!(got.iter().any(|d| matches!(classify(d), Burst::Terminator)));
    assert!(got.iter().all(|d| d.src == 1_234_567 && d.dst == 9 && d.slot() == olu_core::Slot::Two));
    h.stop().await;
}

#[tokio::test]
async fn a_bad_ipsc_key_in_a_file_stops_the_system() {
    let file = std::env::temp_dir().join(format!("olu-ipsc-key-{}-{}", std::process::id(), rand::random::<u64>()));
    std::fs::write(&file, "not a hex key").unwrap();
    let cfg = format!("version = 1\n[api]\nenabled = false\n[[system]]\nname = \"IP\"\nmode = \"ipsc-peer\"\nlisten = \"127.0.0.1:0\"\nmaster = \"127.0.0.1:9\"\npeer_id = 1\npassphrase_file = \"{}\"\n", file.display());
    let r = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await;
    std::fs::remove_file(&file).unwrap();
    let e = r.err().expect("refused").to_string();
    assert!(e.contains("hex"), "{e}");
}
