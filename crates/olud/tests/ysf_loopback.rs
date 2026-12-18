//! End-to-end on 127.0.0.1: daemon A runs YSF reflector YREF and client YUP linked to daemon B's
//! reflector HUB; a ysf_bridge joins YREF and YUP. Test gateways on YREF and HUB must hear each
//! other over real UDP. No external network is touched.

use olu_config::Config;
use olu_ysf::fich::{Fich, DT_VD_MODE2, FI_COMMUNICATIONS, FI_HEADER, FI_TERMINATOR};
use olu_ysf::frame::SYNC;
use olu_ysf::{Callsign, DataFrame, Packet};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

struct Gateway {
    sock: UdpSocket,
    reflector: SocketAddr,
    call: Callsign,
}

impl Gateway {
    async fn link(call: &str, reflector: SocketAddr) -> Gateway {
        let g = Gateway { sock: UdpSocket::bind("127.0.0.1:0").await.unwrap(), reflector, call: Callsign::new(call) };
        g.sock.send_to(&Packet::Poll(g.call).encode(), reflector).await.unwrap();
        let mut buf = [0u8; 256];
        let (n, _) = timeout(Duration::from_secs(5), g.sock.recv_from(&mut buf)).await.unwrap().unwrap();
        assert!(matches!(Packet::parse(&buf[..n]), Some(Packet::Poll(_))));
        g
    }

    async fn talk(&self, src: &str, frames: u8) {
        for i in 0..frames {
            let fi = if i == 0 { FI_HEADER } else if i + 1 == frames { FI_TERMINATOR } else { FI_COMMUNICATIONS };
            let mut radio = [0u8; 120];
            radio[..5].copy_from_slice(&SYNC);
            radio[5..30].copy_from_slice(&Fich { fi, dt: DT_VD_MODE2, ft: 6, fn_: i % 7, ..Default::default() }.encode());
            radio[30..].fill(i);
            let f = DataFrame { gateway: self.call, src: Callsign::new(src), dst: Callsign::new("ALL"), counter: i, eot: fi == FI_TERMINATOR, radio, stream_id: 0 };
            self.sock.send_to(&f.encode(), self.reflector).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn hear(&self, frames: usize) -> Vec<DataFrame> {
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while got.len() < frames {
            let (n, _) = timeout(Duration::from_secs(5), self.sock.recv_from(&mut buf)).await.expect("timed out").unwrap();
            if let Some(Packet::Data(d)) = Packet::parse(&buf[..n]) {
                got.push(*d);
            }
        }
        got
    }
}

#[tokio::test]
async fn ysf_audio_crosses_a_bridged_uplink_both_ways() {
    let hub = olud::start(Config::from_toml("version = 1\n[api]\nenabled = false\n[[system]]\nname = \"HUB\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"HUB\"\npoll_name = \"HUB\"\n").unwrap()).await.unwrap();
    let hub_addr = hub.addrs["HUB"];
    let a = olud::start(
        Config::from_toml(&format!(
            "version = 1\n[api]\nenabled = false\n\
             [[system]]\nname = \"YREF\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"OLU\"\n\
             [[system]]\nname = \"YUP\"\nmode = \"ysf-client\"\nlisten = \"127.0.0.1:0\"\nreflector = \"{hub_addr}\"\ncallsign = \"N0OLU\"\n\
             [[ysf_bridge]]\nname = \"Y\"\nmembers = [\"YREF\", \"YUP\"]\n"
        ))
        .unwrap(),
    )
    .await
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !a.status.read().unwrap().systems["YUP"].state.starts_with("linked") {
        assert!(std::time::Instant::now() < deadline, "uplink did not link");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let local = Gateway::link("G0LOC", a.addrs["YREF"]).await;
    let remote = Gateway::link("G0REM", hub_addr).await;

    let (_, heard) = tokio::join!(local.talk("W1AW", 6), remote.hear(6));
    assert!(heard.iter().all(|f| f.src.text() == "W1AW" && f.gateway.text() == "N0OLU"), "the uplink re-gateways frames as itself");
    assert_eq!(heard.iter().map(|f| f.radio[30]).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
    assert!(heard[5].is_end());

    let (_, heard) = tokio::join!(remote.talk("N0CALL", 5), local.hear(5));
    assert!(heard.iter().all(|f| f.src.text() == "N0CALL"));
    assert_eq!(heard[0].fich().unwrap().fi, FI_HEADER);

    let heard_w1aw = a.status.read().unwrap().last_heard.iter().any(|h| h.protocol == "ysf" && h.src_callsign.as_deref() == Some("W1AW"));
    assert!(heard_w1aw);
    a.stop().await;
    hub.stop().await;
}
