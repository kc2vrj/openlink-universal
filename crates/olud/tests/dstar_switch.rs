//! XLX acknowledges a DCS disconnect with a blank-module NAK on the same port
//! the next link uses. Exercise a lost unlink and late replies across a config apply.
use olu_dstar::{dcs::Packet, Call};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

async fn recv(sock: &UdpSocket) -> (Packet, SocketAddr) {
    let mut buf = [0; 1024];
    let (n, from) = timeout(Duration::from_secs(4), sock.recv_from(&mut buf)).await.unwrap().unwrap();
    (Packet::parse(&buf[..n]).unwrap(), from)
}

#[tokio::test]
async fn dstar_echo_module_returns_the_complete_call() {
    use olu_dstar::{dextra, DvFrame, Header};
    let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config = format!(r#"
version = 1
[api]
enabled = false
[[system]]
name = "LOCAL"
mode = "dstar-reflector"
listen = "127.0.0.1:0"
callsign = "XRF999"
modules = "S"
[[system]]
name = "UP"
mode = "dstar-client"
protocol = "dcs"
listen = "127.0.0.1:0"
reflector = "{}"
reflector_callsign = "DCS998"
callsign = "N0OLU"
module = "Z"
echo_module = "Z"
[[dstar_bridge]]
name = "Test"
members = ["LOCAL:S", "UP:Z"]
"#, echo.local_addr().unwrap());
    let h = olud::start(olu_config::Config::from_toml(&config).unwrap()).await.unwrap();
    let (Packet::Link { call, target, .. }, up) = recv(&echo).await else { panic!("expected link") };
    echo.send_to(&Packet::Ack { call, target }.encode(), up).await.unwrap();
    let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local = h.addrs["LOCAL"];
    let station = Call::with_module("N0TEST", b'A');
    radio.send_to(&dextra::Packet::Link { call: station, target: b'S' }.encode(), local).await.unwrap();
    let mut buf = [0; 256];
    let n = timeout(Duration::from_secs(2), radio.recv(&mut buf)).await.unwrap().unwrap();
    assert!(matches!(dextra::Packet::parse(&buf[..n]), Some(dextra::Packet::Ack { .. })));
    timeout(Duration::from_secs(2), async {
        while !h.status.read().unwrap().systems["UP"].state.starts_with("linked") {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let header = Header {
        flags: [0; 3], rpt2: Call::new("XRF999 S"), rpt1: station, ur: Call::new("CQCQCQ"),
        my: Call::new("N0TEST"), suffix: *b"TEST", crc: [0; 2],
    };
    let stream_id = 0x8000;
    let start = DvFrame::Header { stream_id, header: Box::new(header) };
    radio.send_to(&start.encode(), local).await.unwrap();
    for seq in [0, 1, 0x42] {
        let frame = DvFrame::Voice { stream_id, seq, ambe: [seq; 9], data: [0; 3] };
        radio.send_to(&frame.encode(), local).await.unwrap();
    }
    // The remote echo server replays the original DCS packets inside the loop guard window.
    let mut recording = Vec::new();
    for _ in 0..3 {
        let (packet, _) = recv(&echo).await;
        recording.push(packet.encode());
    }
    for packet in recording {
        echo.send_to(&packet, up).await.unwrap();
    }
    let mut frames = Vec::new();
    timeout(Duration::from_secs(2), async {
        while frames.len() < 4 {
            let n = radio.recv(&mut buf).await.unwrap();
            if let Some(f) = DvFrame::parse(&buf[..n]) {
                frames.push(f);
            }
        }
    }).await.expect("echo must include a header and all three voice frames");
    let id = frames[0].stream_id();
    assert_ne!(id, stream_id);
    assert_ne!(id, 0);
    assert!(matches!(&frames[0], DvFrame::Header { header, .. } if header.rpt2 == Call::new("XRF999 S")));
    for (f, seq) in frames[1..].iter().zip([0, 1, 0x42]) {
        assert_eq!(*f, DvFrame::Voice { stream_id: id, seq, ambe: [seq; 9], data: [0; 3] });
    }
    tokio::join!(h.stop(), async {
        assert_eq!(recv(&echo).await, (Packet::Unlink { call }, up));
        echo.send_to(&Packet::Nak { call, target: b' ' }.encode(), up).await.unwrap();
    });
}

#[tokio::test]
async fn dstar_dcs_switch_waits_for_unlink_before_reusing_port() {
    let reflector = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local = UdpSocket::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let config = format!(r#"
version = 1
[[system]]
name = "UP"
mode = "dstar-client"
protocol = "dcs"
listen = "{local}"
reflector = "{}"
callsign = "N0OLU"
own_module = "C"
module = "S"
"#, reflector.local_addr().unwrap());
    let h = olud::start(olu_config::Config::from_toml(&config).unwrap()).await.unwrap();
    let call = Call::with_module("N0OLU", b'C');
    let unlink = Packet::Unlink { call };
    let receipt = Packet::Nak { call, target: b' ' }.encode();
    let ack_s = Packet::Ack { call, target: b'S' }.encode();
    let (packet, addr) = recv(&reflector).await;
    assert_eq!(addr, local);
    assert!(matches!(packet, Packet::Link { target: b'S', .. }));
    reflector.send_to(&ack_s, local).await.unwrap();
    let wait_linked = || async {
        timeout(Duration::from_secs(2), async {
            while !h.status.read().unwrap().systems["UP"].state.starts_with("linked") {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    };
    wait_linked().await;

    let next = config.replace("module = \"S\"", "module = \"I\"");
    let (result, ()) = tokio::join!(h.daemon.apply(&next, false), async {
        // The first unlink is lost. No link request may precede the retry.
        assert_eq!(recv(&reflector).await, (unlink.clone(), local));
        assert_eq!(recv(&reflector).await, (unlink.clone(), local));
        reflector.send_to(&receipt, local).await.unwrap();
    });
    result.unwrap();
    let (packet, addr) = recv(&reflector).await;
    assert_eq!(addr, local);
    assert!(matches!(packet, Packet::Link { target: b'I', .. }));
    reflector.send_to(&receipt, local).await.unwrap();
    reflector.send_to(&ack_s, local).await.unwrap();
    reflector.send_to(&Packet::Ack { call, target: b'I' }.encode(), local).await.unwrap();
    wait_linked().await;
    tokio::join!(h.stop(), async {
        assert_eq!(recv(&reflector).await, (unlink, local));
        reflector.send_to(&receipt, local).await.unwrap();
    });
}

/// Changing a link's module restarts that link alone: the bridge follows the new module and
/// nothing else restarts (a restart would reset the other systems' counters). Another system's
/// change restarts that system alone; only `[global]` restarts everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_change_relinks_without_restarting_the_rest() {
    let reflector = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    // A fixed port, as links have: the restarted link binds it again.
    let link = UdpSocket::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let config = format!(r#"
version = 1
[api]
enabled = false
[[system]]
name = "LOCAL"
mode = "dstar-reflector"
listen = "127.0.0.1:0"
callsign = "XRF999"
modules = "S"
[[system]]
name = "Y"
mode = "ysf-reflector"
listen = "127.0.0.1:0"
reflector_name = "Y"
[[system]]
name = "UP"
mode = "dstar-client"
protocol = "dcs"
listen = "{link}"
reflector = "{}"
callsign = "N0OLU"
own_module = "C"
module = "S"
[[dstar_bridge]]
name = "Test"
members = ["LOCAL:S", "UP:S"]
"#, reflector.local_addr().unwrap());
    let h = olud::start(olu_config::Config::from_toml(&config).unwrap()).await.unwrap();
    let call = Call::with_module("N0OLU", b'C');
    let (packet, up) = recv(&reflector).await;
    assert!(matches!(packet, Packet::Link { target: b'S', .. }));
    reflector.send_to(&Packet::Ack { call, target: b'S' }.encode(), up).await.unwrap();
    let linked = |m: &'static str| {
        let status = h.status.clone();
        async move {
            timeout(Duration::from_secs(3), async {
                while !status.read().unwrap().systems["UP"].state.starts_with("linked") {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap_or_else(|_| panic!("linked to {m}"));
        }
    };
    linked("S").await;
    // Traffic on another system, to see whether it was restarted.
    let probe = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    probe.send_to(b"YSFPN0OLU      ", h.addrs["Y"]).await.unwrap();
    let seen = |st: &olud::status::Status| st.systems["Y"].rx_packets + st.systems["Y"].dropped_malformed;
    timeout(Duration::from_secs(2), async {
        while seen(&h.status.read().unwrap()) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let before = seen(&h.status.read().unwrap());

    let next = config.replace("module = \"S\"", "module = \"I\"").replace("\"UP:S\"", "\"UP:I\"");
    let (report, ()) = tokio::join!(h.daemon.apply(&next, false), async {
        assert_eq!(recv(&reflector).await, (Packet::Unlink { call }, up));
        reflector.send_to(&Packet::Nak { call, target: b' ' }.encode(), up).await.unwrap();
    });
    let report = report.unwrap();
    assert!(report.applied && report.live, "{report:?}");
    assert_eq!(report.restarted, vec!["UP".to_string()], "only the link restarted");
    let (packet, from) = recv(&reflector).await;
    assert_eq!(from, up, "the same socket");
    assert!(matches!(packet, Packet::Link { target: b'I', .. }));
    reflector.send_to(&Packet::Ack { call, target: b'I' }.encode(), up).await.unwrap();
    linked("I").await;
    {
        let st = h.status.read().unwrap();
        assert!(seen(&st) >= before, "the YSF reflector was not restarted");
        let bridges = st.pass_bridges["dstar"].to_string();
        assert!(bridges.contains("\"room\":\"I\"") && !bridges.contains("\"system\":\"UP\",\"room\":\"S\""), "{bridges}");
    }
    assert!(h.daemon.cur.read().unwrap().text.contains("module = \"I\""));

    // Anything else changing still applies the whole configuration.
    let other = next.replace("reflector_name = \"Y\"", "reflector_name = \"Z\"");
    let r = h.daemon.apply(&other, false).await.unwrap();
    assert!(r.applied && r.live && r.restarted == vec!["Y".to_string()], "{r:?}");
    // [global] still restarts everything (the unchanged link is handed over, not relinked).
    let global = other.replace("version = 1\n", "version = 1\n[global]\nping_time_secs = 7\n");
    let r = h.daemon.apply(&global, false).await.unwrap();
    assert!(r.applied && !r.live, "{r:?}");
    tokio::join!(h.stop(), async {
        assert_eq!(recv(&reflector).await, (Packet::Unlink { call }, up));
        reflector.send_to(&Packet::Nak { call, target: b' ' }.encode(), up).await.unwrap();
    });
}
