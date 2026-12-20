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
    let cfg = config(server.local_addr().unwrap(), "direct");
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
