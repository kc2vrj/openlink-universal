//! Limits that keep the HTTP API usable when it faces the internet: connections in all and per
//! address, an idle timeout on every connection (slow or silent clients), a per-address request
//! rate, a request timeout, WebSocket caps, and the client address and scheme as seen through a
//! trusted reverse proxy.

use crate::guard::{Guard, Verdict};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use olu_core::IpNet;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// Open connections in all.
pub const MAX_CONNECTIONS: usize = 1024;
/// Open connections from one address (a trusted proxy is not limited by this).
pub const MAX_CONNECTIONS_PER_ADDRESS: usize = 64;
/// A connection that sends nothing for this long is closed (the event stream pings every 30 s).
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Time to send the request headers.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time to read a request and answer it (not WebSockets).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Event streams in all and per address.
pub const MAX_EVENT_STREAMS: usize = 256;
pub const MAX_EVENT_STREAMS_PER_ADDRESS: usize = 16;

/// Counts of something held per address, with a total.
#[derive(Default)]
struct Counts {
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
}

/// A slot in `Counts`, given back on drop.
pub struct Permit {
    counts: Arc<Mutex<Counts>>,
    ip: IpAddr,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut c = self.counts.lock().expect("counts");
        c.total = c.total.saturating_sub(1);
        if let Some(n) = c.by_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                c.by_ip.remove(&self.ip);
            }
        }
    }
}

fn take(counts: &Arc<Mutex<Counts>>, ip: IpAddr, max: usize, max_per_ip: Option<usize>) -> Option<Permit> {
    let mut c = counts.lock().expect("counts");
    let mine = c.by_ip.get(&ip).copied().unwrap_or(0);
    if c.total >= max || max_per_ip.is_some_and(|m| mine >= m) {
        return None;
    }
    c.total += 1;
    *c.by_ip.entry(ip).or_insert(0) += 1;
    Some(Permit { counts: counts.clone(), ip })
}

fn trusted(proxies: &[IpNet], ip: IpAddr) -> bool {
    let ip = olu_core::net::canonical(ip);
    proxies.iter().any(|p| p.contains(ip))
}

/// Accepts connections within the limits, wrapping each in an idle timeout.
#[derive(Clone)]
pub struct LimitAcceptor<A> {
    inner: A,
    conns: Arc<Mutex<Counts>>,
    proxies: Arc<Vec<IpNet>>,
    refused: Arc<Mutex<Option<Instant>>>,
}

impl<A> LimitAcceptor<A> {
    pub fn new(inner: A, proxies: Vec<IpNet>) -> Self {
        LimitAcceptor { inner, conns: Default::default(), proxies: Arc::new(proxies), refused: Default::default() }
    }
}

impl<A, S> axum_server::accept::Accept<TcpStream, S> for LimitAcceptor<A>
where
    A: axum_server::accept::Accept<Idle<TcpStream>, S> + Clone + Send + Sync + 'static,
    A::Future: Send + 'static,
{
    type Stream = A::Stream;
    type Service = A::Service;
    type Future = Pin<Box<dyn Future<Output = io::Result<(A::Stream, A::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let permit = stream.peer_addr().ok().and_then(|a| {
            let ip = olu_core::net::canonical(a.ip());
            let per_ip = (!trusted(&self.proxies, ip)).then_some(MAX_CONNECTIONS_PER_ADDRESS);
            let p = take(&self.conns, ip, MAX_CONNECTIONS, per_ip);
            if p.is_none() {
                let mut last = self.refused.lock().expect("refused");
                if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                    *last = Some(Instant::now());
                    tracing::warn!(%ip, max = MAX_CONNECTIONS, max_per_address = MAX_CONNECTIONS_PER_ADDRESS, "API connection refused: too many open (logged once a minute)");
                }
            }
            p
        });
        match permit {
            None => Box::pin(async { Err(io::Error::other("connection limit")) }),
            Some(p) => {
                let _ = stream.set_nodelay(true);
                Box::pin(self.inner.accept(Idle::new(stream, p), service))
            }
        }
    }
}

/// A stream closed with an error once the peer has sent nothing for `IDLE_TIMEOUT` while we
/// wait to read or to write (a silent, or a slow-reading, client).
pub struct Idle<S> {
    inner: S,
    deadline: Pin<Box<tokio::time::Sleep>>,
    _permit: Permit,
}

impl<S> Idle<S> {
    fn new(inner: S, permit: Permit) -> Self {
        Idle { inner, deadline: Box::pin(tokio::time::sleep(IDLE_TIMEOUT)), _permit: permit }
    }

    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.deadline.as_mut().poll(cx).is_ready()
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "idle connection")
}

impl<S: AsyncRead + Unpin> AsyncRead for Idle<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_read(cx, buf) {
            Poll::Ready(r) => {
                me.deadline.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                Poll::Ready(r)
            }
            Poll::Pending if me.expired(cx) => Poll::Ready(Err(timed_out())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Idle<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_write(cx, buf) {
            Poll::Pending if me.expired(cx) => Poll::Ready(Err(timed_out())),
            r => r,
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_flush(cx) {
            Poll::Pending if me.expired(cx) => Poll::Ready(Err(timed_out())),
            r => r,
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_write_vectored(cx, bufs) {
            Poll::Pending if me.expired(cx) => Poll::Ready(Err(timed_out())),
            r => r,
        }
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// Request-level limits, shared by the router's middleware.
pub struct HttpGuard {
    proxies: Vec<IpNet>,
    direct_tls: bool,
    rate: Mutex<Guard>,
    rate_logged: Mutex<Option<Instant>>,
    streams: Arc<Mutex<Counts>>,
}

/// Whether the client reached us over HTTPS (directly, or at a trusted proxy).
#[derive(Clone, Copy)]
pub struct Https(pub bool);

impl HttpGuard {
    pub fn new(api: &olu_config::Api) -> HttpGuard {
        HttpGuard {
            proxies: api.proxies().unwrap_or_default(),
            direct_tls: api.tls_cert.is_some(),
            rate: Mutex::new(Guard::new(vec![], vec![], api.max_requests_per_second, Instant::now())),
            rate_logged: Mutex::new(None),
            streams: Default::default(),
        }
    }

    /// The client's address and whether it used HTTPS, believing forwarding headers only from
    /// a trusted proxy. The client is the right-most `X-Forwarded-For` entry that is not itself
    /// a trusted proxy (entries further left are whatever the client chose to send).
    pub fn resolve(&self, peer: SocketAddr, h: &HeaderMap) -> (SocketAddr, bool) {
        if !trusted(&self.proxies, peer.ip()) {
            return (peer, self.direct_tls);
        }
        let hops: Vec<IpAddr> = h.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).filter_map(|s| s.trim().parse().ok()).collect();
        let client = hops.iter().rev().find(|ip| !trusted(&self.proxies, **ip)).copied().map_or(peer, |ip| SocketAddr::new(ip, peer.port()));
        let proto = h.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next()).map(str::trim);
        (client, self.direct_tls || proto.is_some_and(|p| p.eq_ignore_ascii_case("https")))
    }

    fn rate_ok(&self, ip: IpAddr) -> bool {
        let ok = self.rate.lock().expect("rate").check(ip, Instant::now()) == Verdict::Pass;
        if !ok {
            let mut last = self.rate_logged.lock().expect("rate log");
            if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                *last = Some(Instant::now());
                tracing::warn!(%ip, "API requests rate-limited (logged once a minute)");
            }
        }
        ok
    }

    /// A slot for an event stream from `ip`, or None when there are too many.
    pub fn event_stream(&self, ip: IpAddr) -> Option<Permit> {
        take(&self.streams, ip, MAX_EVENT_STREAMS, Some(MAX_EVENT_STREAMS_PER_ADDRESS))
    }
}

/// First middleware: the real client address (put back in `ConnectInfo`, so throttling and the
/// audit log see it), the rate limit, the request timeout and the security headers.
pub async fn front(State(g): State<Arc<HttpGuard>>, mut req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let (client, https) = match peer {
        Some(p) => g.resolve(p, req.headers()),
        None => (SocketAddr::from(([0, 0, 0, 0], 0)), g.direct_tls),
    };
    if let Some(ci) = req.extensions_mut().get_mut::<ConnectInfo<SocketAddr>>() {
        ci.0 = client;
    }
    req.extensions_mut().insert(Https(https));
    req.extensions_mut().insert(g.clone());
    let r = if peer.is_some() && !g.rate_ok(olu_core::net::canonical(client.ip())) {
        let mut r = (StatusCode::TOO_MANY_REQUESTS, axum::Json(serde_json::json!({ "error": "too many requests: slow down" }))).into_response();
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        r
    } else if req.headers().contains_key(header::UPGRADE) {
        next.run(req).await
    } else {
        match tokio::time::timeout(REQUEST_TIMEOUT, next.run(req)).await {
            Ok(r) => r,
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({ "error": "request timed out" }))).into_response(),
        }
    };
    secure_headers(r, https)
}

fn secure_headers(mut r: Response, https: bool) -> Response {
    let h = r.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // The other hosts are the Weather page's: alert texts and outlines, map tiles, radar.
    h.insert("content-security-policy", HeaderValue::from_static("default-src 'self'; connect-src 'self' https://api.weather.gov; img-src 'self' data: https://tile.openstreetmap.org https://opengeo.ncep.noaa.gov; media-src 'self' blob:; style-src 'self'; script-src 'self'; frame-ancestors 'none'"));
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    h.insert("permissions-policy", HeaderValue::from_static("camera=(), microphone=(), geolocation=()"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if https {
        h.insert("strict-transport-security", HeaderValue::from_static("max-age=31536000"));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(proxies: &[&str]) -> HttpGuard {
        let api = olu_config::Api { trusted_proxies: proxies.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        HttpGuard::new(&api)
    }

    fn hdr(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn forwarded_headers_only_from_trusted_proxies() {
        let g = guard(&["10.0.0.0/8"]);
        let proxy: SocketAddr = "10.1.2.3:5000".parse().unwrap();
        let stranger: SocketAddr = "203.0.113.9:5000".parse().unwrap();
        let fwd = hdr(&[("x-forwarded-for", "198.51.100.7"), ("x-forwarded-proto", "https")]);
        assert_eq!(g.resolve(proxy, &fwd), ("198.51.100.7:5000".parse().unwrap(), true));
        // Not a proxy we trust: its headers are ignored.
        assert_eq!(g.resolve(stranger, &fwd), (stranger, false));
        // A client cannot pick its address by sending its own X-Forwarded-For: the proxy
        // appends the real one, and that is the right-most untrusted entry.
        let spoof = hdr(&[("x-forwarded-for", "1.1.1.1, 198.51.100.7, 10.9.9.9")]);
        assert_eq!(g.resolve(proxy, &spoof).0.ip(), "198.51.100.7".parse::<IpAddr>().unwrap());
        // Only proxies in the chain: the peer.
        assert_eq!(g.resolve(proxy, &hdr(&[("x-forwarded-for", "10.0.0.1")])).0, proxy);
        assert!(!g.resolve(proxy, &hdr(&[])).1);
    }

    #[test]
    fn counts_are_capped_and_given_back() {
        let c: Arc<Mutex<Counts>> = Default::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let held: Vec<Permit> = (0..3).map(|_| take(&c, ip, 10, Some(3)).unwrap()).collect();
        assert!(take(&c, ip, 10, Some(3)).is_none());
        assert!(take(&c, "192.0.2.2".parse().unwrap(), 4, Some(3)).is_some());
        drop(held);
        assert_eq!(c.lock().unwrap().total, 0);
        assert!(c.lock().unwrap().by_ip.is_empty());
    }
}
