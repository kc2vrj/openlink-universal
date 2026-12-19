//! A receive-only GPS-A gate for explicitly selected local D-STAR ingress.
use crate::dstar::DstarMachine;
use olu_config::{Dprs, DprsSource};
use olu_dstar::dprs::{Decoder, Position};
use olu_dstar::DvFrame;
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

pub(crate) struct Report {
    position: Position,
    received: Instant,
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
        let sources: Vec<_> = cfg
            .sources
            .iter()
            .filter(|s| s.system == system)
            .cloned()
            .collect();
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
                                position,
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
        let station = report.position.source().to_ascii_uppercase();
        recent.retain(|_, sent| now.duration_since(sent.time) < DUPLICATE_TTL);
        if recent.get(&station).is_some_and(|sent| {
            now.duration_since(sent.time) < MIN_INTERVAL
                || sent.payload == report.position.payload()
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
        let line = report.position.gated_line(&cfg.login);
        if line.len() > 512 || Instant::now().duration_since(report.received) >= MIN_INTERVAL {
            continue;
        }
        let c = conn.as_mut().expect("connected");
        // Remember attempted writes too: TCP can fail after the server gets the report.
        recent.insert(
            station,
            Sent {
                time: Instant::now(),
                payload: report.position.payload().into(),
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
