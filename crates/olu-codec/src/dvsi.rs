//! DVSI AMBE-3000 / AMBE-3003 vocoder chips: ThumbDV, DV3000 and the USB-3000/3003 on a serial
//! port, or an AMBEserver over UDP. D-STAR AMBE (2400x1200 with FEC) and AMBE+2 (2450, no FEC);
//! the DMR 72-bit frame is made from the 49 AMBE+2 bits with OLU's own FEC, so one channel rate
//! serves DMR, NXDN and YSF alike.
//!
//! The chip speaks packets: `0x61`, a 16-bit length, a type (control, channel data, speech), then
//! fields. Parity (a trailing `0x2F` field with the XOR of the bytes after `0x61`) is on after a
//! reset; it is switched off once the device answers. One request is outstanding at a time per
//! device. A device that stops answering is opened and set up again on the next frame.

use crate::provider::{check_len, Capability, CodecError, Decoder, Encoder, Profile, Provider};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const START: u8 = 0x61;
pub const TYPE_CONTROL: u8 = 0x00;
pub const TYPE_CHANNEL: u8 = 0x01;
pub const TYPE_SPEECH: u8 = 0x02;

const F_SPEECHD: u8 = 0x00;
const F_CHAND: u8 = 0x01;
const F_ECMODE: u8 = 0x05;
const F_DCMODE: u8 = 0x06;
const F_RATEP: u8 = 0x0A;
const F_INIT: u8 = 0x0B;
const F_CHANFMT: u8 = 0x15;
const F_SPCHFMT: u8 = 0x16;
const F_PARITY: u8 = 0x2F;
const F_PRODID: u8 = 0x30;
const F_VERSTRING: u8 = 0x31;
const F_COMPAND: u8 = 0x32;
const F_RESET: u8 = 0x33;
const F_READY: u8 = 0x39;
const F_PARITYMODE: u8 = 0x3F;
const F_CHANNEL0: u8 = 0x40;
const F_GAIN: u8 = 0x4B;

/// A channel rate: the RATEP words and the bits in one 20 ms frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub ratep: [u8; 12],
    pub bits: u8,
}

/// D-STAR: AMBE 2400 voice + 1200 FEC, 72 bits.
pub const RATE_DSTAR: Rate = Rate { ratep: [0x01, 0x30, 0x07, 0x63, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48], bits: 72 };
/// AMBE+2 2450 without FEC, 49 bits (NXDN, YSF; DMR with OLU's FEC).
pub const RATE_AMBE2: Rate = Rate { ratep: [0x04, 0x31, 0x07, 0x54, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x70, 0x31], bits: 49 };

fn rate_for(p: Profile) -> Option<Rate> {
    match p {
        Profile::AmbeDstar => Some(RATE_DSTAR),
        Profile::Ambe2 | Profile::Ambe2Dmr => Some(RATE_AMBE2),
        _ => None,
    }
}

/// One packet: `body` is the fields after the type byte. With `parity`, the parity field is
/// appended and counted in the length.
pub fn packet(kind: u8, body: &[u8], parity: bool) -> Vec<u8> {
    let len = body.len() + if parity { 2 } else { 0 };
    let mut p = Vec::with_capacity(4 + len);
    p.extend_from_slice(&[START, (len >> 8) as u8, len as u8, kind]);
    p.extend_from_slice(body);
    if parity {
        p.push(F_PARITY);
        let x = p[1..].iter().fold(0u8, |a, &b| a ^ b);
        p.push(x);
    }
    p
}

/// The type and fields of a whole packet, without a valid trailing parity field. `None` if it is
/// not a packet, or its parity field is wrong.
pub fn fields(p: &[u8]) -> Option<(u8, &[u8])> {
    if p.len() < 4 || p[0] != START || usize::from(p[1]) << 8 | usize::from(p[2]) != p.len() - 4 {
        return None;
    }
    let body = &p[4..];
    if body.len() >= 2 && body[body.len() - 2] == F_PARITY {
        let x = p[1..p.len() - 1].iter().fold(0u8, |a, &b| a ^ b);
        if x == p[p.len() - 1] {
            return Some((p[3], &body[..body.len() - 2]));
        }
        // A data byte that happens to be 0x2F before the last byte: not a parity field. Speech
        // and channel bodies have exact lengths, checked by their parsers.
    }
    Some((p[3], body))
}

/// Encode request: 160 samples for `channel` (its field is sent for AMBE-3003 channels and for
/// channel 0 of an AMBE-3000, as the chip accepts it).
pub fn speech_packet(channel: u8, pcm: &[i16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(3 + 2 * pcm.len());
    b.extend_from_slice(&[F_CHANNEL0 + channel, F_SPEECHD, pcm.len() as u8]);
    for s in pcm {
        b.extend_from_slice(&s.to_be_bytes());
    }
    packet(TYPE_SPEECH, &b, false)
}

/// Decode request: one frame of `bits` bits. An AMBE-3000 takes no channel field here.
pub fn channel_packet(channel: Option<u8>, bits: u8, data: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(3 + data.len());
    if let Some(c) = channel {
        b.push(F_CHANNEL0 + c);
    }
    b.extend_from_slice(&[F_CHAND, bits]);
    b.extend_from_slice(data);
    packet(TYPE_CHANNEL, &b, false)
}

/// Channel setup: rate, no echo canceller/companding/formats, gains, then init of encoder and
/// decoder.
pub fn config_packet(channel: u8, rate: &Rate, gain_in: i8, gain_out: i8) -> Vec<u8> {
    let mut b = vec![F_CHANNEL0 + channel, F_ECMODE, 0, 0, F_DCMODE, 0, 0, F_COMPAND, 0, F_RATEP];
    b.extend_from_slice(&rate.ratep);
    b.extend_from_slice(&[F_CHANFMT, 0, 0, F_SPCHFMT, 0, 0, F_GAIN, gain_in as u8, gain_out as u8, F_INIT, 3]);
    packet(TYPE_CONTROL, &b, false)
}

/// Strip a leading channel field; returns the channel (if any) and the rest.
fn channel_of(f: &[u8]) -> (Option<u8>, &[u8]) {
    match f.first() {
        Some(&c) if (F_CHANNEL0..F_CHANNEL0 + 3).contains(&c) => (Some(c - F_CHANNEL0), &f[1..]),
        _ => (None, f),
    }
}

/// A speech packet's channel and samples.
pub fn parse_speech(p: &[u8]) -> Option<(Option<u8>, Vec<i16>)> {
    let (TYPE_SPEECH, f) = fields(p)? else { return None };
    let (ch, f) = channel_of(f);
    let n = usize::from(*f.get(1)?);
    if f[0] != F_SPEECHD || f.len() != 2 + 2 * n {
        return None;
    }
    Some((ch, f[2..].chunks(2).map(|c| i16::from_be_bytes([c[0], c[1]])).collect()))
}

/// A channel packet's channel, bit count and data.
pub fn parse_channel(p: &[u8]) -> Option<(Option<u8>, u8, Vec<u8>)> {
    let (TYPE_CHANNEL, f) = fields(p)? else { return None };
    let (ch, f) = channel_of(f);
    let bits = *f.get(1)?;
    if f[0] != F_CHAND || f.len() != 2 + usize::from(bits).div_ceil(8) {
        return None;
    }
    Some((ch, bits, f[2..].to_vec()))
}

/// A control reply is (field, status) pairs, the channel echo included: every status must be 0,
/// and the last field `want_last`.
fn control_ok(f: &[u8], want_last: u8) -> bool {
    f.len() >= 2 && f.len() % 2 == 0 && f.chunks(2).all(|c| c[1] == 0) && f[f.len() - 2] == want_last
}

/// A link to the chip: whole packets in and out.
pub trait Transport: Send {
    fn send(&mut self, pkt: &[u8]) -> io::Result<()>;
    /// The next whole packet, or `TimedOut`.
    fn recv(&mut self, timeout: Duration) -> io::Result<Vec<u8>>;
}

/// An AMBEserver: one packet per datagram.
pub struct Udp(std::net::UdpSocket);

impl Udp {
    pub fn connect(server: &str) -> io::Result<Udp> {
        let addr = std::net::ToSocketAddrs::to_socket_addrs(server)?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{server} did not resolve")))?;
        let bind = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
        let s = std::net::UdpSocket::bind(bind)?;
        s.connect(addr)?;
        Ok(Udp(s))
    }
}

impl Transport for Udp {
    fn send(&mut self, pkt: &[u8]) -> io::Result<()> {
        self.0.send(pkt).map(|_| ())
    }
    fn recv(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 1024];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.0.set_read_timeout(Some(left))?;
            match self.0.recv(&mut buf) {
                Ok(n) if n >= 4 && buf[0] == START => return Ok(buf[..n].to_vec()),
                Ok(_) => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Err(io::ErrorKind::TimedOut.into()),
                Err(e) => return Err(e),
            }
        }
    }
}

/// A serial port (USB or UART), raw 8N1.
pub struct Serial {
    file: std::fs::File,
    buf: Vec<u8>,
    /// A write that cannot finish in this time (the device stopped reading, or never raised
    /// CTS) fails, rather than holding up the transcoder and everything waiting on it.
    write_timeout: Duration,
}

/// See [`Serial::write_timeout`].
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

impl Serial {
    /// Open `path` at `baud` (230400 for a DV3000 board, 460800 for a ThumbDV), with RTS/CTS
    /// flow control if `rts_cts`.
    #[cfg(unix)]
    pub fn open(path: &str, baud: u32, rts_cts: bool) -> io::Result<Serial> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let file = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path)?;
        let fd = file.as_raw_fd();
        let speed = match baud {
            9600 => libc::B9600,
            19200 => libc::B19200,
            38400 => libc::B38400,
            57600 => libc::B57600,
            115200 => libc::B115200,
            230400 => libc::B230400,
            460800 => libc::B460800,
            921600 => libc::B921600,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsupported baud rate {baud}"))),
        };
        // SAFETY: termios on a descriptor this function owns; every call is checked.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::cfmakeraw(&mut t);
            t.c_cflag |= libc::CLOCAL | libc::CREAD;
            t.c_cflag &= !(libc::CSTOPB | libc::PARENB);
            if rts_cts {
                t.c_cflag |= libc::CRTSCTS;
            } else {
                t.c_cflag &= !libc::CRTSCTS;
            }
            t.c_cc[libc::VMIN] = 0;
            t.c_cc[libc::VTIME] = 0;
            if libc::cfsetispeed(&mut t, speed) != 0 || libc::cfsetospeed(&mut t, speed) != 0 || libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::tcflush(fd, libc::TCIOFLUSH);
        }
        // Non-blocking throughout: reads and writes wait in poll(), each with a deadline.
        Ok(Serial { file, buf: Vec::new(), write_timeout: WRITE_TIMEOUT })
    }

    #[cfg(not(unix))]
    pub fn open(_path: &str, _baud: u32, _rts_cts: bool) -> io::Result<Serial> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "serial DVSI devices need a Unix host"))
    }

    /// A whole packet at the front of the buffer, after dropping anything before a start byte.
    fn take(&mut self) -> Option<Vec<u8>> {
        match self.buf.iter().position(|&b| b == START) {
            Some(i) => drop(self.buf.drain(..i)),
            None => self.buf.clear(),
        }
        if self.buf.len() < 4 {
            return None;
        }
        let n = 4 + (usize::from(self.buf[1]) << 8 | usize::from(self.buf[2]));
        if self.buf[3] > TYPE_SPEECH || n > 1024 {
            // Not a packet header: resynchronise on the next start byte.
            self.buf.remove(0);
            return self.take();
        }
        (self.buf.len() >= n).then(|| self.buf.drain(..n).collect())
    }

    #[cfg(unix)]
    fn wait(&self, left: Duration) -> io::Result<bool> {
        self.wait_for(libc::POLLIN, left)
    }

    /// Wait until the device can take more bytes, at most `left`.
    #[cfg(unix)]
    fn wait_writable(&self, left: Duration) -> io::Result<bool> {
        self.wait_for(libc::POLLOUT, left)
    }

    #[cfg(not(unix))]
    fn wait_writable(&self, _left: Duration) -> io::Result<bool> {
        Ok(true)
    }

    #[cfg(unix)]
    fn wait_for(&self, events: libc::c_short, left: Duration) -> io::Result<bool> {
        use std::os::unix::io::AsRawFd;
        let mut p = libc::pollfd { fd: self.file.as_raw_fd(), events, revents: 0 };
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: one pollfd, owned here.
        let r = unsafe { libc::poll(&mut p, 1, ms) };
        if r < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(e) };
        }
        if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 && p.revents & events == 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "serial device gone"));
        }
        Ok(r > 0)
    }

    #[cfg(not(unix))]
    fn wait(&self, _left: Duration) -> io::Result<bool> {
        Ok(true)
    }
}

impl Transport for Serial {
    fn send(&mut self, pkt: &[u8]) -> io::Result<()> {
        let deadline = Instant::now() + self.write_timeout;
        let mut rest = pkt;
        while !rest.is_empty() {
            match self.file.write(rest) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "serial device took no bytes")),
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() || !self.wait_writable(left)? && Instant::now() >= deadline {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "serial device stopped taking data"));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 512];
        loop {
            if let Some(p) = self.take() {
                return Ok(p);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self.wait(left)? {
                match self.file.read(&mut chunk) {
                    Ok(0) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "serial device closed")),
                    Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                    Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

/// Where a device is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Serial { path: String, baud: u32, rts_cts: bool },
    /// AMBEserver `host:port`.
    Server(String),
}

#[derive(Debug, Clone)]
pub struct DeviceConfig {
    /// Provider name, as shown in the status and logs.
    pub name: String,
    /// Wait after a failed open before trying again.
    pub retry: Duration,
    pub link: Link,
    /// 1 (AMBE-3000) or 3 (AMBE-3003).
    pub channels: u8,
    /// Chip gains in dB, -90..=90.
    pub gain_in: i8,
    pub gain_out: i8,
    /// Longest wait for one reply.
    pub timeout: Duration,
}

impl DeviceConfig {
    pub fn new(name: &str, link: Link) -> DeviceConfig {
        DeviceConfig { name: name.into(), link, channels: 1, gain_in: 0, gain_out: 0, timeout: Duration::from_millis(500), retry: Duration::from_secs(5) }
    }
}

/// What the device reported, and how it has done.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct DeviceStatus {
    pub product: String,
    pub version: String,
    pub open: bool,
    pub frames: u64,
    pub errors: u64,
    pub last_error: String,
    /// Longest request/reply time, microseconds.
    pub max_us: u64,
}

/// INIT bits: encoder, decoder.
const INIT_ENC: u8 = 1;
const INIT_DEC: u8 = 2;

#[derive(Debug, Clone, Default)]
struct ChanState {
    /// The rate the chip's channel is set to (`None`: set it before the next request).
    rate: Option<Rate>,
    /// The rate its users need, while it has any.
    assigned: Option<Rate>,
    encoders: usize,
    decoders: usize,
    /// Halves to reset before the next request: a new encoder or decoder starts from a clean
    /// state, without disturbing the other half.
    init: u8,
}

struct Device {
    cfg: DeviceConfig,
    io: Option<Box<dyn Transport>>,
    chans: Vec<ChanState>,
    status: DeviceStatus,
    /// A copy of `status` after each request, read without waiting for the device lock (which
    /// is held for a whole request, a timeout included).
    published: Arc<Mutex<DeviceStatus>>,
    /// After a failed open: no new attempt before this, and frames fail at once (a missing
    /// device must not hold up the transcoder for a reply timeout per frame).
    retry_at: Option<Instant>,
    /// Set by tests: the transport to use instead of opening `cfg.link`.
    #[allow(clippy::type_complexity)]
    opener: Option<Box<dyn FnMut() -> io::Result<Box<dyn Transport>> + Send>>,
}

fn err(name: &str, what: impl std::fmt::Display) -> CodecError {
    CodecError::Provider(name.into(), what.to_string())
}

impl Device {
    fn open(&mut self) -> io::Result<Box<dyn Transport>> {
        if let Some(o) = &mut self.opener {
            return o();
        }
        Ok(match &self.cfg.link {
            Link::Serial { path, baud, rts_cts } => Box::new(Serial::open(path, *baud, *rts_cts)?),
            Link::Server(s) => Box::new(Udp::connect(s)?),
        })
    }

    /// Send and wait for the reply that `want` accepts; other packets are skipped.
    fn ask<T>(io: &mut dyn Transport, pkt: &[u8], timeout: Duration, want: impl Fn(&[u8]) -> Option<T>) -> io::Result<T> {
        io.send(pkt)?;
        let deadline = Instant::now() + timeout;
        loop {
            let p = io.recv(deadline.saturating_duration_since(Instant::now()))?;
            if let Some(t) = want(&p) {
                return Ok(t);
            }
        }
    }

    /// Open the link and bring the chip to a known state: reset, parity off, identity.
    fn start(&mut self) -> io::Result<()> {
        let mut io = self.open()?;
        let t = self.cfg.timeout;
        let ready = |p: &[u8]| matches!(fields(p), Some((TYPE_CONTROL, [F_READY, ..]))).then_some(());
        // A reset takes the chip some time; one retry covers a reply lost while it restarted.
        let r = Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_RESET], true), t * 2, ready);
        if r.is_err() {
            Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_RESET], true), t * 2, ready)?;
        }
        let ok = Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_PARITYMODE, 0], true), t, |p| match fields(p) {
            Some((TYPE_CONTROL, [F_PARITYMODE, s, ..])) => Some(*s == 0),
            _ => None,
        })?;
        if !ok {
            return Err(io::Error::other("the chip refused to switch parity off"));
        }
        let text = |id: u8| {
            move |p: &[u8]| match fields(p) {
                Some((TYPE_CONTROL, [f, rest @ ..])) if *f == id => Some(String::from_utf8_lossy(rest).trim_end_matches('\0').to_string()),
                _ => None,
            }
        };
        self.status.product = Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_PRODID], false), t, text(F_PRODID))?;
        self.status.version = Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_VERSTRING], false), t, text(F_VERSTRING))?;
        for c in &mut self.chans {
            c.rate = None;
        }
        self.io = Some(io);
        self.status.open = true;
        Ok(())
    }

    /// Run one request on `channel` at `rate`, setting the channel up first if needed. Any
    /// failure closes the link, so the next request starts it again.
    fn run<T>(&mut self, channel: u8, rate: Rate, req: &[u8], want: impl Fn(&[u8]) -> Option<T>) -> Result<T, CodecError> {
        let t0 = Instant::now();
        let r = (|| -> io::Result<T> {
            if self.io.is_none() {
                if self.retry_at.is_some_and(|at| t0 < at) {
                    return Err(io::Error::new(io::ErrorKind::NotConnected, "device unavailable; retrying"));
                }
                if let Err(e) = self.start() {
                    self.retry_at = Some(Instant::now() + self.cfg.retry);
                    return Err(e);
                }
                self.retry_at = None;
            }
            let t = self.cfg.timeout;
            let (gi, go) = (self.cfg.gain_in, self.cfg.gain_out);
            let ch = usize::from(channel);
            let io = self.io.as_mut().expect("started above");
            let reply = |p: &[u8]| match fields(p) {
                Some((TYPE_CONTROL, f)) if f.contains(&F_INIT) => Some(control_ok(f, F_INIT)),
                _ => None,
            };
            let c = &mut self.chans[ch];
            if c.rate != Some(rate) {
                if !Self::ask(io.as_mut(), &config_packet(channel, &rate, gi, go), t, reply)? {
                    return Err(io::Error::other("the chip refused the channel setup"));
                }
                c.rate = Some(rate);
                c.init = 0;
            } else if c.init != 0 {
                if !Self::ask(io.as_mut(), &packet(TYPE_CONTROL, &[F_CHANNEL0 + channel, F_INIT, c.init], false), t, reply)? {
                    return Err(io::Error::other("the chip refused to reset the channel"));
                }
                c.init = 0;
            }
            Self::ask(io.as_mut(), req, t, want)
        })();
        let out = match r {
            Ok(v) => {
                self.status.frames += 1;
                self.status.max_us = self.status.max_us.max(t0.elapsed().as_micros() as u64);
                Ok(v)
            }
            Err(e) => {
                self.io = None;
                self.status.open = false;
                self.status.errors += 1;
                if e.kind() != io::ErrorKind::NotConnected || self.status.last_error.is_empty() {
                    self.status.last_error = e.to_string();
                }
                Err(err(&self.cfg.name, e))
            }
        };
        self.publish();
        out
    }

    fn publish(&self) {
        *self.published.lock().unwrap_or_else(|p| p.into_inner()) = self.status.clone();
    }
}

/// One DVSI device as a codec provider.
#[derive(Clone)]
pub struct Dvsi {
    name: String,
    dev: Arc<Mutex<Device>>,
    status: Arc<Mutex<DeviceStatus>>,
}

impl Dvsi {
    /// The device is opened on first use (and again after a failure), so a device that is
    /// unplugged at startup does not stop the daemon.
    pub fn new(cfg: DeviceConfig) -> Dvsi {
        let n = usize::from(cfg.channels.clamp(1, 3));
        let name = cfg.name.clone();
        let status = Arc::new(Mutex::new(DeviceStatus::default()));
        Dvsi { name, dev: Arc::new(Mutex::new(Device { cfg, io: None, chans: vec![ChanState::default(); n], status: DeviceStatus::default(), published: status.clone(), retry_at: None, opener: None })), status }
    }

    /// For tests: a provider on a transport made by `opener` (called on every (re)open).
    pub fn with_transport(cfg: DeviceConfig, opener: impl FnMut() -> io::Result<Box<dyn Transport>> + Send + 'static) -> Dvsi {
        let d = Dvsi::new(cfg);
        d.dev.lock().expect("dvsi lock").opener = Some(Box::new(opener));
        d
    }

    /// Open the device now and report what it is (for `olud check`).
    pub fn probe(&self) -> Result<DeviceStatus, CodecError> {
        let mut d = self.dev.lock().expect("dvsi lock");
        if d.io.is_none() {
            let r = d.start();
            d.publish();
            r.map_err(|e| err(&self.name, e))?;
            d.retry_at = None;
        }
        Ok(d.status.clone())
    }

    /// As of the last request: never waits for a request in progress.
    pub fn status(&self) -> DeviceStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// A channel for a new encoder (`enc`) or decoder. In order: a channel at the same rate
    /// whose half is free (an encoder and a decoder share a channel without affecting each
    /// other), a free channel, a channel at the same rate, the least used. The last two share
    /// vocoder state between streams, and the last switches rates as they alternate: an AMBE-3000
    /// serves one stream each way well.
    fn claim(&self, rate: Rate, enc: bool) -> Channel {
        let mut d = self.dev.lock().expect("dvsi lock");
        let half = |c: &ChanState| if enc { c.encoders } else { c.decoders };
        let rank = |c: &ChanState| {
            let used = c.encoders + c.decoders;
            match (c.assigned == Some(rate), used == 0, half(c) == 0) {
                (true, _, true) if used > 0 => (0, used),
                (_, true, _) => (1, 0),
                (true, _, _) => (2, used),
                _ => (3, used),
            }
        };
        let ch = (0..d.chans.len()).min_by_key(|&i| rank(&d.chans[i])).unwrap_or(0);
        let c = &mut d.chans[ch];
        if c.encoders + c.decoders == 0 {
            c.assigned = Some(rate);
        }
        if enc {
            c.encoders += 1;
            c.init |= INIT_ENC;
        } else {
            c.decoders += 1;
            c.init |= INIT_DEC;
        }
        Channel { dev: self.dev.clone(), name: self.name.clone(), channel: ch as u8, rate, enc, single: d.cfg.channels <= 1 }
    }
}

struct Channel {
    dev: Arc<Mutex<Device>>,
    name: String,
    channel: u8,
    rate: Rate,
    enc: bool,
    /// An AMBE-3000: channel packets carry no channel field.
    single: bool,
}

impl Drop for Channel {
    fn drop(&mut self) {
        if let Ok(mut d) = self.dev.lock() {
            let c = &mut d.chans[usize::from(self.channel)];
            if self.enc {
                c.encoders = c.encoders.saturating_sub(1);
            } else {
                c.decoders = c.decoders.saturating_sub(1);
            }
            if c.encoders + c.decoders == 0 {
                c.assigned = None;
            }
        }
    }
}

impl Channel {
    fn encode_bits(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        let (ch, rate) = (self.channel, self.rate);
        let req = speech_packet(ch, pcm);
        let single = self.single;
        self.dev.lock().expect("dvsi lock").run(ch, rate, &req, |p| {
            parse_channel(p).filter(|(c, bits, _)| *bits == rate.bits && (single || *c == Some(ch))).map(|(_, _, d)| d)
        })
    }

    fn decode_bits(&mut self, data: &[u8]) -> Result<Vec<i16>, CodecError> {
        let (ch, rate) = (self.channel, self.rate);
        let req = channel_packet((!self.single).then_some(ch), rate.bits, data);
        let single = self.single;
        self.dev.lock().expect("dvsi lock").run(ch, rate, &req, |p| parse_speech(p).filter(|(c, s)| s.len() == 160 && (single || *c == Some(ch))).map(|(_, s)| s))
    }
}

struct Enc {
    ch: Channel,
    profile: Profile,
}

impl Encoder for Enc {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        check_len(self.profile.name(), 160, pcm.len())?;
        let b = self.ch.encode_bits(pcm)?;
        if self.profile == Profile::Ambe2Dmr {
            let p: [u8; 7] = b.try_into().map_err(|_| err(&self.ch.name, "ambe2 frame size"))?;
            return Ok(crate::ambe2::params_to_dmr(&p).to_vec());
        }
        Ok(b)
    }
}

struct Dec {
    ch: Channel,
    profile: Profile,
}

impl Decoder for Dec {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError> {
        check_len(self.profile.name(), self.profile.frame_bytes(), frame.len())?;
        if self.profile == Profile::Ambe2Dmr {
            let f: &[u8; 9] = frame.try_into().expect("length checked");
            let (p, _) = crate::ambe2::dmr_to_params(f);
            return self.ch.decode_bits(&p);
        }
        self.ch.decode_bits(frame)
    }
}

const PROFILES: [Profile; 3] = [Profile::AmbeDstar, Profile::Ambe2Dmr, Profile::Ambe2];

impl Provider for Dvsi {
    fn name(&self) -> &str {
        &self.name
    }
    fn device_status(&self) -> Option<DeviceStatus> {
        // Waits at most one request (the reply timeout) behind a frame in progress.
        Some(self.status())
    }
    fn channels(&self) -> Option<usize> {
        Some(usize::from(self.dev.lock().map(|d| d.cfg.channels).unwrap_or(1)))
    }
    fn capabilities(&self) -> Vec<Capability> {
        PROFILES.into_iter().map(|profile| Capability { profile, encode: true, decode: true }).collect()
    }
    fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, CodecError> {
        let rate = rate_for(p).ok_or(CodecError::Unavailable("encode", p.name()))?;
        Ok(Box::new(Enc { ch: self.claim(rate, true), profile: p }))
    }
    fn decoder(&self, p: Profile) -> Result<Box<dyn Decoder>, CodecError> {
        let rate = rate_for(p).ok_or(CodecError::Unavailable("decode", p.name()))?;
        Ok(Box::new(Dec { ch: self.claim(rate, false), profile: p }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packets as other DVSI software sends them, byte for byte.
    #[test]
    fn packets_match_known_bytes() {
        assert_eq!(packet(TYPE_CONTROL, &[F_PARITYMODE, 0], true), [0x61, 0x00, 0x04, 0x00, 0x3F, 0x00, 0x2F, 0x14]);
        assert_eq!(packet(TYPE_CONTROL, &[F_RESET], true), [0x61, 0x00, 0x03, 0x00, 0x33, 0x2F, 0x1F]);
        assert_eq!(packet(TYPE_CONTROL, &[F_PRODID], false), [0x61, 0x00, 0x01, 0x00, 0x30]);
        let s = speech_packet(0, &[0x0102; 160]);
        assert_eq!(&s[..9], &[0x61, 0x01, 0x43, 0x02, 0x40, 0x00, 0xA0, 0x01, 0x02]);
        assert_eq!(s.len(), 327);
        assert_eq!(&channel_packet(None, 72, &[0; 9])[..6], &[0x61, 0x00, 0x0B, 0x01, 0x01, 0x48]);
        assert_eq!(&channel_packet(None, 49, &[0; 7])[..6], &[0x61, 0x00, 0x09, 0x01, 0x01, 0x31]);
        let c = config_packet(0, &RATE_DSTAR, 0, 0);
        assert_eq!(&c[..5], &[0x61, 0x00, 33, 0x00, 0x40]);
        assert_eq!(&c[13..26], &[F_RATEP, 0x01, 0x30, 0x07, 0x63, 0x40, 0, 0, 0, 0, 0, 0, 0x48]);
        assert_eq!(&c[c.len() - 2..], &[F_INIT, 3]);
    }

    #[test]
    fn replies_parse() {
        let mut sp = vec![0x61, 0x01, 0x42, 0x02, 0x00, 0xA0];
        sp.extend((0..160i16).flat_map(|i| i.to_be_bytes()));
        let (ch, s) = parse_speech(&sp).unwrap();
        assert_eq!((ch, s.len(), s[159]), (None, 160, 159));
        let mut ch3 = vec![0x61, 0x00, 0x0C, 0x01, 0x42, 0x01, 0x48];
        ch3.extend([0xAA; 9]);
        assert_eq!(parse_channel(&ch3), Some((Some(2), 72, vec![0xAA; 9])));
        // With parity.
        let p = packet(TYPE_CHANNEL, &[0x01, 0x31, 1, 2, 3, 4, 5, 6, 0x2F], true);
        assert_eq!(parse_channel(&p), Some((None, 49, vec![1, 2, 3, 4, 5, 6, 0x2F])));
        assert!(parse_channel(&ch3[..10]).is_none());
        // Config reply from an AMBE-3003 channel and from an AMBE-3000.
        assert!(control_ok(&[0x41, 0, F_ECMODE, 0, F_DCMODE, 0, F_COMPAND, 0, F_RATEP, 0, F_CHANFMT, 0, F_SPCHFMT, 0, F_GAIN, 0, F_INIT, 0], F_INIT));
        assert!(!control_ok(&[F_RATEP, 1, F_INIT, 0], F_INIT));
    }

    /// A transport that answers like a chip, for the provider's own logic (the emulator in
    /// interop/dvsi checks the whole path with a real vocoder).
    struct Loop {
        out: std::collections::VecDeque<Vec<u8>>,
        parity: bool,
        /// Shared with the test: while set, the device does not take packets.
        dead: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Transport for Loop {
        fn send(&mut self, pkt: &[u8]) -> io::Result<()> {
            if self.dead.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let (t, f) = fields(pkt).expect("valid packet");
            let reply = match (t, f) {
                (TYPE_CONTROL, [F_RESET]) => {
                    self.parity = true;
                    packet(TYPE_CONTROL, &[F_READY], false)
                }
                (TYPE_CONTROL, [F_PARITYMODE, m]) => {
                    self.parity = *m != 0;
                    packet(TYPE_CONTROL, &[F_PARITYMODE, 0], false)
                }
                (TYPE_CONTROL, [F_PRODID]) => packet(TYPE_CONTROL, b"\x30AMBE3000R\0", self.parity),
                (TYPE_CONTROL, [F_VERSTRING]) => packet(TYPE_CONTROL, b"\x31V120.E100\0", self.parity),
                (TYPE_CONTROL, f) => {
                    let mut r = vec![];
                    for &id in [F_CHANNEL0, F_ECMODE, F_DCMODE, F_COMPAND, F_RATEP, F_CHANFMT, F_SPCHFMT, F_GAIN, F_INIT].iter() {
                        if f.contains(&id) {
                            r.extend([id, 0]);
                        }
                    }
                    packet(TYPE_CONTROL, &r, false)
                }
                (TYPE_SPEECH, _) => {
                    let (_, s) = parse_speech(pkt).unwrap();
                    let bits = if s[0] == 49 { 49 } else { 72 };
                    let n = usize::from(bits as u8).div_ceil(8);
                    let mut b = vec![F_CHAND, bits as u8];
                    b.extend(std::iter::repeat_n(s[1] as u8, n));
                    packet(TYPE_CHANNEL, &b, false)
                }
                (TYPE_CHANNEL, _) => {
                    let (_, _, d) = parse_channel(pkt).unwrap();
                    let mut b = vec![F_SPEECHD, 160];
                    for _ in 0..160 {
                        b.extend((i16::from(d[0])).to_be_bytes());
                    }
                    packet(TYPE_SPEECH, &b, false)
                }
                _ => return Ok(()),
            };
            self.out.push_back(reply);
            Ok(())
        }
        fn recv(&mut self, _timeout: Duration) -> io::Result<Vec<u8>> {
            self.out.pop_front().ok_or(io::ErrorKind::TimedOut.into())
        }
    }

    #[test]
    fn provider_sets_up_encodes_decodes_and_recovers() {
        let opens = Arc::new(Mutex::new(0));
        let o2 = opens.clone();
        let dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d2 = dead.clone();
        let mut cfg = DeviceConfig::new("dv1", Link::Server("unused".into()));
        cfg.retry = Duration::from_millis(50);
        let d = Dvsi::with_transport(cfg, move || {
            *o2.lock().unwrap() += 1;
            Ok(Box::new(Loop { out: Default::default(), parity: true, dead: d2.clone() }) as Box<dyn Transport>)
        });
        let st = d.probe().unwrap();
        assert_eq!((st.product.as_str(), st.version.as_str()), ("AMBE3000R", "V120.E100"));
        let mut e = d.encoder(Profile::Ambe2).unwrap();
        let mut pcm = vec![0i16; 160];
        pcm[0] = 49;
        pcm[1] = 7;
        assert_eq!(e.encode(&pcm).unwrap(), vec![7; 7]);
        let mut x = d.decoder(Profile::AmbeDstar).unwrap();
        assert_eq!(x.decode(&[5; 9]).unwrap(), vec![5; 160]);
        // DMR: 49 bits from the chip, FEC from OLU.
        let mut dm = d.encoder(Profile::Ambe2Dmr).unwrap();
        let f = dm.encode(&pcm).unwrap();
        assert_eq!(f, crate::ambe2::params_to_dmr(&[7; 7]).to_vec());
        assert!(d.encoder(Profile::Imbe).is_err());
        // A failure closes the link; the next frame reopens and sets the chip up again.
        dead.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(e.encode(&pcm).is_err(), "request fails: link closed");
        assert!(!d.status().open);
        let t = Instant::now();
        assert!(e.encode(&pcm).is_err(), "reopen fails");
        assert!(e.encode(&pcm).is_err(), "within the back-off: fails at once");
        assert!(t.elapsed() < Duration::from_millis(40));
        dead.store(false, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(e.encode(&pcm).unwrap(), vec![7; 7]);
        let s = d.status();
        assert_eq!((s.errors, s.open, *opens.lock().unwrap()), (3, true, 3));
    }

    #[test]
    fn channels_are_shared_out() {
        let mut cfg = DeviceConfig::new("dv3", Link::Server("unused".into()));
        cfg.channels = 3;
        let d = Dvsi::new(cfg);
        // A stream each way at one rate shares a channel; another rate gets its own.
        let e1 = d.claim(RATE_AMBE2, true);
        let d1 = d.claim(RATE_AMBE2, false);
        let e2 = d.claim(RATE_DSTAR, true);
        let d2 = d.claim(RATE_DSTAR, false);
        assert_eq!((e1.channel, d1.channel, e2.channel, d2.channel), (0, 0, 1, 1));
        // A second AMBE+2 encoder takes the free channel rather than share state.
        let e3 = d.claim(RATE_AMBE2, true);
        assert_eq!(e3.channel, 2);
        drop((e1, d1));
        assert_eq!(d.claim(RATE_DSTAR, true).channel, 0, "free again");
        // A new encoder resets only the encoder half.
        assert_eq!(d.dev.lock().unwrap().chans[2].init, INIT_ENC);
        drop((e2, d2, e3));
    }

    /// A device that stops taking data (nobody reads the other end of a pseudo-terminal, as
    /// with a stick that never raises CTS) makes the write fail in time instead of hanging.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stalled_serial_write_times_out() {
        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 64];
        // SAFETY: out-parameters owned here; the name buffer is large enough for a pty path.
        let r = unsafe { libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(r, 0, "openpty");
        // SAFETY: a NUL-terminated name written by openpty.
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
        let mut s = Serial::open(&path, 460_800, false).unwrap();
        s.write_timeout = Duration::from_millis(200);
        let big = vec![0u8; 64 * 1024];
        let t0 = Instant::now();
        let e = loop {
            if let Err(e) = s.send(&big) {
                break e;
            }
            assert!(t0.elapsed() < Duration::from_secs(5), "writes never stalled");
        };
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(t0.elapsed() < Duration::from_secs(3));
        // SAFETY: descriptors from openpty, closed once.
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
    }

    #[test]
    fn status_does_not_wait_for_a_request() {
        let d = Dvsi::new(DeviceConfig::new("test", Link::Server("127.0.0.1:9".into())));
        let held = d.dev.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let d2 = d.clone();
        std::thread::spawn(move || tx.send(d2.status()).unwrap());
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok(), "status waited for the device lock");
        drop(held);
    }
}
