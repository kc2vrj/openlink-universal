//! An AllStar hub on loopback: nodes (plain IAX2 endpoints on their own sockets) link to it and
//! hear each other.

use olu_core::PcmFrame;
use olu_iax2::{Accept, Dial, Endpoint, EndpointConfig, Event, Output, Profile, Target};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

#[derive(Default)]
struct Heard {
    audio: Vec<PcmFrame>,
    events: Vec<Event>,
}

enum Cmd {
    Talk(usize, u32),
    Text(String),
}

/// A node: an AllStar endpoint on a loopback socket, driven by its own task.
struct Node {
    addr: SocketAddr,
    heard: Arc<Mutex<Heard>>,
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Node {
    async fn start(number: &str, dial: Option<SocketAddr>, accept: Option<&str>) -> Node {
        Node::start_to(number, dial.map(|a| (a, "41001")), accept).await
    }

    async fn start_to(number: &str, dial: Option<(SocketAddr, &str)>, accept: Option<&str>) -> Node {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let mut c = EndpointConfig::new(Profile::Allstar, number);
        if let Some((to, exten)) = dial {
            c.dial.push(Dial { peer: Target::Addr(to), user: "radio".into(), secret: None, exten: exten.into(), context: None, caller: None });
        }
        if let Some(n) = accept {
            c.accept.push(Accept { user: "radio".into(), secret: None, exten: number.into(), from: vec![n.into()] });
        }
        let mut ep = Endpoint::new(c, Instant::now());
        let heard = Arc::new(Mutex::new(Heard::default()));
        let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
        let h = heard.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            let mut talking: Option<(usize, u32, usize)> = None;
            loop {
                let out = tokio::select! {
                    r = sock.recv_from(&mut buf) => { let (n, from) = r.unwrap(); ep.handle(&buf[..n], from, Instant::now()) }
                    Some(c) = rx.recv() => match c {
                        Cmd::Talk(n, id) => { talking = Some((n, id, 0)); vec![] }
                        Cmd::Text(t) => ep.send_text(None, &t, Instant::now()),
                    },
                    _ = tick.tick() => {
                        let mut o = ep.tick(Instant::now());
                        if let Some((n, id, i)) = talking {
                            let last = i == n;
                            let pcm = if last { vec![] } else { (0..160).flat_map(|k| ((((k + i * 160) as f64 * 0.3).sin() * 6000.0) as i16).to_le_bytes()).collect() };
                            o.extend(ep.send_frame(&PcmFrame { stream_id: id, pcm, last, ..Default::default() }, Instant::now()));
                            talking = if last { None } else { Some((n, id, i + 1)) };
                        }
                        o
                    }
                };
                for o in out {
                    match o {
                        Output::Send(a, b) => { let _ = sock.send_to(&b, a).await; }
                        Output::Received(f) => h.lock().unwrap().audio.push(f),
                        Output::Event(e) => h.lock().unwrap().events.push(e),
                        Output::Verify { .. } => {}
                    }
                }
            }
        });
        Node { addr, heard, tx }
    }

    fn voice(&self) -> usize {
        self.heard.lock().unwrap().audio.iter().filter(|f| !f.last && !f.pcm.is_empty()).count()
    }

    fn texts(&self) -> Vec<String> {
        self.heard.lock().unwrap().events.iter().filter_map(|e| match e { Event::Text { text, .. } => Some(text.clone()), _ => None }).collect()
    }

    fn up(&self) -> bool {
        self.heard.lock().unwrap().events.iter().any(|e| matches!(e, Event::CallUp { .. }))
    }
}

fn config(extra_hub: &str, extra: &str) -> olu_config::Config {
    let text = format!("version = 1\n[api]\nlisten = \"127.0.0.1:0\"\n[[system]]\nname = \"HUB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\nverify_ip = false\n{extra_hub}\n{extra}");
    olu_config::Config::from_toml(&text).unwrap()
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_relays_between_nodes() {
    let h = olud::start(config("", "")).await.unwrap();
    let hub = h.addrs["HUB"];
    let (a, b, c) = (Node::start("4001", Some(hub), None).await, Node::start("4002", Some(hub), None).await, Node::start("4003", Some(hub), None).await);
    until("three links", || a.up() && b.up() && c.up()).await;
    a.tx.send(Cmd::Talk(50, 11)).unwrap();
    until("relay to 4002 and 4003", || b.voice() >= 45 && c.voice() >= 45).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(a.voice(), 0, "4001 heard itself");
    assert!(b.heard.lock().unwrap().audio.iter().any(|f| f.last), "4002 never heard the end");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_sends_link_list() {
    let h = olud::start(config("", "")).await.unwrap();
    let hub = h.addrs["HUB"];
    let (a, b, c) = (Node::start("4001", Some(hub), None).await, Node::start("4002", Some(hub), None).await, Node::start("4003", Some(hub), None).await);
    until("three links", || a.up() && b.up() && c.up()).await;
    until("a full list at 4002", || b.texts().iter().any(|t| t.starts_with("L ") && t.contains("T4001") && t.contains("T4003"))).await;
    assert!(b.texts().iter().filter(|t| t.starts_with("L ")).all(|t| !t.contains("4002")), "{:?}", b.texts());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_answers_key_query() {
    let h = olud::start(config("", "")).await.unwrap();
    let a = Node::start("4001", Some(h.addrs["HUB"]), None).await;
    until("link", || a.up()).await;
    a.tx.send(Cmd::Text("K? * 4001 0 0".into())).unwrap();
    until("key reply", || a.texts().iter().any(|t| t.starts_with("K 4001 41001 0 "))).await;
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_dials_its_links() {
    let far = Node::start("4004", None, Some("41001")).await;
    let h = olud::start(config(&format!("links = [\"4004@{}\"]", far.addr), "")).await.unwrap();
    until("the hub's link", || far.up()).await;
    let st = h.status.read().unwrap().systems["HUB"].hub.clone();
    assert!(st.to_string().contains("4004"), "{st}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_on_another_allstar_system_is_refused() {
    let other = "[[system]]\nname = \"ALLSTAR\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1999\"\nlisten = \"127.0.0.1:0\"\n[[system.accept]]\nexten = \"1999\"\nfrom = [\"4001\"]\n";
    let h = olud::start(config("", other)).await.unwrap();
    // 4001 links to 1999 first.
    let mut c = EndpointConfig::new(Profile::Allstar, "4001");
    c.dial.push(Dial { peer: Target::Addr(h.addrs["ALLSTAR"]), user: "radio".into(), secret: None, exten: "1999".into(), context: None, caller: None });
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut ep = Endpoint::new(c, Instant::now());
    let mut buf = vec![0u8; 4096];
    let t = Instant::now();
    let mut linked = false;
    while !linked {
        assert!(t.elapsed() < Duration::from_secs(10), "no link to 1999");
        let out = tokio::select! {
            r = sock.recv_from(&mut buf) => { let (n, f) = r.unwrap(); ep.handle(&buf[..n], f, Instant::now()) }
            _ = tokio::time::sleep(Duration::from_millis(20)) => ep.tick(Instant::now()),
        };
        for o in out {
            match o {
                Output::Send(a, b) => { sock.send_to(&b, a).await.unwrap(); }
                Output::Event(Event::CallUp { .. }) => linked = true,
                _ => {}
            }
        }
    }
    // Now to the hub, from the same node number.
    ep.link(Dial { peer: Target::Addr(h.addrs["HUB"]), user: "radio".into(), secret: None, exten: "41001".into(), context: None, caller: None }, Instant::now());
    let mut refused = None;
    while refused.is_none() {
        assert!(t.elapsed() < Duration::from_secs(10), "the hub took 4001");
        let out = tokio::select! {
            r = sock.recv_from(&mut buf) => { let (n, f) = r.unwrap(); ep.handle(&buf[..n], f, Instant::now()) }
            _ = tokio::time::sleep(Duration::from_millis(20)) => ep.tick(Instant::now()),
        };
        for o in out {
            match o {
                Output::Send(a, b) => { sock.send_to(&b, a).await.unwrap(); }
                Output::Event(e @ (Event::CallDown { .. } | Event::Rejected { .. })) => refused = Some(format!("{e:?}")),
                Output::Event(Event::CallUp { remote, .. }) if remote == "41001" => panic!("the hub answered 4001"),
                _ => {}
            }
        }
    }
    assert!(refused.unwrap().contains("already linked through ALLSTAR"));
    h.stop().await;
}

const ALLSTAR: &str = "[[system]]\nname = \"ALLSTAR\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1999\"\nlisten = \"127.0.0.1:0\"\n[[system.accept]]\nexten = \"1999\"\nfrom = [\"4005\", \"4001\"]\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_audio_reaches_its_bridge() {
    for member in ["HUB", "HUB:41001"] {
        let h = olud::start(config("", &format!("{ALLSTAR}[[analog_bridge]]\nname = \"B\"\nmembers = [\"{member}\", \"ALLSTAR\"]\n"))).await.unwrap();
        let far = Node::start_to("4005", Some((h.addrs["ALLSTAR"], "1999")), None).await;
        let a = Node::start("4001", Some(h.addrs["HUB"]), None).await;
        until("links", || far.up() && a.up()).await;
        a.tx.send(Cmd::Talk(50, 21)).unwrap();
        until(&format!("hub audio across the bridge ({member})"), || far.voice() >= 40).await;
        // And back, once the bridge is free (the hub's transmission has ended there).
        until("the end of the hub's transmission", || far.heard.lock().unwrap().audio.iter().any(|f| f.last)).await;
        far.tx.send(Cmd::Talk(50, 22)).unwrap();
        until(&format!("bridge audio to the hub ({member})"), || a.voice() >= 40).await;
        h.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_accept_does_not_narrow_a_hub() {
    let h = olud::start(config("", "")).await.unwrap();
    h.stop().await;
    let text = "version = 1\n[api]\nlisten = \"127.0.0.1:0\"\n[[system]]\nname = \"HUB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[[system.accept]]\nexten = \"41001\"\nfrom = [\"4009\"]\n[system.hub]\nregister = false\nverify_ip = false\n";
    let h = olud::start(olu_config::Config::from_toml(text).unwrap()).await.unwrap();
    let a = Node::start("4001", Some(h.addrs["HUB"]), None).await;
    until("4001 let in", || a.up()).await;
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_drops_its_own_link_to_a_node_linked_elsewhere() {
    // 4001 accepts the hub's call, and is also linked to 1999 on this server.
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let h = olud::start(config(&format!("links = [\"4001@{addr}\"]"), ALLSTAR)).await.unwrap();
    let mut c = EndpointConfig::new(Profile::Allstar, "4001");
    c.dial.push(Dial { peer: Target::Addr(h.addrs["ALLSTAR"]), user: "radio".into(), secret: None, exten: "1999".into(), context: None, caller: None });
    c.accept.push(Accept { user: "radio".into(), secret: None, exten: "4001".into(), from: vec!["41001".into()] });
    let mut ep = Endpoint::new(c, Instant::now());
    let mut buf = vec![0u8; 4096];
    let t = Instant::now();
    let (mut to_1999, mut from_hub_down) = (false, false);
    while !(to_1999 && from_hub_down) {
        assert!(t.elapsed() < Duration::from_secs(10), "1999 up: {to_1999}, hub link dropped: {from_hub_down}");
        let out = tokio::select! {
            r = sock.recv_from(&mut buf) => { let (n, f) = r.unwrap(); ep.handle(&buf[..n], f, Instant::now()) }
            _ = tokio::time::sleep(Duration::from_millis(20)) => ep.tick(Instant::now()),
        };
        for o in out {
            match o {
                Output::Send(a, b) => { sock.send_to(&b, a).await.unwrap(); }
                Output::Event(Event::CallUp { remote, .. }) if remote == "1999" => to_1999 = true,
                Output::Event(Event::CallDown { remote, .. }) if remote == "41001" => from_hub_down = true,
                _ => {}
            }
        }
    }
    // Not dialled again.
    let calm = Instant::now();
    while calm.elapsed() < Duration::from_secs(2) {
        let out = tokio::select! {
            r = sock.recv_from(&mut buf) => { let (n, f) = r.unwrap(); ep.handle(&buf[..n], f, Instant::now()) }
            _ = tokio::time::sleep(Duration::from_millis(20)) => ep.tick(Instant::now()),
        };
        for o in out {
            match o {
                Output::Send(a, b) => { sock.send_to(&b, a).await.unwrap(); }
                Output::Event(Event::CallUp { remote, .. }) => assert_ne!(remote, "41001", "the hub linked again"),
                _ => {}
            }
        }
    }
    h.stop().await;
}
