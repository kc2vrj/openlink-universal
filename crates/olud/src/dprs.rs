//! A receive-only position gate to APRS-IS for explicitly selected local D-STAR and M17 ingress.
use crate::dstar::DstarMachine;
use crate::m17::M17Machine;
use olu_config::{Dprs, DprsSource};
use olu_dstar::dprs::{valid_address, Decoder};
use olu_dstar::DvFrame;
use olu_m17::gnss::{Position, Station};
use olu_m17::StreamFrame;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{tcp::OwnedReadHalf, tcp::OwnedWriteHalf, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{timeout, Instant};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(15);
const MIN_INTERVAL: Duration = Duration::from_secs(30);
const DUPLICATE_TTL: Duration = Duration::from_secs(60);
const MAX_RECENT: usize = 1024;

/// One station's position as an APRS packet, before the gate adds its own path.
pub(crate) struct Report {
    source: String,
    header: String,
    payload: String,
    received: Instant,
}

fn sources(cfg: &Dprs, system: &str) -> Vec<DprsSource> {
    cfg.sources
        .iter()
        .filter(|s| s.system == system)
        .cloned()
        .collect()
}

struct Incoming {
    from: SocketAddr,
    stream_id: u16,
    station: String,
    last: Instant,
    decoder: Decoder,
    reported: bool,
}

/// Decodes accepted frames before they enter the router, never from outbound bridges.
pub(crate) struct Tap {
    sources: Vec<DprsSource>,
    active: HashMap<u8, Incoming>,
    out: mpsc::Sender<Report>,
}

impl Tap {
    pub(crate) fn new(cfg: &Dprs, system: &str, out: mpsc::Sender<Report>) -> Option<Self> {
        let sources = sources(cfg, system);
        (!sources.is_empty()).then_some(Self {
            sources,
            active: HashMap::new(),
            out,
        })
    }

    pub(crate) fn receive(
        &mut self,
        machine: &DstarMachine,
        from: SocketAddr,
        module: u8,
        frame: &DvFrame,
    ) {
        let DstarMachine::Reflector(reflector) = machine else {
            return;
        };
        let now = Instant::now();
        let stream_id = frame.stream_id();
        let current = self.active.get_mut(&module).filter(|v| {
            v.from == from
                && v.stream_id == stream_id
                && now.duration_since(v.last) < Duration::from_secs(1)
        });
        match frame {
            DvFrame::Header { header, .. } => {
                let station = header.my.text();
                let same = current.is_some_and(|v| v.station == station);
                if same {
                    return;
                }
                self.active.remove(&module);
                let Some(link) = reflector.linked_station(from) else {
                    return;
                };
                let ip = olu_core::net::canonical(from.ip());
                let peer = olu_dstar::header::Call::new(&link.callsign);
                if !self.sources.iter().any(|s| {
                    olu_core::net::canonical(s.address) == ip
                        && s.modules.contains(char::from(module))
                        && (s.peer.eq_ignore_ascii_case(&peer.text())
                            || s.peer.eq_ignore_ascii_case(&peer.base()))
                        && s.stations.iter().any(|c| c.eq_ignore_ascii_case(&station))
                }) {
                    return;
                }
                self.active.insert(
                    module,
                    Incoming {
                        from,
                        stream_id,
                        station,
                        last: now,
                        decoder: Decoder::default(),
                        reported: false,
                    },
                );
            }
            DvFrame::Voice { seq, data, .. } => {
                let Some(current) = current else {
                    return;
                };
                current.last = now;
                if !current.reported {
                    if let Some(position) = current
                        .decoder
                        .push(*seq, *data)
                        .filter(|p| p.matches_station(&current.station))
                    {
                        current.reported = self
                            .out
                            .try_send(Report {
                                source: position.source().into(),
                                header: position.header().into(),
                                payload: position.payload().into(),
                                received: now,
                            })
                            .is_ok();
                    }
                }
                if frame.is_last() {
                    self.active.remove(&module);
                }
            }
        }
    }
}

/// The callsign of an M17 address without its module letter, SSID or other suffix.
fn m17_base(address: &str) -> &str {
    address.split([' ', '-', '/', '.']).next().unwrap_or_default()
}

/// Reads the position in the link setup data of M17 streams accepted from a linked gateway.
pub(crate) struct M17Tap {
    sources: Vec<DprsSource>,
    /// The last stream reported on each module: one report per transmission.
    reported: HashMap<char, (SocketAddr, u16)>,
    out: mpsc::Sender<Report>,
}

impl M17Tap {
    pub(crate) fn new(cfg: &Dprs, system: &str, out: mpsc::Sender<Report>) -> Option<Self> {
        let sources = sources(cfg, system);
        (!sources.is_empty()).then(|| Self {
            sources,
            reported: HashMap::new(),
            out,
        })
    }

    pub(crate) fn receive(
        &mut self,
        machine: &M17Machine,
        from: SocketAddr,
        module: char,
        frame: &StreamFrame,
    ) {
        let M17Machine::Reflector(reflector) = machine else {
            return;
        };
        let stream = (from, frame.stream_id);
        if self.reported.get(&module) == Some(&stream) {
            return;
        }
        let Some(position) = Position::from_lsf(&frame.lsf) else {
            return;
        };
        let Some(client) = reflector.clients().find(|c| c.address == from) else {
            return;
        };
        let ip = olu_core::net::canonical(from.ip());
        let sender = frame.lsf.src.to_string();
        let station = m17_base(&sender);
        if !self.sources.iter().any(|s| {
            olu_core::net::canonical(s.address) == ip
                && s.modules.contains(module)
                && s.peer.eq_ignore_ascii_case(m17_base(&client.callsign))
                && s.stations.iter().any(|c| c.eq_ignore_ascii_case(station))
        }) {
            return;
        }
        // An SSID the station sends is kept; a module letter or "/P" is not an APRS address.
        let source = sender
            .split([' ', '/', '.'])
            .next()
            .filter(|s| valid_address(s))
            .unwrap_or(station);
        let report = Report {
            source: source.into(),
            header: format!("{source}>APZOLU,M17*"),
            payload: aprs_position(&position),
            received: Instant::now(),
        };
        if self.out.try_send(report).is_ok() {
            self.reported.insert(module, stream);
        }
    }
}

/// An uncompressed APRS position, with course and speed and altitude where known.
fn aprs_position(p: &Position) -> String {
    // Hundredths of a minute, rounded once so that 59.999 minutes carries into the degrees.
    let parts = |degrees: f64| {
        let t = (degrees.abs() * 6000.0).round() as u32;
        (t / 6000, t % 6000 / 100, t % 100)
    };
    let (a, b, c) = parts(p.latitude);
    let (d, e, f) = parts(p.longitude);
    let ns = if p.latitude < 0.0 { 'S' } else { 'N' };
    let ew = if p.longitude < 0.0 { 'W' } else { 'E' };
    let symbol = match p.station {
        Station::Fixed => '-',
        Station::Mobile => '>',
        Station::Handheld => '[',
        Station::Other => '/',
    };
    let mut s = format!("!{a:02}{b:02}.{c:02}{ns}/{d:03}{e:02}.{f:02}{ew}{symbol}");
    if let Some((bearing, kmh)) = p.velocity {
        // APRS writes north as 360: 000 means the course is not known.
        let course = if bearing == 0 { 360 } else { bearing };
        let knots = (kmh / 1.852).round().min(999.0) as u32;
        s.push_str(&format!("{course:03}/{knots:03}"));
    }
    if let Some(feet) = p.altitude_m.map(|m| (m / 0.3048).round()).filter(|f| *f >= 0.0) {
        s.push_str(&format!("/A={:06}", feet as u32));
    }
    s
}

struct Connection {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
}

impl Connection {
    async fn connect(cfg: &Dprs, passcode: &str) -> io::Result<Self> {
        let stream = TcpStream::connect(&cfg.server).await?;
        stream.set_nodelay(true)?;
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let login = format!(
            "user {} pass {passcode} vers OpenLinkUniversal {}\r\n",
            cfg.login,
            env!("CARGO_PKG_VERSION")
        );
        write.write_all(login.as_bytes()).await?;
        loop {
            let mut line = Vec::new();
            let size = (&mut read).take(512).read_until(b'\n', &mut line).await?;
            if size == 0 || !line.ends_with(b"\n") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "APRS-IS login response missing or too long",
                ));
            }
            let line = String::from_utf8_lossy(&line);
            let mut words = line.split_ascii_whitespace();
            if words.next() != Some("#") || words.next() != Some("logresp") {
                continue;
            }
            let verified = words
                .next()
                .is_some_and(|call| call.eq_ignore_ascii_case(&cfg.login))
                && words
                    .next()
                    .is_some_and(|state| state.trim_end_matches(',') == "verified");
            if !verified {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "APRS-IS login was not verified",
                ));
            }
            return Ok(Self { read, write });
        }
    }
}

struct Sent {
    time: Instant,
    payload: String,
}

async fn gate(cfg: Dprs, passcode: String, mut reports: mpsc::Receiver<Report>) {
    let mut conn: Option<Connection> = None;
    let mut retry_at = Instant::now();
    let mut recent: HashMap<String, Sent> = HashMap::new();
    let mut read = [0; 1024];

    loop {
        let report = if let Some(c) = &mut conn {
            tokio::select! {
                report = reports.recv() => report,
                result = c.read.read(&mut read) => {
                    if !matches!(result, Ok(n) if n > 0) {
                        conn = None;
                        retry_at = Instant::now() + RETRY;
                    }
                    continue;
                }
            }
        } else {
            reports.recv().await
        };
        let Some(report) = report else {
            return;
        };
        let now = Instant::now();
        if now < retry_at || now.duration_since(report.received) >= MIN_INTERVAL {
            continue;
        }
        let station = report.source.to_ascii_uppercase();
        recent.retain(|_, sent| now.duration_since(sent.time) < DUPLICATE_TTL);
        if recent.get(&station).is_some_and(|sent| {
            now.duration_since(sent.time) < MIN_INTERVAL
                || sent.payload == report.payload
        }) || (recent.len() >= MAX_RECENT && !recent.contains_key(&station))
        {
            continue;
        }

        if conn.is_none() {
            conn = match timeout(IO_TIMEOUT, Connection::connect(&cfg, &passcode)).await {
                Ok(Ok(connection)) => Some(connection),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "D-PRS APRS-IS connection failed");
                    retry_at = Instant::now() + RETRY;
                    continue;
                }
                Err(_) => {
                    tracing::warn!("D-PRS APRS-IS connection timed out");
                    retry_at = Instant::now() + RETRY;
                    continue;
                }
            };
        }
        let line = format!("{},qAR,{}:{}\r\n", report.header, cfg.login, report.payload);
        if line.len() > 512 || Instant::now().duration_since(report.received) >= MIN_INTERVAL {
            continue;
        }
        let c = conn.as_mut().expect("connected");
        // Remember attempted writes too: TCP can fail after the server gets the report.
        recent.insert(
            station,
            Sent {
                time: Instant::now(),
                payload: report.payload,
            },
        );
        if !matches!(
            timeout(IO_TIMEOUT, c.write.write_all(line.as_bytes())).await,
            Ok(Ok(()))
        ) {
            tracing::warn!("D-PRS APRS-IS write failed");
            conn = None;
            retry_at = Instant::now() + RETRY;
        }
    }
}

pub(crate) async fn task(
    cfg: Dprs,
    passcode: String,
    reports: mpsc::Receiver<Report>,
    mut stop: watch::Receiver<bool>,
) {
    tokio::select! {
        _ = gate(cfg, passcode, reports) => {}
        _ = stop.wait_for(|stop| *stop) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aprs_text_of_an_m17_position() {
        let p = Position {
            station: Station::Mobile,
            latitude: 35.75,
            longitude: -78.64,
            altitude_m: Some(100.0),
            velocity: Some((0, 50.0)),
        };
        assert_eq!(aprs_position(&p), "!3545.00N/07838.40W>360/027/A=000328");
        let p = Position {
            station: Station::Fixed,
            latitude: -1.999_999,
            longitude: 179.999_999,
            altitude_m: Some(-20.0),
            velocity: None,
        };
        assert_eq!(aprs_position(&p), "!0200.00S/18000.00E-");
    }

    #[test]
    fn m17_addresses_to_callsigns() {
        for a in ["N0CALL", "N0CALL  H", "N0CALL-7", "N0CALL/P"] {
            assert_eq!(m17_base(a), "N0CALL", "{a}");
        }
    }
}
