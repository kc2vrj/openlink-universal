//! The built-in echo and weather systems end to end on 127.0.0.1: simulated repeaters on a
//! Homebrew master, a local stand-in for the alerts service serving real (recorded) alerts.
//! No external network is touched. The weather test needs an AMBE+2 encoder: set OLU_TCD_LIB.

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


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn echo_plays_a_call_back() {
    let cfg = r#"version = 1
[api]
enabled = false
[[system]]
name = "M"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
max_peers = 4
[[system]]
name = "PARROT"
mode = "echo"
delay_ms = 500
[[bridge]]
name = "ECHO"
[[bridge.rule]]
system = "M"
ts = 2
tgid = 9999
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "PARROT"
ts = 2
tgid = 9999
active = true
timeout_secs = 0
timer_type = "NONE"
"#;
    let h = olud::start(olu_config::Config::from_toml(cfg).unwrap()).await.unwrap();
    let mut a = Repeater::connect(3_100_001, h.addrs["M"], "pw").await;
    let sent = call(3_100_001, 9999, true, 0x1234);
    a.send_call(&sent).await;
    let got = a.collect(Duration::from_secs(3)).await;
    let st = h.status.read().unwrap().systems.clone();
    assert_eq!(got.len(), sent.len(), "{got:?} {:?} {:?}", st["PARROT"], st["M"]);
    assert!(got.iter().all(|d| d.dst == 9999 && d.src == 3_100_001 && d.stream_id == got[0].stream_id && d.stream_id != 0x1234));
    assert!(got[0].is_voice_header() && got.last().unwrap().is_terminator());
    // The voice is what was sent.
    for (g, s) in got.iter().zip(&sent).skip(1).take(6) {
        assert_eq!(olu_dmr::burst::ambe(&g.payload), olu_dmr::burst::ambe(&s.payload));
    }
    let st = h.status.read().unwrap().systems["PARROT"].clone();
    assert_eq!((st.mode.as_str(), st.rx_packets, st.tx_packets), ("echo", sent.len() as u64, sent.len() as u64));
    h.stop().await;
}

/// Answers every request with the recorded alerts.
async fn alerts_service() -> (SocketAddr, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h2 = hits.clone();
    tokio::spawn(async move {
        let body = include_str!("fixtures/nws_alerts.json");
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("GET /alerts/active?zone=CAZ151,WAC045 "), "{req}");
            assert!(req.to_ascii_lowercase().contains("user-agent: openlinkuniversal/"), "{req}");
            h2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/geo+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
        }
    });
    (addr, hits)
}

/// Collect one whole call (header to terminator) on `tg`, or panic after `wait`.
async fn one_call(r: &mut Repeater, tg: u32, wait: Duration) -> Vec<Dmrd> {
    let end = Instant::now() + wait;
    let mut got: Vec<Dmrd> = vec![];
    while Instant::now() < end {
        got.extend(r.collect(Duration::from_millis(500)).await.into_iter().filter(|d| d.dst == tg));
        if got.last().is_some_and(Dmrd::is_terminator) {
            return got;
        }
    }
    panic!("no whole call on TG {tg} within {wait:?} (got {} frames)", got.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weather_reads_alerts_and_answers_key_ups() {
    let Ok(tcd) = std::env::var("OLU_TCD_LIB") else {
        eprintln!("skipped: set OLU_TCD_LIB to a tcd provider library (AMBE+2 encoder)");
        return;
    };
    let (api, hits) = alerts_service().await;
    let cfg = format!(
        r#"version = 1
[api]
enabled = false
[codecs]
tcd_library = "{tcd}"
[[system]]
name = "M"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
max_peers = 4
[[system]]
name = "WX"
mode = "weather"
radio_id = 9990
api = "http://{api}"
# Stands in for a text-to-speech engine: 2 s of noise at 16 kHz, raw.
tts = ["sh", "-c", "cat >/dev/null; head -c 64000 /dev/urandom"]
tts_sample_rate = 16000
announce_on_start = true
[[system.area]]
name = "Mason County"
zones = ["WAC045"]
tg = 10
[[system.area]]
name = "Bay Area"
zones = ["CAZ151"]
tg = 11
[[bridge]]
name = "WX10"
[[bridge.rule]]
system = "M"
ts = 1
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "WX"
ts = 1
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge]]
name = "WX11"
[[bridge.rule]]
system = "M"
ts = 1
tgid = 11
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "WX"
ts = 1
tgid = 11
active = true
timeout_secs = 0
timer_type = "NONE"
"#
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let mut a = Repeater::connect(3_100_001, h.addrs["M"], "pw").await;
    // The Flood Warning (severe) for Mason County on TG 10; the Dense Fog Advisory (moderate)
    // for the Bay Area on TG 11. The minor one is not read.
    let c = one_call(&mut a, 10, Duration::from_secs(30)).await;
    assert!(c[0].is_voice_header() && c.iter().all(|d| d.src == 9990 && d.stream_id == c[0].stream_id));
    // Tone (1.3 s) + 2 s of "speech" + padding: about 55 bursts.
    let voice = c.iter().filter(|d| matches!(olu_dmr::burst::classify(d), olu_dmr::burst::Burst::Voice { .. })).count();
    assert!((50..=60).contains(&voice), "{voice}");
    let c = one_call(&mut a, 11, Duration::from_secs(30)).await;
    assert!(c.iter().all(|d| d.src == 9990));
    assert!(hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    let st = h.status.read().unwrap().systems["WX"].clone();
    assert_eq!(st.state, "2 active alerts", "{st:?}");
    // A key-up on TG 11 reads what is in effect there (no tone: about 2 s of speech).
    tokio::time::sleep(Duration::from_secs(3)).await;
    let _ = a.collect(Duration::from_millis(200)).await;
    a.send_call(&call(3_100_001, 11, false, 0x5678)).await;
    let c = one_call(&mut a, 11, Duration::from_secs(30)).await;
    let voice = c.iter().filter(|d| matches!(olu_dmr::burst::classify(d), olu_dmr::burst::Burst::Voice { .. })).count();
    assert!(c.iter().all(|d| d.src == 9990) && (30..=40).contains(&voice), "{voice}");
    h.stop().await;
}

/// The whole chain with a real voice: text -> speech (OLU_TTS, a command line) -> AMBE+2 -> DMR
/// -> a repeater, whose AMBE frames go to OLU_WX_DUMP (9 bytes each) for an independent decoder
/// and a speech recogniser to judge. Needs OLU_TCD_LIB. Run with --ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn weather_speech_for_an_independent_listener() {
    let (Ok(tcd), Ok(tts), Ok(dump)) = (std::env::var("OLU_TCD_LIB"), std::env::var("OLU_TTS"), std::env::var("OLU_WX_DUMP")) else {
        panic!("set OLU_TCD_LIB, OLU_TTS (e.g. \"piper --model M.onnx --output_raw\") and OLU_WX_DUMP");
    };
    let rate = std::env::var("OLU_TTS_RATE").unwrap_or_else(|_| "22050".into());
    let tts: Vec<String> = tts.split_whitespace().map(|s| format!("{s:?}")).collect();
    let (api, _) = alerts_service().await;
    let cfg = format!(
        r#"version = 1
[api]
enabled = false
[codecs]
tcd_library = "{tcd}"
[[system]]
name = "M"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
max_peers = 4
[[system]]
name = "WX"
mode = "weather"
radio_id = 9990
api = "http://{api}"
tts = [{}]
tts_sample_rate = {rate}
min_severity = "severe"
announce_on_start = true
[[system.area]]
name = "Mason County"
zones = ["WAC045", "CAZ151"]
tg = 10
[[bridge]]
name = "WX10"
[[bridge.rule]]
system = "M"
ts = 1
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "WX"
ts = 1
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        tts.join(", ")
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let mut a = Repeater::connect(3_100_001, h.addrs["M"], "pw").await;
    let c = one_call(&mut a, 10, Duration::from_secs(120)).await;
    let mut out = vec![];
    for d in &c {
        if let olu_dmr::burst::Burst::Voice { frames, .. } = olu_dmr::burst::classify(d) {
            for f in frames {
                out.extend(f);
            }
        }
    }
    std::fs::write(&dump, &out).unwrap();
    eprintln!("{} voice bursts ({} s) written to {dump}", out.len() / 27, out.len() / 27 * 60 / 1000);
    h.stop().await;
}

/// An announcement played into a bridge reaches each member's repeaters on that member's own
/// talkgroup and slot, from the announce system's radio ID; it is kept in data_dir; a
/// one-time one turns itself off after playing. Needs OLU_TCD_LIB.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcements_play_into_a_bridge() {
    let Ok(tcd) = std::env::var("OLU_TCD_LIB") else {
        eprintln!("skipped: set OLU_TCD_LIB to a tcd provider library (AMBE+2 encoder)");
        return;
    };
    let dir = std::env::temp_dir().join(format!("olu-ann-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = format!(
        r#"version = 1
[global]
data_dir = "{dir}"
[api]
enabled = false
[codecs]
tcd_library = "{tcd}"
[[system]]
name = "M1"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
[[system]]
name = "M2"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "pw"
[[system]]
name = "ANN"
mode = "announce"
radio_id = 9991
# Stands in for a text-to-speech engine: 2 s of noise at 16 kHz, raw.
tts = ["sh", "-c", "cat >/dev/null; head -c 64000 /dev/urandom"]
tts_sample_rate = 16000
[[bridge]]
name = "NET"
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 31340
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "M2"
ts = 1
tgid = 3100
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        dir = dir.display()
    );
    let h = olud::start(olu_config::Config::from_toml(&cfg).unwrap()).await.unwrap();
    let mut a = Repeater::connect(3_100_001, h.addrs["M1"], "pw").await;
    let mut b = Repeater::connect(3_100_002, h.addrs["M2"], "pw").await;
    let store = h.status.read().unwrap().announce.clone();
    // The task registers as the speaker once its encoder is ready.
    let t0 = Instant::now();
    while store.speaker().is_none() {
        assert!(t0.elapsed() < Duration::from_secs(10), "announce system not ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ann = |schedule| olud::announce::Announcement { id: String::new(), name: "Net reminder".into(), text: "The net starts in five minutes.".into(), bridges: vec!["NET".into()], enabled: true, schedule, last_run_ms: None, last_result: None, next_ms: None };
    let one = store.put(ann(olud::announce::Schedule::Manual)).unwrap();
    store.play(&one.id).unwrap();
    let (ca, cb) = tokio::join!(one_call(&mut a, 31340, Duration::from_secs(30)), one_call(&mut b, 3100, Duration::from_secs(30)));
    for (c, slot) in [(&ca, olu_core::Slot::Two), (&cb, olu_core::Slot::One)] {
        assert!(c[0].is_voice_header());
        assert!(c.iter().all(|d| d.src == 9991 && d.slot() == slot && d.stream_id == c[0].stream_id));
        // 2 s of "speech" and padding, no tone: about 35 bursts.
        let voice = c.iter().filter(|d| matches!(olu_dmr::burst::classify(d), olu_dmr::burst::Burst::Voice { .. })).count();
        assert!((30..=40).contains(&voice), "{voice}");
    }
    // Played, recorded, and still there after a restart of the store (on disk).
    let t0 = Instant::now();
    while store.list()[0].last_result.is_none() {
        assert!(t0.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(store.list()[0].last_result.as_deref().unwrap().starts_with("played"), "{:?}", store.list()[0].last_result);
    let again = olud::announce::Store::default();
    again.open(&dir);
    assert_eq!(again.list().len(), 1);
    assert!(again.list()[0].last_run_ms.is_some());
    h.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
