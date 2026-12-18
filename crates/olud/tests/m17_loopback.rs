//! End-to-end on 127.0.0.1: two olud instances. A runs reflector REF and a client UP linked to
//! B's reflector HUB; an m17_bridge joins REF:A with UP:C. Test radios link to REF:A and HUB:C
//! over real UDP and must hear each other. No external network is touched.

use olu_config::Config;
use olu_m17::{Address, Lsf, Packet, StreamFrame, TypeField};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

struct Radio {
    sock: UdpSocket,
    reflector: SocketAddr,
    call: Address,
}

impl Radio {
    async fn link(call: &str, reflector: SocketAddr, module: char) -> Radio {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let call = Address::parse(call).unwrap();
        sock.send_to(&Packet::Conn { callsign: call, module }.encode(), reflector).await.unwrap();
        let r = Radio { sock, reflector, call };
        assert_eq!(r.next(|p| matches!(p, Packet::Ackn | Packet::Nack)).await, Packet::Ackn);
        r
    }

    /// Next packet matching `want`, answering PINGs along the way.
    async fn next(&self, want: impl Fn(&Packet) -> bool) -> Packet {
        let mut buf = [0u8; 256];
        loop {
            let (n, _) = timeout(Duration::from_secs(5), self.sock.recv_from(&mut buf)).await.expect("timed out").unwrap();
            let p = Packet::parse(&buf[..n]).expect("valid M17 packet");
            if let Packet::Ping { .. } = p {
                self.sock.send_to(&Packet::Pong { callsign: self.call }.encode(), self.reflector).await.unwrap();
            }
            if want(&p) {
                return p;
            }
        }
    }

    async fn talk(&self, dst: &str, sid: u16, frames: u16) {
        for i in 0..frames {
            let fn_ = if i + 1 == frames { i | 0x8000 } else { i };
            let f = StreamFrame {
                stream_id: sid,
                lsf: Lsf { dst: Address::parse(dst).unwrap(), src: self.call, type_field: TypeField::VOICE_3200, meta: [0; 14] },
                fn_,
                payload: [i as u8; 16],
            };
            self.sock.send_to(&f.encode(), self.reflector).await.unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    async fn hear(&self, frames: u16) -> Vec<StreamFrame> {
        let mut got = Vec::new();
        while got.len() < frames as usize {
            if let Packet::Stream(f) = self.next(|p| matches!(p, Packet::Stream(_))).await {
                got.push(f);
            }
        }
        got
    }
}

#[tokio::test]
async fn audio_crosses_a_bridged_uplink_both_ways() {
    let hub = olud::start(
        Config::from_toml(
            r#"
version = 1
[api]
enabled = false
[[system]]
name = "HUB"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-HUB"
modules = "C"
"#,
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let hub_addr = hub.addrs["HUB"];

    let a = olud::start(
        Config::from_toml(&format!(
            r#"
version = 1
[api]
enabled = false
[[system]]
name = "REF"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "AB"
[[system]]
name = "UP"
mode = "m17-client"
listen = "127.0.0.1:0"
reflector = "{hub_addr}"
callsign = "N0OLU"
module = "C"
[[m17_bridge]]
name = "A-C"
members = ["REF:A", "UP:C"]
"#
        ))
        .unwrap(),
    )
    .await
    .unwrap();
    let ref_addr = a.addrs["REF"];

    // Wait for UP to link to HUB.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while a.status.read().unwrap().systems["UP"].state != "linked" {
        assert!(std::time::Instant::now() < deadline, "uplink did not link");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let local = Radio::link("W1AW", ref_addr, 'A').await;
    let other_module = Radio::link("K1ABC", ref_addr, 'B').await;
    let remote = Radio::link("N0CALL", hub_addr, 'C').await;

    // Local → remote.
    let (_, heard) = tokio::join!(local.talk("M17-OLU A", 0x1234, 5), remote.hear(5));
    assert_eq!(heard.len(), 5);
    assert!(heard.iter().all(|f| f.stream_id == 0x1234 && f.lsf.src.to_string() == "W1AW"));
    assert_eq!(heard.iter().map(|f| f.payload[0]).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
    assert!(heard[4].is_last());
    assert_eq!(heard[0].lsf.dst.to_string(), "N0CALL", "hub addresses its own client");

    // Remote → local, after the bridge's stream ends.
    let (_, heard) = tokio::join!(remote.talk("M17-HUB C", 0x5678, 4), local.hear(4));
    assert!(heard.iter().all(|f| f.stream_id == 0x5678 && f.lsf.src.to_string() == "N0CALL"));
    assert!(heard[3].is_last());

    // Module B is not bridged: it hears nothing.
    let mut buf = [0u8; 256];
    let got = timeout(Duration::from_millis(300), async {
        loop {
            let (n, _) = other_module.sock.recv_from(&mut buf).await.unwrap();
            if let Ok(Packet::Stream(_)) = Packet::parse(&buf[..n]) {
                return;
            }
        }
    })
    .await;
    assert!(got.is_err(), "unbridged module received audio");

    // Last heard records the M17 calls by callsign.
    let heard_w1aw = a.status.read().unwrap().last_heard.iter().any(|h| h.protocol == "m17" && h.src_callsign.as_deref() == Some("W1AW") && h.module == Some('A'));
    assert!(heard_w1aw);

    a.stop().await;
    // The hub sees the uplink unlink on shutdown.
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.stop().await;
}

/// A reflector given by hostname links. `localhost` has an IPv6 address too: the IPv4 one must be
/// taken for an IPv4 socket.
#[tokio::test]
async fn client_reflector_by_hostname() {
    let hub = olud::start(
        Config::from_toml(
            r#"
version = 1
[api]
enabled = false
[[system]]
name = "HUB"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-HUB"
modules = "C"
"#,
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let port = hub.addrs["HUB"].port();
    let a = olud::start(
        Config::from_toml(&format!(
            r#"
version = 1
[api]
enabled = false
[[system]]
name = "UP"
mode = "m17-client"
listen = "127.0.0.1:0"
reflector = "localhost:{port}"
callsign = "N0OLU"
module = "C"
"#
        ))
        .unwrap(),
    )
    .await
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while a.status.read().unwrap().systems["UP"].state != "linked" {
        assert!(std::time::Instant::now() < deadline, "uplink did not link");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
