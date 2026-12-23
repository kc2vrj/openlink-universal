//! Loopback D-STAR and M17 reflectors, hotspot peers and an APRS-IS test server.
use olu_dstar::dextra::Packet;
use olu_dstar::header::{Call, Header};
use olu_dstar::DvFrame;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UdpSocket};
use tokio::time::timeout;

const POSITION: &[u8] = b"$$CRCB875,N0CALL-A>API51,DSTAR*:!3545.00N/13536.00E>TEST\r";
const GATED: &str = "N0CALL-A>API51,DSTAR*,qAR,N0CALL-10:!3545.00N/13536.00E>TEST\r\n";

fn config(server: SocketAddr, name: &str) -> olu_config::Config {
    let file = std::env::temp_dir().join(format!("olu-dprs-{}-{name}.pass", std::process::id()));
    std::fs::write(&file, "42\n").unwrap();
    olu_config::Config::from_toml(&format!(
        r#"version = 1

[api]
listen = "127.0.0.1:0"
public_dashboard = true

[global.dprs]
server = "{server}"
login = "N0CALL-10"
passcode_file = {file:?}

[[global.dprs.source]]
system = "RF-1"
modules = "A"
address = "127.0.0.1"
peer = "N0RPT"
stations = ["N0CALL"]

[[global.dprs.source]]
system = "RF-2"
modules = "A"
address = "127.0.0.1"
peer = "N0RPT"
stations = ["N0CALL"]

[[system]]
name = "RF-1"
mode = "dstar-reflector"
protocol = "dextra"
listen = "127.0.0.1:0"
callsign = "XRF999"
modules = "AB"

[[system]]
name = "RF-2"
mode = "dstar-reflector"
protocol = "dextra"
listen = "127.0.0.1:0"
callsign = "XRF998"
modules = "A"
"#,
    ))
    .unwrap()
}

async fn linked(server: SocketAddr, peer: &str, target: u8) -> UdpSocket {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(server).await.unwrap();
    sock.send(
        &Packet::Link {
            call: Call::new(peer),
            target,
        }
        .encode(),
    )
    .await
    .unwrap();
    let mut buf = [0; 64];
    let n = timeout(Duration::from_secs(3), sock.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(Packet::parse(&buf[..n]), Some(Packet::Ack { .. })));
    sock
}

async fn send_position(sock: &UdpSocket, id: u16, my: &str, line: &[u8]) {
    let hdr = Header {
        flags: [0; 3],
        rpt2: Call::new("XRF999 A"),
        rpt1: Call::new("N0RPT  A"),
        ur: Call::new("CQCQCQ"),
        my: Call::new(my),
        suffix: *b"    ",
        crc: [0; 2],
    };
    sock.send(
        &DvFrame::Header {
            stream_id: id,
            header: Box::new(hdr),
        }
        .encode(),
    )
    .await
    .unwrap();
    let send = |seq, data| async move {
        sock.send(
            &DvFrame::Voice {
                stream_id: id,
                seq,
                ambe: [0; 9],
                data,
            }
            .encode(),
        )
        .await
        .unwrap();
    };
    let mut seq = 0;
    for chunk in line.chunks(5) {
        if seq == 0 {
            send(0, [0x55, 0x2d, 0x16]).await;
            seq = 1;
        }
        let mut data = [0x66; 6];
        data[0] = 0x30 | chunk.len() as u8;
        data[1..1 + chunk.len()].copy_from_slice(chunk);
        for half in data.chunks_exact(3) {
            send(seq, [half[0] ^ 0x70, half[1] ^ 0x4f, half[2] ^ 0x93]).await;
            seq = (seq + 1) % 21;
        }
    }
    send(seq | 0x40, [0; 3]).await;
}

async fn login(server: &TcpListener, response: &str) -> BufReader<tokio::net::TcpStream> {
    let (socket, _) = timeout(Duration::from_secs(3), server.accept())
        .await
        .unwrap()
        .unwrap();
    let mut socket = BufReader::new(socket);
    socket.write_all(b"# mock APRS-IS\r\n").await.unwrap();
    let mut user = String::new();
    timeout(Duration::from_secs(3), socket.read_line(&mut user))
        .await
        .unwrap()
        .unwrap();
    assert!(user.starts_with("user N0CALL-10 pass 42 vers OpenLinkUniversal "));
    socket.write_all(response.as_bytes()).await.unwrap();
    socket
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gates_direct_position_once_and_keeps_it_off_public_api() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config(server.local_addr().unwrap(), "direct");
    cfg.global.dprs.as_mut().unwrap().show_on_map = true;
    let passfile = cfg.global.dprs.as_ref().unwrap().passcode_file.clone();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(passfile).unwrap();

    let untrusted = linked(h.addrs["RF-1"], "N0LINK", b'A').await;
    send_position(&untrusted, 1, "N0CALL", POSITION).await;
    let wrong_module = linked(h.addrs["RF-1"], "N0RPT", b'B').await;
    send_position(&wrong_module, 2, "N0CALL", POSITION).await;
    let trusted = linked(h.addrs["RF-1"], "N0RPT", b'A').await;
    send_position(&trusted, 3, "N1USER", POSITION).await;
    let mut bad_crc = POSITION.to_vec();
    bad_crc[5] = b'A';
    send_position(&trusted, 4, "N0CALL", &bad_crc).await;
    let spoofed = "N1USER-A>API51,DSTAR*:!3545.00N/13536.00E>TEST\r";
    let spoofed = format!(
        "$$CRC{:04X},{spoofed}",
        u16::from_le_bytes(olu_dstar::header::crc(spoofed.as_bytes())),
    );
    send_position(&trusted, 7, "N0CALL", spoofed.as_bytes()).await;
    assert!(timeout(Duration::from_millis(250), server.accept())
        .await
        .is_err());

    send_position(&trusted, 5, "N0CALL", POSITION).await;
    let mut gated = login(&server, "# logresp N0CALL-10 verified, server MOCK\r\n").await;
    let mut line = String::new();
    timeout(Duration::from_secs(3), gated.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line, GATED);

    let second = linked(h.addrs["RF-2"], "N0RPT", b'A').await;
    send_position(&second, 6, "N0CALL", POSITION).await;
    line.clear();
    assert!(
        timeout(Duration::from_millis(250), gated.read_line(&mut line))
            .await
            .is_err()
    );

    let mut api = tokio::net::TcpStream::connect(h.api_addr.unwrap())
        .await
        .unwrap();
    api.write_all(b"GET /api/v1/public HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut reply = String::new();
    timeout(Duration::from_secs(3), api.read_to_string(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "));
    assert!(!reply.contains("3545.00N") && !reply.contains("13536.00E"));
    // On the map once, though reported twice; but not for an API anyone can read.
    {
        let status = h.status.read().unwrap();
        let [p] = &status.positions[..] else {
            panic!("{:?}", status.positions)
        };
        assert_eq!((p.callsign.as_str(), p.mode), ("N0CALL-A", "D-STAR"));
        assert!((p.latitude - 35.75).abs() < 1e-9 && (p.longitude - 135.6).abs() < 1e-9);
    }
    let mut api = tokio::net::TcpStream::connect(h.api_addr.unwrap())
        .await
        .unwrap();
    api.write_all(b"GET /api/v1/positions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    reply.clear();
    api.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 403 ") && !reply.contains("35.75"), "{reply}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unverified_aprs_connection_does_not_send_a_position() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = config(server.local_addr().unwrap(), "unverified");
    let passfile = cfg.global.dprs.as_ref().unwrap().passcode_file.clone();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(passfile).unwrap();
    let trusted = linked(h.addrs["RF-1"], "N0RPT", b'A').await;
    send_position(&trusted, 1, "N0CALL", POSITION).await;
    let mut server = login(&server, "# logresp N0CALL-10 unverified, server MOCK\r\n").await;
    let mut reply = String::new();
    timeout(Duration::from_secs(3), server.read_to_string(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert!(reply.is_empty());
    h.stop().await;
}

/// An M17 stream from a linked gateway: the position in its link setup data goes out once, for
/// listed stations on listed modules only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gates_m17_positions_from_the_listed_gateway() {
    use olu_m17::{Address, Lsf, Packet as M17Packet, StreamFrame, TypeField};
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let passfile = std::env::temp_dir().join(format!("olu-dprs-{}-m17.pass", std::process::id()));
    std::fs::write(&passfile, "42\n").unwrap();
    let cfg = olu_config::Config::from_toml(&format!(
        r#"version = 1
[api]
listen = "127.0.0.1:0"
[global.dprs]
server = "{}"
login = "N0CALL-10"
passcode_file = {passfile:?}
[[global.dprs.source]]
system = "M17-RF"
modules = "A"
address = "127.0.0.1"
peer = "N0RPT"
stations = ["N0CALL"]
[[system]]
name = "M17-RF"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "AB"
"#,
        server.local_addr().unwrap()
    ))
    .unwrap();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(&passfile).unwrap();

    let link = |call: &'static str, module: char| {
        let to = h.addrs["M17-RF"];
        async move {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            sock.connect(to).await.unwrap();
            let callsign = Address::parse(call).unwrap();
            sock.send(&M17Packet::Conn { callsign, module }.encode()).await.unwrap();
            let mut buf = [0; 64];
            let n = timeout(Duration::from_secs(3), sock.recv(&mut buf)).await.unwrap().unwrap();
            assert!(matches!(M17Packet::parse(&buf[..n]), Ok(M17Packet::Ackn)));
            sock
        }
    };
    // 35.75 N 78.64 W, handheld, 100 m, 90 degrees at 50 km/h.
    const META: [u8; 14] = [0x12, 0xE0, 0x5A, 0x32, 0xD8, 0x2D, 0xC8, 0x14, 0x07, 0x04, 0xB0, 0x06, 0x40, 0x00];
    async fn talk(sock: &UdpSocket, stream_id: u16, src: &str, type_field: u16) {
        for n in 0..6u16 {
            let f = StreamFrame {
                stream_id,
                lsf: Lsf {
                    dst: Address::Broadcast,
                    src: Address::parse(src).unwrap(),
                    type_field: TypeField(type_field),
                    meta: META,
                },
                fn_: if n == 5 { n | 0x8000 } else { n },
                payload: [0; 16],
            };
            sock.send(&f.encode()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    talk(&link("N0LINK", 'A').await, 1, "N0CALL", 0x0025).await;
    talk(&link("N0RPT  B", 'B').await, 2, "N0CALL", 0x0025).await;
    let trusted = link("N0RPT  H", 'A').await;
    talk(&trusted, 3, "N1USER", 0x0025).await;
    talk(&trusted, 4, "N0CALL", 0x0005).await; // text, not a position
    assert!(timeout(Duration::from_millis(250), server.accept()).await.is_err());

    talk(&trusted, 5, "N0CALL  D", 0x0025).await;
    let mut gated = login(&server, "# logresp N0CALL-10 verified, server MOCK\r\n").await;
    let mut line = String::new();
    timeout(Duration::from_secs(3), gated.read_line(&mut line)).await.unwrap().unwrap();
    assert_eq!(line, "N0CALL>APZOLU,M17*,qAR,N0CALL-10:!3545.00N/07838.40W[090/027/A=000328\r\n");
    talk(&trusted, 6, "N0CALL", 0x0025).await;
    line.clear();
    assert!(timeout(Duration::from_millis(250), gated.read_line(&mut line)).await.is_err(), "{line}");
    h.stop().await;
}

fn gate_config(server: SocketAddr, name: &str, rest: &str) -> olu_config::Config {
    let passfile = std::env::temp_dir().join(format!("olu-dprs-{}-{name}.pass", std::process::id()));
    std::fs::write(&passfile, "42\n").unwrap();
    olu_config::Config::from_toml(&format!(
        r#"version = 1
[api]
listen = "127.0.0.1:0"
[global.dprs]
server = "{server}"
login = "N0CALL-10"
passcode_file = {passfile:?}
[[global.dprs.source]]
system = "RF"
address = "127.0.0.1"
peer = "N0RPT"
stations = ["N0CALL"]
[[system]]
name = "RF"
listen = "127.0.0.1:0"
{rest}"#
    ))
    .unwrap()
}

/// Reads one gated line, then checks that nothing follows it.
async fn one_line(server: &TcpListener) -> String {
    let mut gated = login(server, "# logresp N0CALL-10 verified, server MOCK\r\n").await;
    let (mut line, mut more) = (String::new(), String::new());
    timeout(Duration::from_secs(3), gated.read_line(&mut line)).await.unwrap().unwrap();
    assert!(timeout(Duration::from_millis(250), gated.read_line(&mut more)).await.is_err(), "{more}");
    line
}

/// A YSF voice call with a position in its data channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gates_ysf_positions_from_the_listed_gateway() {
    use olu_ysf::voice::{set_dch, CallBuilder};
    use olu_ysf::{Callsign, Packet};
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = gate_config(server.local_addr().unwrap(), "ysf", "mode = \"ysf-reflector\"\nreflector_name = \"TEST\"\n");
    let passfile = cfg.global.dprs.as_ref().unwrap().passcode_file.clone();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(passfile).unwrap();
    let to = h.addrs["RF"];
    let talk = |gateway: &'static str, src: &'static str| async move {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sock.connect(to).await.unwrap();
        sock.send(&Packet::Poll(Callsign::new(gateway)).encode()).await.unwrap();
        let mut buf = [0; 64];
        timeout(Duration::from_secs(3), sock.recv(&mut buf)).await.unwrap().unwrap();
        // 35 45.00 N, 078 38.40 W, from a handheld.
        let mut block = [0u8; 20];
        block[1..5].copy_from_slice(&[0x22, 0x62, 0x5F, 0x30]);
        block[5..14].copy_from_slice(&[b'3', b'5', b'4', b'U', b'0', b'P', 78 + 28, 38 + 28, 40 + 28]);
        block[18] = 0x03;
        block[19] = block.iter().fold(0, |s: u8, b| s.wrapping_add(*b));
        let mut b = CallBuilder::new(Callsign::new(gateway), Callsign::new(src));
        let mut frames = vec![b.header()];
        for n in 0..16u8 {
            let mut f = b.voice(&[[0; 7]; 5]);
            let mut fich = f.fich().unwrap();
            (fich.fn_, fich.ft) = (n % 8, 7);
            f.radio[5..30].copy_from_slice(&fich.encode());
            if n % 8 >= 6 {
                let at = usize::from(n % 8 - 6) * 10;
                set_dch(&mut f, block[at..at + 10].try_into().unwrap());
            }
            frames.push(f);
        }
        frames.push(b.terminator());
        for f in frames {
            sock.send(&f.encode()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    talk("N0LINK", "N0CALL").await;
    talk("N0RPT", "N1USER").await;
    assert!(timeout(Duration::from_millis(250), server.accept()).await.is_err());
    talk("N0RPT-ND", "N0CALL-7").await;
    assert_eq!(one_line(&server).await, "N0CALL-7>APZOLU,C4FM*,qAR,N0CALL-10:!3545.00N/07838.40W[\r\n");
    h.stop().await;
}

/// A DMR voice call with a GPS Info link control among its embedded signalling; the station is
/// found by its radio ID in the user list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gates_dmr_positions_by_radio_id() {
    use olu_dmr::burst::CallBuilder;
    use olu_dmr::lc::{Lc, LC_OPT_GROUP};
    use olu_dmr::peer::{PeerClient, PeerClientConfig, UplinkState};
    use olu_dmr::{Output, PeerConfig};
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = std::env::temp_dir().join(format!("olu-dprs-{}-users", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("radioid-users.csv"), "RADIO_ID,CALLSIGN,FIRST_NAME\n3120001,N0CALL,Al\n3120002,N1USER,Bo\n").unwrap();
    let mut cfg = gate_config(server.local_addr().unwrap(), "dmr", "mode = \"ysf-reflector\"\nreflector_name = \"TEST\"\n");
    cfg.global.callsign_lookup = true;
    cfg.global.data_dir = Some(dir.to_string_lossy().into_owned());
    let text = cfg.to_toml().replace("mode = \"ysf-reflector\"\nreflector_name = \"TEST\"", "mode = \"master\"\npassphrase = \"secret\"");
    let text = text.lines().filter(|l| !l.starts_with("description") && !l.starts_with("poll_name") && !l.starts_with("max_clients")).collect::<Vec<_>>().join("\n");
    let without = text.replace("callsign_lookup = true", "callsign_lookup = false");
    assert!(olu_config::Config::from_toml(&without).unwrap_err().to_string().contains("callsign_lookup"));
    let cfg = olu_config::Config::from_toml(&text).unwrap();
    let passfile = cfg.global.dprs.as_ref().unwrap().passcode_file.clone();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(passfile).unwrap();
    let master = h.addrs["RF"];
    for _ in 0..100 {
        if !h.status.read().unwrap().callsigns.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let talk = |peer_id: u32, callsign: &'static str, src: u32| async move {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut peer = PeerClient::new(PeerClientConfig {
            radio_id: peer_id,
            master,
            passphrase: "secret".into(),
            config: PeerConfig { callsign: callsign.into(), ..Default::default() },
            options: None,
            loose: false,
            max_missed: 3,
            acls: vec![],
        });
        let send = |outs: Vec<Output>| {
            let sock = &sock;
            async move {
                for o in outs {
                    if let Output::Send(a, b) = o {
                        sock.send_to(&b, a).await.unwrap();
                    }
                }
            }
        };
        send(peer.tick(std::time::Instant::now())).await;
        while peer.state() != UplinkState::Connected {
            let mut buf = [0; 512];
            let (n, from) = timeout(Duration::from_secs(3), sock.recv_from(&mut buf)).await.unwrap().unwrap();
            send(peer.handle(&buf[..n], from, std::time::Instant::now())).await;
        }
        let voice = || CallBuilder::new(Lc::new(LC_OPT_GROUP, 9, src), 1, false, src);
        let mut frames = vec![voice().header()];
        // Voice link control, the position, voice link control again.
        for lc in [Lc::new(LC_OPT_GROUP, 9, src), Lc([0x08, 0, 0x03, 0x90, 0x28, 0x0D, 0x32, 0xD8, 0x2E]), Lc::new(LC_OPT_GROUP, 9, src)] {
            let mut b = CallBuilder::new(lc, 1, false, src);
            frames.extend((0..6).map(|_| b.voice(&[[0; 9]; 3])));
        }
        frames.push(voice().terminator());
        for mut f in frames {
            (f.src, f.dst, f.bits) = (src, 9, f.bits & 0x3F);
            send(peer.send_dmrd(&f)).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    talk(312_001, "N0LINK", 3_120_001).await;
    talk(312_002, "N0RPT", 3_120_002).await;
    talk(312_004, "N0RPT", 3_129_999).await;
    assert!(timeout(Duration::from_millis(250), server.accept()).await.is_err());
    talk(312_003, "N0RPT", 3_120_001).await;
    assert_eq!(one_line(&server).await, "N0CALL>APZOLU,DMR*,qAR,N0CALL-10:!3545.00N/07838.40W/\r\n");
    h.stop().await;
    std::fs::remove_dir_all(dir).unwrap();
}

/// `stations = ["*"]` without a gateway: whoever sends a position, but no placeholder callsigns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_source_takes_every_station() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let text = config(server.local_addr().unwrap(), "open").to_toml();
    let open = text
        .replace("address = \"127.0.0.1\"\n", "")
        .replace("peer = \"N0RPT\"\n", "")
        .replace("stations = [\"N0CALL\"]", "stations = [\"*\"]");
    assert_ne!(open, text);
    let cfg = olu_config::Config::from_toml(&open).unwrap();
    let passfile = cfg.global.dprs.as_ref().unwrap().passcode_file.clone();
    let h = olud::start(cfg).await.unwrap();
    std::fs::remove_file(passfile).unwrap();
    let any = linked(h.addrs["RF-1"], "N0LINK", b'A').await;
    send_position(&any, 1, "N0CALL", POSITION).await;
    assert!(timeout(Duration::from_millis(250), server.accept()).await.is_err());
    for (id, call) in [(2, "W1ABC"), (3, "KC2XYZ")] {
        let body = format!("{call}>API51,DSTAR*:!3545.00N/13536.00E>TEST\r");
        let line = format!("$$CRC{:04X},{body}", u16::from_le_bytes(olu_dstar::header::crc(body.as_bytes())));
        send_position(&any, id, call, line.as_bytes()).await;
    }
    let mut gated = login(&server, "# logresp N0CALL-10 verified, server MOCK\r\n").await;
    for call in ["W1ABC", "KC2XYZ"] {
        let mut line = String::new();
        timeout(Duration::from_secs(3), gated.read_line(&mut line)).await.unwrap().unwrap();
        assert_eq!(line, format!("{call}>API51,DSTAR*,qAR,N0CALL-10:!3545.00N/13536.00E>TEST\r\n"));
    }
    h.stop().await;
}

/// The map alone: no APRS-IS login, no connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn map_without_aprs_is() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let full = config(server.local_addr().unwrap(), "map");
    std::fs::remove_file(&full.global.dprs.as_ref().unwrap().passcode_file).unwrap();
    let text: String = full.to_toml().lines().filter(|l| !["server =", "login =", "passcode_file ="].iter().any(|k| l.starts_with(k))).map(|l| format!("{l}\n")).collect();
    assert!(olu_config::Config::from_toml(&text).is_err(), "neither APRS-IS nor the map");
    let text = text.replace("[global.dprs]\n", "[global.dprs]\nshow_on_map = true\n");
    let half = text.replace("show_on_map = true\n", "show_on_map = true\nlogin = \"N0CALL-10\"\n");
    assert!(olu_config::Config::from_toml(&half).is_err(), "an incomplete APRS-IS login");
    let h = olud::start(olu_config::Config::from_toml(&text).unwrap()).await.unwrap();
    let rf = linked(h.addrs["RF-1"], "N0RPT", b'A').await;
    send_position(&rf, 1, "N0CALL", POSITION).await;
    assert!(timeout(Duration::from_millis(250), server.accept()).await.is_err());
    assert_eq!(h.status.read().unwrap().positions.len(), 1);
    h.stop().await;
}

/// NXDN: a position data call from a linked gateway, credited by the NXDN ID list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nxdn_positions_by_nxdn_id() {
    use olu_nxdn::gps::{MSG_DCALL, MSG_DCALL_HDR};
    let dir = std::env::temp_dir().join(format!("olu-dprs-{}-nxdn", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("radioid-users.csv"), "RADIO_ID,CALLSIGN,FIRST_NAME\n3120001,N9DMR,Al\n").unwrap();
    std::fs::write(dir.join("radioid-nxdn.csv"), "RADIO_ID,CALLSIGN,FIRST_NAME\n1234,W1NXD,Al\n").unwrap();
    let text = format!(
        r#"version = 1

[api]
listen = "127.0.0.1:0"
public_dashboard = true

[global]
callsign_lookup = true
data_dir = {dir:?}

[global.dprs]
show_on_map = true

[[global.dprs.source]]
system = "NX"
stations = ["*"]

[[system]]
name = "NX"
mode = "nxdn-reflector"
listen = "127.0.0.1:0"
tg = 440
"#
    );
    let without = text.replace("callsign_lookup = true", "callsign_lookup = false");
    assert!(olu_config::Config::from_toml(&without).unwrap_err().to_string().contains("callsign_lookup"));
    let h = olud::start(olu_config::Config::from_toml(&text).unwrap()).await.unwrap();
    for _ in 0..100 {
        if !h.status.read().unwrap().nxdn_callsigns.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!h.status.read().unwrap().nxdn_callsigns.is_empty(), "NXDN ID list loaded");
    let gw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    gw.connect(h.addrs["NX"]).await.unwrap();
    let poll = olu_nxdn::Packet::Poll { callsign: olu_nxdn::Callsign::new("N0GW"), tg: 440 }.encode();
    gw.send(&poll).await.unwrap();
    let mut buf = [0u8; 64];
    timeout(Duration::from_secs(2), gw.recv(&mut buf)).await.unwrap().unwrap();
    let sentence = "GPRMC,123519,A,4045.000,N,07402.000,W,000.0,000.0,201226,,";
    let sum = sentence.bytes().fold(0u8, |a, b| a ^ b);
    let mut data = vec![0x06];
    data.extend_from_slice(format!("${sentence}*{sum:02X}\r\n").as_bytes());
    let send_call = |src: u16| {
        let mut frames = vec![];
        let mut hdr = [0u8; 33];
        hdr[0] = 0x90;
        hdr[2] = MSG_DCALL_HDR;
        frames.push(hdr);
        let blocks: Vec<&[u8]> = data.chunks(20).collect();
        for (i, b) in blocks.iter().enumerate() {
            let mut f = [0u8; 33];
            f[0] = 0x92;
            f[2] = MSG_DCALL;
            f[3] = (blocks.len() - 1 - i) as u8;
            f[4..4 + b.len()].copy_from_slice(b);
            frames.push(f);
        }
        // The release that ends the call and frees the reflector.
        let mut end = [0u8; 33];
        end[0] = 0x9C;
        end[2] = 0x08;
        frames.push(end);
        let last = frames.len() - 1;
        frames.into_iter().enumerate().map(move |(i, frame)| {
            let flags = if i == last { 0x0B } else { 0x03 };
            olu_nxdn::DataFrame { src, dst: 440, flags, frame, stream_id: 0 }.encode()
        })
    };
    // An ID that is not on the list: no position.
    for p in send_call(999) {
        gw.send(&p).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(h.status.read().unwrap().positions.is_empty());
    for p in send_call(1234) {
        gw.send(&p).await.unwrap();
    }
    let mut seen = None;
    for _ in 0..100 {
        if let Some(p) = h.status.read().unwrap().positions.first() {
            seen = Some((p.callsign.clone(), p.mode, p.latitude, p.longitude));
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (call, mode, lat, lon) = seen.expect("a position on the map");
    assert_eq!((call.as_str(), mode), ("W1NXD", "NXDN"));
    assert!((lat - 40.75).abs() < 1e-3 && (lon + 74.0333).abs() < 1e-3, "{lat} {lon}");
    h.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
