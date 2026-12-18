//! An EchoLink node on loopback: a fake directory server lists the node and its stations; the
//! stations are plain UDP sockets on their own loopback addresses (each on the fixed EchoLink
//! ports of that address), and a USRP peer stands for the rest of the bridge.

use olu_codec::gsm::{Decoder, Encoder};
use olu_echolink::packet::{self, Control, Text, Voice};
use olu_iax2::{Dial, Endpoint, EndpointConfig, Event, Output, Profile, Target};
use olu_usrp::packet::Packet;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// The node's own entry is KC0OLU-R, node 1234; stations N0STA..N3STA are at 127.0.0.2..5.
const DIRECTORY: &[u8] = include_bytes!("fixtures/echolink-dir.txt");
const OWN_NODE: u64 = 1234;

/// The node binds ephemeral ports instead of 5198/5199 (debug builds only).
fn test_ports() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| std::env::set_var("OLU_TEST_ECHOLINK_PORTS", "1"));
}

/// A directory server on loopback: `OK` to logins, the fixture to list requests.
fn fake_directory() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            c.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = [0u8; 1024];
            let n = c.read(&mut buf).unwrap_or(0);
            match buf[..n].first() {
                Some(b'l') => {
                    let _ = c.write_all(b"OK");
                }
                Some(b'F') => {
                    let _ = c.write_all(DIRECTORY);
                }
                _ => {}
            }
        }
    });
    addr
}

const ECHOLINK: &str = "[[system]]\nname = \"ECHOLINK\"\nmode = \"echolink\"\nlisten = \"127.0.0.1:5198\"\ncallsign = \"KC0OLU-R\"\nsysop_name = \"KC0OLU\"\npassphrase = \"testpass\"\nwelcome = \"Welcome to the test node\"\n";

fn config(extra: &str) -> olu_config::Config {
    test_ports();
    let dir = fake_directory();
    let text = format!("version = 1\n[api]\nlisten = \"127.0.0.1:0\"\n{ECHOLINK}servers = [\"{dir}\"]\n{extra}");
    olu_config::Config::from_toml(&text).unwrap()
}

/// The USRP system and its bridge with the node, and the peer's socket.
async fn with_usrp_peer() -> (UdpSocket, String) {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let extra = format!(
        "[[system]]\nname = \"USRP\"\nmode = \"usrp\"\nlisten = \"127.0.0.1:0\"\nremote = \"{}\"\n[[analog_bridge]]\nname = \"B\"\nmembers = [\"ECHOLINK\", \"USRP\"]\n",
        peer.local_addr().unwrap()
    );
    (peer, extra)
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(15), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn echolink_status(h: &olud::Handle) -> Value {
    h.status.read().unwrap().systems.get("ECHOLINK").map(|s| s.echolink.clone()).unwrap_or(Value::Null)
}

/// The node's control socket, from its status.
async fn control_addr(h: &olud::Handle) -> SocketAddr {
    until("the node's status", || echolink_status(h)["control_listen"].is_string()).await;
    echolink_status(h)["control_listen"].as_str().unwrap().parse().unwrap()
}

async fn logged_in(h: &olud::Handle) {
    until("the directory login and list", || echolink_status(h)["login"]["logged_in"] == true && echolink_status(h)["login"]["own_node"] == OWN_NODE).await;
}

#[derive(Default)]
struct Heard {
    sdes: usize,
    byes: usize,
    info: Vec<String>,
    voice: Vec<Voice>,
}

/// A station on the EchoLink ports of its own loopback address.
struct Station {
    callsign: &'static str,
    ctl: Arc<UdpSocket>,
    vox: Arc<UdpSocket>,
    heard: Arc<Mutex<Heard>>,
}

impl Station {
    async fn start(callsign: &'static str, ip: &str) -> Station {
        let ctl = Arc::new(UdpSocket::bind(format!("{ip}:5199")).await.unwrap());
        let vox = Arc::new(UdpSocket::bind(format!("{ip}:5198")).await.unwrap());
        let heard = Arc::new(Mutex::new(Heard::default()));
        let (c, h) = (ctl.clone(), heard.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, _)) = c.recv_from(&mut buf).await {
                match packet::parse_control(&buf[..n]) {
                    Control::Sdes { .. } => h.lock().unwrap().sdes += 1,
                    Control::Bye => h.lock().unwrap().byes += 1,
                    Control::Other => {}
                }
            }
        });
        let (v, h) = (vox.clone(), heard.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, _)) = v.recv_from(&mut buf).await {
                if let Some(p) = packet::parse_voice(&buf[..n]) {
                    h.lock().unwrap().voice.push(p);
                } else if let Some(Text::Info(t)) = packet::parse_text(&buf[..n]) {
                    h.lock().unwrap().info.push(t);
                }
            }
        });
        Station { callsign, ctl, vox, heard }
    }

    async fn connect(&self, node: SocketAddr) {
        self.ctl.send_to(&packet::sdes(self.callsign, "Test Op", None), node).await.unwrap();
        until("the node's answer", || {
            let h = self.heard.lock().unwrap();
            h.sdes > 0 && !h.info.is_empty()
        })
        .await;
    }

    /// `packets` voice packets (80 ms each) of a 600 Hz tone, at the real pace.
    async fn talk(&self, node_voice: SocketAddr, packets: u16) {
        let mut enc = Encoder::new();
        let mut i = 0usize;
        for seq in 0..packets {
            let mut frames = [[0u8; 33]; 4];
            for f in frames.iter_mut() {
                let pcm: Vec<i16> = (0..160).map(|k| (((k + i * 160) as f64 * 2.0 * std::f64::consts::PI * 600.0 / 8000.0).sin() * 8000.0) as i16).collect();
                *f = enc.encode(&pcm);
                i += 1;
            }
            self.vox.send_to(&packet::voice(&Voice { seq, ssrc: 77, frames }), node_voice).await.unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    fn voice_packets(&self) -> usize {
        self.heard.lock().unwrap().voice.len()
    }
}

/// Mean absolute sample of the decoded voice a station heard.
fn loudness(voice: &[Voice]) -> f64 {
    let mut dec = Decoder::new();
    let samples: Vec<i16> = voice.iter().flat_map(|v| v.frames.iter().filter_map(|f| dec.decode(f)).flatten().collect::<Vec<i16>>()).collect();
    samples.iter().map(|s| f64::from(*s).abs()).sum::<f64>() / samples.len().max(1) as f64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn station_connects_and_hears_the_bridge() {
    let (peer, extra) = with_usrp_peer().await;
    let h = olud::start(config(&extra)).await.unwrap();
    let ctl = control_addr(&h).await;
    logged_in(&h).await;
    let st = Station::start("N0STA", "127.0.0.2").await;
    st.connect(ctl).await;
    {
        let heard = st.heard.lock().unwrap();
        let info = heard.info.join("\n");
        assert!(info.contains("Welcome to the test node") && info.contains("N0STA"), "{info}");
    }
    // The USRP peer talks for 1 s.
    let usrp = h.addrs["USRP"];
    for seq in 0..50u32 {
        let pcm: Vec<u8> = (0..160).flat_map(|k| ((((k + seq as usize * 160) as f64 * 0.47).sin() * 8000.0) as i16).to_le_bytes()).collect();
        peer.send_to(&Packet::voice(seq, 0, &pcm).encode(), usrp).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    peer.send_to(&Packet::unkey(50, 0).encode(), usrp).await.unwrap();
    until("bridge audio at the station", || st.voice_packets() >= 8).await;
    let loud = loudness(&st.heard.lock().unwrap().voice);
    assert!(loud > 500.0, "the station heard silence ({loud})");
    h.stop().await;
    // Stopping says goodbye.
    until("a BYE on stop", || st.heard.lock().unwrap().byes > 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn station_audio_reaches_the_bridge() {
    let (peer, extra) = with_usrp_peer().await;
    let h = olud::start(config(&extra)).await.unwrap();
    let ctl = control_addr(&h).await;
    logged_in(&h).await;
    let st = Station::start("N1STA", "127.0.0.3").await;
    st.connect(ctl).await;
    let got = Arc::new(Mutex::new((0usize, false)));
    let g = got.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        while let Ok((n, _)) = peer.recv_from(&mut buf).await {
            if let Some(p) = Packet::parse(&buf[..n]) {
                let mut g = g.lock().unwrap();
                if p.is_voice() {
                    g.0 += 1;
                } else if p.is_unkey() {
                    g.1 = true;
                }
            }
        }
    });
    st.talk(h.addrs["ECHOLINK"], 13).await;
    until("station audio at the USRP peer", || got.lock().unwrap().0 >= 40).await;
    until("the end of the over at the USRP peer", || got.lock().unwrap().1).await;
    // The over is in the recent calls, credited to the station, with its length.
    until("an ended last-heard entry", || {
        h.status.read().unwrap().last_heard.iter().any(|c| c.protocol == "echolink" && c.system == "ECHOLINK" && c.src_callsign.as_deref() == Some("N1STA") && c.duration_ms.is_some())
    })
    .await;
    {
        let st_ = h.status.read().unwrap();
        assert_eq!(st_.last_heard.iter().filter(|c| c.system == "ECHOLINK").count(), 1, "one entry per over: {:?}", st_.last_heard);
        let sys = &st_.systems["ECHOLINK"];
        assert!(sys.rx_packets >= 13 && sys.tx_packets >= 2, "rx {} tx {}", sys.rx_packets, sys.tx_packets);
    }
    h.stop().await;
}

async fn http_get(addr: SocketAddr, path: &str) -> Value {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    serde_json::from_str(body).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_lists_stations_and_login() {
    let h = olud::start(config("")).await.unwrap();
    let ctl = control_addr(&h).await;
    logged_in(&h).await;
    let st = Station::start("N2STA", "127.0.0.4").await;
    st.connect(ctl).await;
    until("the station in the status", || echolink_status(&h)["stations"][0]["callsign"] == "N2STA").await;
    let v = http_get(h.api_addr.unwrap(), "/api/v1/systems").await;
    let el = &v["ECHOLINK"];
    assert_eq!(el["mode"], "echolink");
    assert_eq!(el["state"], "logged in, 1 station(s)");
    assert_eq!(el["echolink"]["stations"][0]["callsign"], "N2STA");
    assert_eq!(el["echolink"]["stations"][0]["node"], 2003);
    assert_eq!(el["echolink"]["login"]["logged_in"], true);
    assert_eq!(el["echolink"]["login"]["own_node"], OWN_NODE);
    assert!(!v.to_string().contains("testpass"), "the password is in the status");
    // The topology puts it with the analog systems.
    let topo = http_get(h.api_addr.unwrap(), "/api/v1/topology").await;
    let sys = topo["systems"].as_array().unwrap().iter().find(|s| s["name"] == "ECHOLINK").unwrap().clone();
    assert_eq!(sys["family"], "analog");
    assert_eq!(sys["up"], true);
    h.stop().await;
}

/// A node on the IAX2 linking network, driven by its own task: it links to the hub and records
/// what it hears.
struct Node {
    events: Arc<Mutex<Vec<Event>>>,
    text: mpsc::UnboundedSender<String>,
}

impl Node {
    async fn start(number: &str, hub: SocketAddr) -> Node {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut c = EndpointConfig::new(Profile::Allstar, number);
        c.dial.push(Dial { peer: Target::Addr(hub), user: "radio".into(), secret: None, exten: "41001".into(), context: None, caller: None });
        let mut ep = Endpoint::new(c, Instant::now());
        let events = Arc::new(Mutex::new(Vec::new()));
        let (text, mut rx) = mpsc::unbounded_channel::<String>();
        let ev = events.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            loop {
                let out = tokio::select! {
                    r = sock.recv_from(&mut buf) => { let (n, from) = r.unwrap(); ep.handle(&buf[..n], from, Instant::now()) }
                    Some(t) = rx.recv() => ep.send_text(None, &t, Instant::now()),
                    _ = tick.tick() => ep.tick(Instant::now()),
                };
                for o in out {
                    match o {
                        Output::Send(a, b) => {
                            let _ = sock.send_to(&b, a).await;
                        }
                        Output::Event(e) => ev.lock().unwrap().push(e),
                        Output::Received(_) | Output::Verify { .. } => {}
                    }
                }
            }
        });
        Node { events, text }
    }

    fn up(&self) -> bool {
        self.events.lock().unwrap().iter().any(|e| matches!(e, Event::CallUp { .. }))
    }

    fn down(&self) -> bool {
        self.events.lock().unwrap().iter().any(|e| matches!(e, Event::CallDown { remote, .. } if remote == "41001"))
    }
}

const HUB: &str = "[[system]]\nname = \"HUB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\nverify_ip = false\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_drops_a_node_that_links_our_echolink_node() {
    let h = olud::start(config(HUB)).await.unwrap();
    logged_in(&h).await;
    let hub = h.addrs["HUB"];
    let (a, b) = (Node::start("4001", hub).await, Node::start("4002", hub).await);
    until("two links", || a.up() && b.up()).await;
    // 4002 reports another link only: it stays.
    b.text.send("L T2000".into()).unwrap();
    // 4001 reports our EchoLink node linked to it: a loop.
    a.text.send(format!("L T2000,T3{OWN_NODE:06}")).unwrap();
    until("the hub to drop 4001", || a.down()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!b.down(), "4002 was dropped too");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn station_linked_through_the_hub_is_refused() {
    let h = olud::start(config(HUB)).await.unwrap();
    let ctl = control_addr(&h).await;
    logged_in(&h).await;
    let a = Node::start("4001", h.addrs["HUB"]).await;
    until("the link", || a.up()).await;
    // 4001 has N3STA (node 2004) linked to it.
    a.text.send("L T3002004".into()).unwrap();
    until("the hub status to show it", || h.status.read().unwrap().systems["HUB"].hub.to_string().contains("T3002004")).await;
    let st = Station::start("N3STA", "127.0.0.5").await;
    st.ctl.send_to(&packet::sdes("N3STA", "Test Op", None), ctl).await.unwrap();
    until("a BYE", || st.heard.lock().unwrap().byes > 0).await;
    assert_eq!(st.heard.lock().unwrap().sdes, 0);
    assert!(echolink_status(&h)["stations"].as_array().unwrap().is_empty());
    h.stop().await;
}
