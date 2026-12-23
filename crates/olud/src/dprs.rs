//! A receive-only position gate to APRS-IS for explicitly selected local D-STAR, M17, YSF,
//! DMR and NXDN ingress.
use crate::dstar::DstarMachine;
use crate::m17::M17Machine;
use crate::status::{now_ms, Heard, Shared};
use crate::ysf::YsfMachine;
use crate::{callsigns::Directory, Machine};
use olu_config::{Dprs, DprsSource};
use olu_dstar::dprs::{valid_address, Decoder};
use olu_dstar::DvFrame;
use olu_dmr::Dmrd;
use olu_m17::gnss::{Position, Station};
use olu_m17::StreamFrame;
use olu_ysf::gps::Radio;
use olu_ysf::DataFrame;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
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
/// How long a station stays on the map after its last report.
pub(crate) const MAP_TTL_MS: u128 = 3_600_000;

/// One station's position as an APRS packet, before the gate adds its own path.
pub(crate) struct Report {
    mode: &'static str,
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
                let peer = olu_dstar::header::Call::new(&link.callsign);
                if !self.sources.iter().any(|s| {
                    s.takes_address(from.ip())
                        && s.modules.contains(char::from(module))
                        && (s.takes_peer(&peer.text()) || s.takes_peer(&peer.base()))
                        && s.takes_station(&station)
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
                                mode: "D-STAR",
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

/// What a station's report says, whichever mode it came by.
struct Fix {
    latitude: f64,
    longitude: f64,
    /// From the primary APRS symbol table.
    symbol: char,
    altitude_m: Option<f64>,
    velocity: Option<(u16, f64)>,
}

impl From<Position> for Fix {
    fn from(p: Position) -> Fix {
        Fix {
            latitude: p.latitude,
            longitude: p.longitude,
            symbol: match p.station {
                Station::Fixed => '-',
                Station::Mobile => '>',
                Station::Handheld => '[',
                Station::Other => '/',
            },
            altitude_m: p.altitude_m,
            velocity: p.velocity,
        }
    }
}

impl From<olu_ysf::gps::Position> for Fix {
    fn from(p: olu_ysf::gps::Position) -> Fix {
        Fix {
            latitude: p.latitude,
            longitude: p.longitude,
            symbol: match p.radio {
                Radio::Handheld => '[',
                Radio::Mobile => '>',
                Radio::Repeater => 'r',
                Radio::Other => '/',
            },
            altitude_m: None,
            velocity: None,
        }
    }
}

impl From<olu_dmr::gps::Position> for Fix {
    fn from(p: olu_dmr::gps::Position) -> Fix {
        Fix {
            latitude: p.latitude,
            longitude: p.longitude,
            symbol: '/',
            altitude_m: None,
            velocity: None,
        }
    }
}

fn report(source: &str, mode: &'static str, fix: &Fix) -> Report {
    Report {
        mode: if mode == "C4FM" { "YSF" } else { mode },
        source: source.into(),
        header: format!("{source}>APZOLU,{mode}*"),
        payload: aprs_position(fix),
        received: Instant::now(),
    }
}

/// Whether a source lists this gateway (by address and callsign) and station.
fn listed(s: &DprsSource, from: SocketAddr, peer: &str, station: &str) -> bool {
    s.takes_address(from.ip()) && s.takes_peer(base(peer)) && s.takes_station(station)
}

/// A callsign without its module letter, SSID or other suffix.
fn base(address: &str) -> &str {
    address.split([' ', '-', '/', '.']).next().unwrap_or_default()
}

/// The APRS source of a YSF station as it was sent. An SSID (1-15) is kept; a name, "/P" or a
/// letter suffix such as "-ND" is not part of an APRS address.
fn aprs_source(sent: &str) -> &str {
    let address = sent.split([' ', '/', '.']).next().unwrap_or_default();
    let ssid = address.split_once('-').and_then(|(_, ssid)| ssid.parse::<u8>().ok());
    if valid_address(address) && ssid.is_some_and(|n| (1..=15).contains(&n)) {
        address
    } else {
        base(sent)
    }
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
        let sender = frame.lsf.src.to_string();
        let station = base(&sender);
        if !self
            .sources
            .iter()
            .any(|s| s.modules.contains(module) && listed(s, from, &client.callsign, station))
        {
            return;
        }
        // An SSID the station sends is kept; a module letter or "/P" is not an APRS address.
        let source = sender
            .split([' ', '/', '.'])
            .next()
            .filter(|s| valid_address(s))
            .unwrap_or(station);
        if self
            .out
            .try_send(report(source, "M17", &position.into()))
            .is_ok()
        {
            self.reported.insert(module, stream);
        }
    }
}

/// Reads the position in the data channel of YSF voice calls accepted from a linked gateway.
pub(crate) struct YsfTap {
    sources: Vec<DprsSource>,
    /// The room has one talker at a time.
    stream: Option<(SocketAddr, u32)>,
    decoder: olu_ysf::gps::Decoder,
    reported: bool,
    out: mpsc::Sender<Report>,
}

impl YsfTap {
    pub(crate) fn new(cfg: &Dprs, system: &str, out: mpsc::Sender<Report>) -> Option<Self> {
        let sources = sources(cfg, system);
        (!sources.is_empty()).then(|| Self {
            sources,
            stream: None,
            decoder: Default::default(),
            reported: false,
            out,
        })
    }

    pub(crate) fn receive(&mut self, machine: &YsfMachine, from: SocketAddr, frame: &DataFrame) {
        let YsfMachine::Reflector(reflector) = machine else {
            return;
        };
        let stream = Some((from, frame.stream_id));
        if self.stream != stream {
            self.stream = stream;
            self.decoder = Default::default();
            self.reported = false;
        }
        if self.reported {
            return;
        }
        let station = frame.src.base();
        let Some(gateway) = reflector.clients().find(|c| c.address == from) else {
            return;
        };
        if !self
            .sources
            .iter()
            .any(|s| listed(s, from, &gateway.callsign, &station))
        {
            return;
        }
        if let Some(position) = self.decoder.push(frame) {
            self.reported = self
                .out
                .try_send(report(aprs_source(&frame.src.text()), "C4FM", &position.into()))
                .is_ok();
        }
    }
}

struct DmrStream {
    from: SocketAddr,
    stream_id: u32,
    src: u32,
    decoder: olu_dmr::gps::Decoder,
    reported: bool,
}

/// Reads the position in the embedded signalling of DMR voice calls accepted from a repeater
/// logged in to a master. The radio ID's callsign comes from the user list.
pub(crate) struct DmrTap {
    sources: Vec<DprsSource>,
    callsigns: Arc<Directory>,
    /// One stream per repeater and slot.
    active: HashMap<(SocketAddr, bool), DmrStream>,
    out: mpsc::Sender<Report>,
}

impl DmrTap {
    pub(crate) fn new(
        cfg: &Dprs,
        system: &str,
        callsigns: Arc<Directory>,
        out: mpsc::Sender<Report>,
    ) -> Option<Self> {
        let sources = sources(cfg, system);
        (!sources.is_empty()).then(|| Self {
            sources,
            callsigns,
            active: HashMap::new(),
            out,
        })
    }

    pub(crate) fn receive(&mut self, machine: &Machine, from: SocketAddr, frame: &Dmrd) {
        let Machine::Master(master) = machine else {
            return;
        };
        if !self
            .sources
            .iter()
            .any(|s| s.takes_address(from.ip()))
        {
            return;
        }
        let key = (from, frame.slot() == olu_core::Slot::Two);
        if frame.is_terminator() {
            self.active.remove(&key);
            return;
        }
        // Repeaters that reconnect from new ports leave entries behind.
        if self.active.len() >= MAX_RECENT && !self.active.contains_key(&key) {
            self.active.clear();
        }
        let new = || DmrStream {
            from,
            stream_id: frame.stream_id,
            src: frame.src,
            decoder: Default::default(),
            reported: false,
        };
        let stream = self.active.entry(key).or_insert_with(new);
        if (stream.stream_id, stream.src) != (frame.stream_id, frame.src) {
            *stream = new();
        }
        if stream.reported {
            return;
        }
        let Some(position) = stream.decoder.push(frame) else {
            return;
        };
        let Some((station, _)) = self.callsigns.lookup(stream.src) else {
            return;
        };
        let station = base(&station);
        let peer = master
            .peers()
            .find(|p| p.addr == stream.from)
            .and_then(|p| p.config.as_ref())
            .map(|c| c.callsign.trim());
        if peer.is_some_and(|peer| self.sources.iter().any(|s| listed(s, from, peer, station))) {
            stream.reported = self
                .out
                .try_send(report(station, "DMR", &position.into()))
                .is_ok();
        }
    }
}

impl From<olu_nxdn::gps::Position> for Fix {
    fn from(p: olu_nxdn::gps::Position) -> Fix {
        Fix {
            latitude: p.latitude,
            longitude: p.longitude,
            symbol: '/',
            altitude_m: None,
            velocity: p.velocity,
        }
    }
}

/// Reads the position NXDN radios send as a data call, from a gateway linked to a reflector.
/// The NXDN ID's callsign comes from the NXDN ID list.
pub(crate) struct NxdnTap {
    sources: Vec<DprsSource>,
    callsigns: Arc<Directory>,
    /// The reflector has one talker at a time.
    sender: Option<(SocketAddr, u16)>,
    decoder: olu_nxdn::gps::Decoder,
    out: mpsc::Sender<Report>,
}

impl NxdnTap {
    pub(crate) fn new(
        cfg: &Dprs,
        system: &str,
        callsigns: Arc<Directory>,
        out: mpsc::Sender<Report>,
    ) -> Option<Self> {
        let sources = sources(cfg, system);
        (!sources.is_empty()).then(|| Self {
            sources,
            callsigns,
            sender: None,
            decoder: Default::default(),
            out,
        })
    }

    pub(crate) fn receive(
        &mut self,
        machine: &crate::nxdn::NxdnMachine,
        from: SocketAddr,
        frame: &olu_nxdn::DataFrame,
    ) {
        let crate::nxdn::NxdnMachine::Reflector(reflector) = machine else {
            return;
        };
        let sender = Some((from, frame.src));
        if self.sender != sender {
            self.sender = sender;
            self.decoder = Default::default();
        }
        let Some(position) = self.decoder.push(&frame.frame) else {
            return;
        };
        let Some((station, _)) = self.callsigns.lookup(u32::from(frame.src)) else {
            return;
        };
        let station = base(&station);
        let Some(gateway) = reflector.clients().find(|c| c.address == from) else {
            return;
        };
        if self
            .sources
            .iter()
            .any(|s| listed(s, from, &gateway.callsign, station))
        {
            let _ = self.out.try_send(report(station, "NXDN", &position.into()));
        }
    }
}

/// An uncompressed APRS position, with course and speed and altitude where known.
fn aprs_position(p: &Fix) -> String {
    // Hundredths of a minute, rounded once so that 59.999 minutes carries into the degrees.
    let parts = |degrees: f64| {
        let t = (degrees.abs() * 6000.0).round() as u32;
        (t / 6000, t % 6000 / 100, t % 100)
    };
    let (a, b, c) = parts(p.latitude);
    let (d, e, f) = parts(p.longitude);
    let ns = if p.latitude < 0.0 { 'S' } else { 'N' };
    let ew = if p.longitude < 0.0 { 'W' } else { 'E' };
    let symbol = p.symbol;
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

/// Latitude, longitude and symbol of an uncompressed APRS position, with or without a time.
fn coordinates(payload: &str) -> Option<(f64, f64, char)> {
    let start = if payload.starts_with(['!', '=']) {
        1
    } else {
        8
    };
    let field = payload.get(start..start + 19)?;
    let degrees = |value: &str, digits: usize, negative: &str| {
        let whole: f64 = value.get(..digits)?.parse().ok()?;
        let minutes: f64 = value.get(digits..digits + 5)?.parse().ok()?;
        let d = whole + minutes / 60.0;
        Some(if value.ends_with(negative) { -d } else { d })
    };
    Some((
        degrees(field.get(..8)?, 2, "S")?,
        degrees(field.get(9..18)?, 3, "W")?,
        field.chars().last()?,
    ))
}

/// Puts a report on the dashboard's map: each station's latest, for an hour.
fn show(status: &Shared, report: &Report) {
    let Some((latitude, longitude, symbol)) = coordinates(&report.payload) else {
        return;
    };
    let time_unix_ms = now_ms().saturating_sub(report.received.elapsed().as_millis());
    let mut status = status.write().expect("status lock");
    let map = &mut status.positions;
    let callsign = report.source.to_ascii_uppercase();
    map.retain(|p| p.callsign != callsign && now_ms().saturating_sub(p.time_unix_ms) < MAP_TTL_MS);
    if map.len() < MAX_RECENT {
        map.push(Heard {
            callsign,
            mode: report.mode,
            latitude,
            longitude,
            symbol,
            time_unix_ms,
        });
    }
}

struct Connection {
    /// Reads and discards what the server sends; it ends when the server hangs up.
    drain: tokio::task::JoinHandle<()>,
    write: OwnedWriteHalf,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.drain.abort();
    }
}

struct ServerConn {
    name: String,
    conn: Option<Connection>,
    retry_at: Instant,
}

impl Connection {
    async fn connect(server: &str, callsign: &str, passcode: &str) -> io::Result<Self> {
        let stream = TcpStream::connect(server).await?;
        stream.set_nodelay(true)?;
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let login = format!(
            "user {callsign} pass {passcode} vers OpenLinkUniversal {}\r\n",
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
                .is_some_and(|call| call.eq_ignore_ascii_case(callsign))
                && words
                    .next()
                    .is_some_and(|state| state.trim_end_matches(',') == "verified");
            if !verified {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "APRS-IS login was not verified",
                ));
            }
            let drain = tokio::spawn(drain(read));
            return Ok(Self { drain, write });
        }
    }
}

async fn drain(mut read: BufReader<OwnedReadHalf>) {
    let mut discard = [0; 1024];
    while matches!(read.read(&mut discard).await, Ok(n) if n > 0) {}
}

struct Sent {
    time: Instant,
    payload: String,
}

async fn gate(
    cfg: Dprs,
    passcode: String,
    mut reports: mpsc::Receiver<Report>,
    status: Shared,
) {
    let servers: Vec<String> = std::iter::once(cfg.server.clone())
        .chain(cfg.extra_servers.clone())
        .filter(|s| !s.is_empty())
        .collect();
    let mut conns: Vec<ServerConn> = servers
        .into_iter()
        .map(|name| ServerConn {
            name,
            conn: None,
            retry_at: Instant::now(),
        })
        .collect();
    let mut recent: HashMap<String, Sent> = HashMap::new();

    while let Some(report) = reports.recv().await {
        // The map does not wait for APRS-IS.
        if cfg.show_on_map {
            show(&status, &report);
        }
        if !cfg.sends() {
            continue;
        }
        let now = Instant::now();
        if now.duration_since(report.received) >= MIN_INTERVAL {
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

        // Connect any server that is not connected and whose retry time has passed.
        for c in &mut conns {
            if c.conn.as_ref().is_some_and(|conn| conn.drain.is_finished()) {
                c.conn = None;
            }
            if c.conn.is_none() && now >= c.retry_at {
                c.conn = match timeout(
                    IO_TIMEOUT,
                    Connection::connect(&c.name, &cfg.login, &passcode),
                )
                .await
                {
                    Ok(Ok(connection)) => Some(connection),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, server = %c.name, "D-PRS APRS-IS connection failed");
                        c.retry_at = Instant::now() + RETRY;
                        None
                    }
                    Err(_) => {
                        tracing::warn!(server = %c.name, "D-PRS APRS-IS connection timed out");
                        c.retry_at = Instant::now() + RETRY;
                        None
                    }
                };
            }
        }

        let line = format!("{},qAR,{}:{}\r\n", report.header, cfg.login, report.payload);
        if line.len() > 512 || Instant::now().duration_since(report.received) >= MIN_INTERVAL {
            continue;
        }

        // Write to every connected server. A failure drops only that connection;
        // the others keep sending, and the failed one is retried on the next report.
        // Attempted writes count as sent: TCP can fail after the server gets the report.
        let mut tried = false;
        for c in &mut conns {
            let Some(conn) = c.conn.as_mut() else { continue };
            tried = true;
            if !matches!(
                timeout(IO_TIMEOUT, conn.write.write_all(line.as_bytes())).await,
                Ok(Ok(()))
            ) {
                tracing::warn!(server = %c.name, "D-PRS APRS-IS write failed");
                c.conn = None;
                c.retry_at = Instant::now() + RETRY;
            }
        }

        if tried {
            recent.insert(
                station,
                Sent {
                    time: now,
                    payload: report.payload,
                },
            );
        }
    }
}

pub(crate) async fn task(
    cfg: Dprs,
    passcode: String,
    reports: mpsc::Receiver<Report>,
    status: Shared,
    mut stop: watch::Receiver<bool>,
) {
    tokio::select! {
        _ = gate(cfg, passcode, reports, status) => {}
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
        assert_eq!(aprs_position(&p.into()), "!3545.00N/07838.40W>360/027/A=000328");
        let p = Position {
            station: Station::Fixed,
            latitude: -1.999_999,
            longitude: 179.999_999,
            altitude_m: Some(-20.0),
            velocity: None,
        };
        assert_eq!(aprs_position(&p.into()), "!0200.00S/18000.00E-");
    }

    #[test]
    fn coordinates_of_aprs_text() {
        let (lat, lon, symbol) = coordinates("!3545.00N/07838.40W>360/027").unwrap();
        assert!((lat - 35.75).abs() < 1e-9 && (lon + 78.64).abs() < 1e-9 && symbol == '>');
        let (lat, lon, symbol) = coordinates("@092345z0130.00S\\13536.00E[hi").unwrap();
        assert!((lat + 1.5).abs() < 1e-9 && (lon - 135.6).abs() < 1e-9 && symbol == '[');
        for bad in ["", "!", "!3545.00N", "!35x5.00N/07838.40W>", "hello"] {
            assert!(coordinates(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn addresses_to_callsigns() {
        for a in ["N0CALL", "N0CALL  H", "N0CALL-7", "N0CALL/P"] {
            assert_eq!(base(a), "N0CALL", "{a}");
        }
    }

    #[test]
    fn aprs_source_keeps_the_ssid() {
        for (sent, source) in [
            ("N0CALL-7", "N0CALL-7"),
            ("N0CALL", "N0CALL"),
            ("N0CALL-7/BOB", "N0CALL-7"),
            ("N0CALL/P", "N0CALL"),
            ("N0CALL  H", "N0CALL"),
            ("N0CALL-FT3D", "N0CALL"),
            ("N0CALL-AL", "N0CALL"),
            ("N0CALL-16", "N0CALL"),
        ] {
            assert_eq!(aprs_source(sent), source, "{sent}");
        }
    }

    /// A server that hangs up between reports must not swallow the next one.
    #[tokio::test]
    async fn reconnects_after_the_server_hangs_up() {
        use crate::status::Status;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = Dprs {
            server: server.local_addr().unwrap().to_string(),
            login: "N0CALL-10".into(),
            passcode_file: "unused".into(),
            show_on_map: false,
            public_map: false,
            sources: Vec::new(),
            extra_servers: Vec::new(),
        };
        let (tx, rx) = mpsc::channel(4);
        let status: Shared = Arc::new(RwLock::new(Status::default()));
        tokio::spawn(gate(cfg, "1".into(), rx, status));
        for source in ["N0AAA-7", "N0BBB"] {
            tx.send(Report {
                mode: "YSF",
                source: source.into(),
                header: format!("{source}>APZOLU,C4FM*"),
                payload: "!3545.00N/07838.40W[".into(),
                received: Instant::now(),
            })
            .await
            .unwrap();
            let (stream, _) = timeout(IO_TIMEOUT, server.accept()).await.expect("connects").unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            stream.write_all(b"# logresp N0CALL-10 verified, server TEST\r\n").await.unwrap();
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("{source}>APZOLU,C4FM*,qAR,N0CALL-10:!3545.00N/07838.40W[\r\n"));
            drop(stream);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    use std::sync::{Mutex, RwLock};

    /// A report must reach every configured server (primary + extra_servers).
    /// One server's connection failing must not stop the others.
    #[tokio::test]
    async fn report_is_fanned_out_to_all_servers() {
        use crate::status::Status;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let addr_str = addr.to_string();

        let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let captured2 = captured.clone();
        tokio::spawn(async move {
            for _ in 0..2usize {
                let (mut stream, _) = listener.accept().await.unwrap();
                let cap = captured2.clone();
                tokio::spawn(async move {
                    let _ = stream.write_all(b"# logresp N0CALL-10 verified\r\n").await;
                    let mut buf = [0; 1024];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        cap.lock().unwrap().push(buf[..n].to_vec());
                    }
                });
            }
        });

        let cfg = Dprs {
            server: addr_str.clone(),
            login: "N0CALL-10".into(),
            passcode_file: "/tmp/nonexistent".into(),
            show_on_map: false,
            public_map: false,
            sources: Vec::new(),
            extra_servers: vec![addr_str],
        };

        let (_tx, rx) = mpsc::channel::<Report>(16);
        let status: Shared = Arc::new(RwLock::new(Status::default()));

        // Split the channel: send the report, then drop the sender so gate exits.
        let (tx, rx2) = mpsc::channel::<Report>(16);
        let _ = rx; // unused
        let gate_task = tokio::spawn(gate(cfg, "test-pass".into(), rx2, status));

        let report = Report {
            mode: "D-STAR",
            source: "N0CALL".into(),
            header: "N0CALL>APZOLU,DSTAR*".into(),
            payload: "!3545.00N/07838.40W>".into(),
            received: Instant::now(),
        };
        tx.send(report).await.unwrap();
        drop(tx);

        let _ = gate_task.await;
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        let lines = captured.lock().unwrap().clone();
        let data_lines: Vec<&[u8]> = lines
            .iter()
            .filter(|l| l.starts_with(b"N0CALL>APZOLU"))
            .map(|l| l.as_slice())
            .collect();
        assert_eq!(
            data_lines.len(),
            2,
            "expected the report on both server connections, got {}: {:?}",
            data_lines.len(),
            lines
        );
    }
}
