//! EchoLink directory client: logs the station in, keeps the login fresh and the station list
//! current. All socket work runs in blocking tasks with 10 s timeouts. The password never appears
//! in logs or in `DirState`.

use olu_echolink::directory::{self, Directory, List};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

const DIR_PORT: u16 = 5200;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const LOGIN_EVERY: Duration = Duration::from_secs(360);
const DIFF_EVERY: Duration = Duration::from_secs(240);
const FULL_EVERY: Duration = Duration::from_secs(1800);
/// A caller's request for a fresh list is honoured at most this often.
const REFRESH_MIN_GAP: Duration = Duration::from_secs(60);
/// Longest wait after the login was refused again and again.
const BACKOFF_CAP: Duration = Duration::from_secs(15 * 60);
/// Wait after a failure before trying the next server (short in tests); the first wait after a
/// refused login, doubling with each further refusal.
#[cfg(not(test))]
const RETRY: Duration = Duration::from_secs(20);
#[cfg(test)]
const RETRY: Duration = Duration::from_millis(300);
/// Largest list reply accepted.
const MAX_REPLY: u64 = 32 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct DirSettings {
    pub callsign: String,
    pub password: String,
    pub location: String,
    pub email: String,
    /// Host names, each optionally `host:port` (the port defaults to 5200).
    pub servers: Vec<String>,
    pub version: String,
}

impl std::fmt::Debug for DirSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirSettings")
            .field("callsign", &self.callsign)
            .field("password", &"***")
            .field("location", &self.location)
            .field("email", &self.email)
            .field("servers", &self.servers)
            .field("version", &self.version)
            .finish()
    }
}

pub(crate) type SharedDir = Arc<RwLock<Directory>>;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct DirState {
    pub logged_in: bool,
    pub server: String,
    pub error: String,
    pub since_unix_ms: u128,
    pub entries: usize,
    pub own_node: Option<u32>,
}

/// Mask the password in text that may echo it (a server reply). Very short passwords are left
/// alone: replacing one or two characters would mangle unrelated text.
fn scrub(text: &str, password: &str) -> String {
    if password.chars().count() < 4 {
        text.to_string()
    } else {
        text.replace(password, "***")
    }
}

fn connect(server: &str) -> Result<TcpStream, String> {
    let target = if server.contains(':') { server.to_string() } else { format!("{server}:{DIR_PORT}") };
    let addrs: Vec<SocketAddr> = target.to_socket_addrs().map_err(|e| format!("cannot resolve {server}: {e}"))?.filter(SocketAddr::is_ipv4).collect();
    let mut last = format!("{server} has no IPv4 address");
    for a in addrs {
        match TcpStream::connect_timeout(&a, IO_TIMEOUT) {
            Ok(s) => {
                s.set_read_timeout(Some(IO_TIMEOUT)).and_then(|_| s.set_write_timeout(Some(IO_TIMEOUT))).map_err(|e| e.to_string())?;
                return Ok(s);
            }
            Err(e) => last = format!("cannot connect to {server}: {e}"),
        }
    }
    Err(last)
}

/// Hour and day of month (UTC) for the login line.
fn clock() -> (u8, u8) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = (secs / 86400) as i64;
    // civil-from-days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let _ = era;
    (((secs / 3600) % 24) as u8, day)
}

/// The software version sent with the login: `1.00B` for a conference (`*NAME*`), else `1.00R`.
pub(crate) fn login_version(callsign: &str) -> &'static str {
    if callsign.len() > 2 && callsign.starts_with('*') && callsign.ends_with('*') {
        "1.00B"
    } else {
        "1.00R"
    }
}

/// How a job ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Ok,
    /// The server could not be reached, or did not answer in time.
    NetError,
    /// The server answered the login with something other than OK (a wrong password).
    Refused,
    /// The login (if any) went through but the list did not.
    ListFailed,
}

fn do_login(set: &DirSettings, server: &str) -> Result<(), (Outcome, String)> {
    let net = |e: String| (Outcome::NetError, e);
    let mut s = connect(server).map_err(net)?;
    let (hh, dd) = clock();
    let line = directory::login(&set.callsign, &set.password, "ONLINE", &set.version, hh, dd, &set.location, &set.email);
    s.write_all(&line).map_err(|e| net(format!("sending the login to {server}: {e}")))?;
    let mut buf = [0u8; 1024];
    let n = s.read(&mut buf).map_err(|e| net(format!("reading the login reply from {server}: {e}")))?;
    if directory::login_ok(&buf[..n]) {
        Ok(())
    } else if n == 0 {
        Err(net(format!("{server} closed the connection without answering the login")))
    } else {
        let reply = scrub(String::from_utf8_lossy(&buf[..n]).trim(), &set.password);
        Err((Outcome::Refused, format!("{server} refused the login: {}", reply.chars().take(80).collect::<String>())))
    }
}

fn do_list(server: &str, snapshot: &str) -> Result<List, String> {
    let mut s = connect(server)?;
    s.write_all(&directory::list_request(snapshot)).map_err(|e| format!("requesting the list from {server}: {e}"))?;
    let mut raw = Vec::new();
    s.take(MAX_REPLY).read_to_end(&mut raw).map_err(|e| format!("reading the list from {server}: {e}"))?;
    directory::parse_list(&raw).map_err(|e| format!("{server}: {e}"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Job {
    /// Log in and fetch a full list (startup, and after any failure).
    Start,
    /// Periodic re-login only.
    Login,
    Diff,
    /// A full list without logging in again.
    Full,
}

/// `base` doubled for each refusal after the first, at most `BACKOFF_CAP`.
fn backoff(base: Duration, refusals: u32) -> Duration {
    let doublings = refusals.saturating_sub(1).min(16);
    base.saturating_mul(1 << doublings).min(BACKOFF_CAP)
}

/// When each periodic job is next due.
struct Sched {
    next_login: Instant,
    next_diff: Instant,
    next_full: Instant,
    logged_in: bool,
    have_list: bool,
    /// Logins refused in a row.
    refusals: u32,
    retry: Duration,
}

impl Sched {
    fn new(now: Instant) -> Self {
        Self { next_login: now, next_diff: now, next_full: now, logged_in: false, have_list: false, refusals: 0, retry: RETRY }
    }

    fn logged_in(&self) -> bool {
        self.logged_in
    }

    /// Whether a caller's request for a fresh list may be served (as a differential list).
    fn refresh_ok(&self) -> bool {
        self.logged_in && self.have_list
    }

    fn wake(&self) -> Instant {
        if !self.logged_in {
            self.next_login
        } else if !self.have_list {
            self.next_login.min(self.next_full)
        } else {
            self.next_login.min(self.next_diff).min(self.next_full)
        }
    }

    /// The job to run now, if one is due. A login always comes first.
    fn due(&self, now: Instant) -> Option<Job> {
        if !self.logged_in {
            (now >= self.next_login).then_some(Job::Start)
        } else if now >= self.next_login {
            Some(Job::Login)
        } else if now >= self.next_full {
            Some(Job::Full)
        } else if self.have_list && now >= self.next_diff {
            Some(Job::Diff)
        } else {
            None
        }
    }

    fn finished(&mut self, job: Job, outcome: Outcome, now: Instant) {
        match outcome {
            Outcome::Refused => {
                self.logged_in = false;
                self.refusals = self.refusals.saturating_add(1);
                self.next_login = now + backoff(self.retry, self.refusals);
            }
            Outcome::NetError => {
                self.logged_in = false;
                self.next_login = now + self.retry;
            }
            Outcome::Ok | Outcome::ListFailed => {
                if matches!(job, Job::Start | Job::Login) {
                    self.logged_in = true;
                    self.refusals = 0;
                    self.next_login = now + LOGIN_EVERY;
                }
                let ok = outcome == Outcome::Ok;
                match job {
                    Job::Login => {}
                    Job::Start | Job::Full if ok => {
                        self.have_list = true;
                        self.next_full = now + FULL_EVERY;
                        self.next_diff = now + DIFF_EVERY;
                    }
                    Job::Start => {
                        self.have_list = false;
                        self.next_full = now + self.retry;
                    }
                    Job::Full => self.next_full = now + self.retry,
                    Job::Diff if ok => self.next_diff = now + DIFF_EVERY,
                    Job::Diff => self.next_diff = now + self.retry,
                }
            }
        }
    }
}

pub(crate) async fn task(system: String, set: DirSettings, dir: SharedDir, mut refresh: mpsc::UnboundedReceiver<()>, state: watch::Sender<DirState>, mut stop: watch::Receiver<bool>) {
    if set.servers.is_empty() {
        publish(&system, &state, DirState { error: "no directory servers configured".into(), since_unix_ms: crate::status::now_ms(), ..DirState::default() });
        let _ = stop.changed().await;
        return;
    }
    let mut server_ix = 0usize;
    let mut sched = Sched::new(Instant::now());
    let mut last_list: Option<Instant> = None;
    loop {
        let job = match sched.due(Instant::now()) {
            Some(j) => Some(j),
            None => tokio::select! {
                _ = tokio::time::sleep_until(sched.wake()) => sched.due(Instant::now()),
                m = refresh.recv() => match m {
                    Some(()) if sched.refresh_ok() && last_list.is_none_or(|t| t.elapsed() >= REFRESH_MIN_GAP) => Some(Job::Diff),
                    Some(()) => None,
                    None => { let _ = stop.changed().await; return; }
                },
                _ = stop.changed() => return,
            },
        };
        let Some(job) = job else { continue };
        let server = set.servers[server_ix % set.servers.len()].clone();
        let result: Result<(), (Outcome, String)> = {
            let (s2, srv) = (set.clone(), server.clone());
            let snapshot = if job == Job::Diff { dir.read().map(|d| d.snapshot().to_string()).unwrap_or_default() } else { String::new() };
            let list = |srv: &str, snap: &str| do_list(srv, snap).map(Some).map_err(|e| (Outcome::ListFailed, e));
            let work = tokio::task::spawn_blocking(move || -> Result<Option<List>, (Outcome, String)> {
                match job {
                    Job::Start => do_login(&s2, &srv).and_then(|()| list(&srv, "")),
                    Job::Login => do_login(&s2, &srv).map(|()| None),
                    Job::Full => list(&srv, ""),
                    Job::Diff => list(&srv, &snapshot),
                }
            });
            let out = tokio::select! {
                r = work => r.unwrap_or_else(|e| Err((Outcome::NetError, format!("directory task failed: {e}")))),
                _ = stop.changed() => return,
            };
            out.map(|list| {
                if let Some(l) = list {
                    dir.write().expect("directory").apply(l);
                }
            })
        };
        match result {
            Ok(()) => {
                let now = Instant::now();
                if job != Job::Login {
                    last_list = Some(now);
                }
                sched.finished(job, Outcome::Ok, now);
                let (entries, own_node) = {
                    let d = dir.read().expect("directory");
                    (d.len(), d.by_callsign(&set.callsign).map(|e| e.node))
                };
                let prev = state.borrow().clone();
                let since = if prev.logged_in && prev.server == server { prev.since_unix_ms } else { crate::status::now_ms() };
                publish(&system, &state, DirState { logged_in: true, server, error: String::new(), since_unix_ms: since, entries, own_node });
            }
            Err((outcome, e)) => {
                let e = scrub(&e, &set.password);
                let (entries, own_node) = {
                    let d = dir.read().unwrap_or_else(|e| e.into_inner());
                    (d.len(), d.by_callsign(&set.callsign).map(|e| e.node))
                };
                sched.finished(job, outcome, Instant::now());
                // A list that failed leaves the login as it was; the next attempt waits its turn
                // in the schedule (`sched.wake()`), a refused login longer each time.
                let next = if sched.logged_in() {
                    let prev = state.borrow().clone();
                    let since = if prev.logged_in && prev.server == server { prev.since_unix_ms } else { crate::status::now_ms() };
                    DirState { logged_in: true, server, error: e, since_unix_ms: since, entries, own_node }
                } else {
                    DirState { logged_in: false, server, error: e, since_unix_ms: crate::status::now_ms(), entries, own_node: None }
                };
                publish(&system, &state, next);
                server_ix += 1;
            }
        }
        if *stop.borrow() {
            return;
        }
    }
}

/// Publish `next`, logging only when the login state or the error changed.
fn publish(system: &str, tx: &watch::Sender<DirState>, next: DirState) {
    let prev = tx.borrow().clone();
    if (prev.logged_in, &prev.error) != (next.logged_in, &next.error) || prev.since_unix_ms == 0 && prev == DirState::default() {
        if next.logged_in && !next.error.is_empty() {
            tracing::warn!(system = %system, server = %next.server, error = %next.error, "EchoLink directory list unavailable");
        } else if next.logged_in {
            tracing::info!(system = %system, server = %next.server, stations = next.entries, "EchoLink directory login accepted");
        } else {
            tracing::warn!(system = %system, server = %next.server, error = %next.error, "EchoLink directory unavailable");
        }
    }
    tx.send_replace(next);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const FULL: &[u8] = include_bytes!("../../olu-echolink/tests/fixtures/dir-full.txt");

    /// A fake server: `reply_login` is sent for `l...` requests, the fixture for `F...`.
    /// Each request is sent on `seen`.
    fn fake(reply_login: &'static [u8]) -> (String, std::sync::mpsc::Receiver<Vec<u8>>) {
        fake_with(reply_login, FULL)
    }

    /// As `fake`, with `reply_list` for `F...` requests.
    fn fake_with(reply_login: &'static [u8], reply_list: &'static [u8]) -> (String, std::sync::mpsc::Receiver<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { break };
                c.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut buf = [0u8; 1024];
                let n = c.read(&mut buf).unwrap_or(0);
                let req = buf[..n].to_vec();
                if req.first() == Some(&b'l') {
                    let _ = c.write_all(reply_login);
                } else if req.first() == Some(&b'F') {
                    let _ = c.write_all(reply_list);
                }
                let _ = tx.send(req);
            }
        });
        (addr, rx)
    }

    fn settings(addr: &str) -> DirSettings {
        DirSettings { callsign: "N0CALL-L".into(), password: "secretpw".into(), location: "Town ST".into(), email: "a@example.org".into(), servers: vec![addr.to_string()], version: login_version("N0CALL-L").into() }
    }

    struct Rig {
        dir: SharedDir,
        state: watch::Receiver<DirState>,
        stop: watch::Sender<bool>,
        _refresh: mpsc::UnboundedSender<()>,
    }

    fn start(set: DirSettings) -> Rig {
        let dir: SharedDir = Arc::default();
        let (rtx, rrx) = mpsc::unbounded_channel();
        let (stx, srx) = watch::channel(DirState::default());
        let (stop, stop_rx) = watch::channel(false);
        tokio::spawn(task("el".into(), set, dir.clone(), rrx, stx, stop_rx));
        Rig { dir, state: srx, stop, _refresh: rtx }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_logs_in_and_loads_list() {
        let (addr, seen) = fake(b"OK\r\n");
        let mut r = start(settings(&addr));
        let st = tokio::time::timeout(Duration::from_secs(10), r.state.wait_for(|s| s.logged_in && s.entries == 3)).await.expect("login in time").unwrap().clone();
        assert_eq!(st.own_node, Some(100001));
        assert_eq!(st.server, addr);
        assert!(st.error.is_empty());
        assert_eq!(r.dir.read().unwrap().snapshot(), "100");
        let login = seen.recv().unwrap();
        assert!(login.starts_with(b"lN0CALL-L\xAC\xACsecretpw\r"));
        assert_eq!(seen.recv().unwrap(), b"F0\r".to_vec());
        assert!(!serde_json::to_string(&st).unwrap().contains("secretpw"));
        let _ = r.stop.send(true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bad_password_reports_error_and_retries() {
        let (addr, seen) = fake(b"BAD");
        let mut r = start(settings(&addr));
        let st = tokio::time::timeout(Duration::from_secs(10), r.state.wait_for(|s| !s.error.is_empty())).await.expect("error in time").unwrap().clone();
        assert!(!st.logged_in);
        assert!(!st.error.contains("secretpw"));
        // a second login attempt follows the retry delay
        let (a, b) = (seen.recv_timeout(Duration::from_secs(5)).unwrap(), seen.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(a.starts_with(b"l") && b.starts_with(b"l"));
        assert!(!r.state.borrow().logged_in);
        let _ = r.stop.send(true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn error_text_never_holds_the_password() {
        let (addr, _seen) = fake(b"BAD secretpw");
        let mut r = start(settings(&addr));
        let st = tokio::time::timeout(Duration::from_secs(10), r.state.wait_for(|s| !s.error.is_empty())).await.expect("error in time").unwrap().clone();
        assert!(st.error.contains("BAD"), "{}", st.error);
        assert!(!st.error.contains("secretpw"), "{}", st.error);
        let _ = r.stop.send(true);
    }

    #[test]
    fn debug_hides_the_password() {
        let d = format!("{:?}", settings("127.0.0.1:1"));
        assert!(!d.contains("secretpw"), "{d}");
        assert!(d.contains("N0CALL-L"));
    }

    #[test]
    fn scrub_masks_long_passwords_only() {
        assert_eq!(scrub("bad secretpw here", "secretpw"), "bad *** here");
        assert_eq!(scrub("a bad day", "a"), "a bad day");
        assert_eq!(scrub("abc abc", "abc"), "abc abc");
        assert_eq!(scrub("text", ""), "text");
    }

    #[tokio::test(start_paused = true)]
    async fn schedule_logins_every_360_diffs_every_240_full_every_1800() {
        let t0 = Instant::now();
        let mut s = Sched::new(t0);
        let mut events: Vec<(u64, Job)> = Vec::new();
        for sec in 0..=2000u64 {
            let now = t0 + Duration::from_secs(sec);
            while let Some(j) = s.due(now) {
                events.push((sec, j));
                s.finished(j, Outcome::Ok, now);
            }
        }
        let at = |k: Job| events.iter().filter(|e| e.1 == k).map(|e| e.0).collect::<Vec<_>>();
        assert_eq!(at(Job::Start), vec![0]);
        assert_eq!(at(Job::Login), vec![360, 720, 1080, 1440, 1800]);
        let fulls = at(Job::Full);
        assert_eq!(fulls.len(), 1);
        assert!((1800..=1801).contains(&fulls[0]), "{fulls:?}");
        let mut lists: Vec<u64> = events.iter().filter(|e| e.1 != Job::Login).map(|e| e.0).collect();
        lists.sort();
        assert!(lists.windows(2).all(|w| w[1] - w[0] <= 241), "{lists:?}");
        assert!(at(Job::Diff).len() >= 6);
        // a failed login forces a fresh login and full list
        s.finished(Job::Login, Outcome::NetError, t0 + Duration::from_secs(2001));
        assert_eq!(s.due(t0 + Duration::from_secs(2021)), Some(Job::Start));
    }

    /// A schedule with the production retry delay.
    fn sched(t0: Instant) -> Sched {
        Sched { retry: Duration::from_secs(20), ..Sched::new(t0) }
    }

    #[test]
    fn backoff_doubles_from_20_s_to_15_minutes() {
        let b: Vec<u64> = (1..=9).map(|n| backoff(Duration::from_secs(20), n).as_secs()).collect();
        assert_eq!(b, vec![20, 40, 80, 160, 320, 640, 900, 900, 900]);
        assert_eq!(backoff(Duration::from_secs(20), 1000), Duration::from_secs(900));
    }

    #[tokio::test(start_paused = true)]
    async fn refused_login_backs_off_and_success_resets_it() {
        let t0 = Instant::now();
        let mut s = sched(t0);
        let mut t = t0;
        let mut tries = Vec::new();
        // Refused 8 times: tried again after 20, 40, 80, ... capped at 900 s.
        for _ in 0..8 {
            let at = s.wake();
            assert!(s.due(at - Duration::from_millis(1)).is_none() || at == t);
            assert_eq!(s.due(at), Some(Job::Start));
            tries.push((at - t).as_secs());
            t = at;
            s.finished(Job::Start, Outcome::Refused, t);
        }
        assert_eq!(tries, vec![0, 20, 40, 80, 160, 320, 640, 900]);
        assert_eq!((s.wake() - t).as_secs(), 900);
        // A refresh from a caller does not cut the wait short.
        assert!(!s.refresh_ok());
        // Accepted: the delay starts over at 20 s for the next refusal.
        t = s.wake();
        s.finished(Job::Start, Outcome::Ok, t);
        assert!(s.refresh_ok());
        t += LOGIN_EVERY;
        assert_eq!(s.due(t), Some(Job::Login));
        s.finished(Job::Login, Outcome::Refused, t);
        assert_eq!(s.due(t + Duration::from_secs(19)), None);
        assert_eq!(s.due(t + Duration::from_secs(20)), Some(Job::Start));
    }

    #[tokio::test(start_paused = true)]
    async fn network_errors_retry_every_20_s() {
        let t0 = Instant::now();
        let mut s = sched(t0);
        let mut t = t0;
        for _ in 0..10 {
            s.finished(Job::Start, Outcome::NetError, t);
            assert_eq!((s.wake() - t).as_secs(), 20);
            t = s.wake();
            assert_eq!(s.due(t), Some(Job::Start));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_list_is_retried_without_logging_in_again() {
        let t0 = Instant::now();
        let mut s = sched(t0);
        s.finished(Job::Start, Outcome::Ok, t0);
        let t = t0 + DIFF_EVERY;
        assert_eq!(s.due(t), Some(Job::Diff));
        s.finished(Job::Diff, Outcome::ListFailed, t);
        assert!(s.logged_in());
        assert_eq!(s.due(t + Duration::from_secs(19)), None);
        assert_eq!(s.due(t + Duration::from_secs(20)), Some(Job::Diff));
        // A full list that fails is retried as a full list.
        let t = t0 + FULL_EVERY - Duration::from_secs(1);
        let mut s = sched(t0);
        s.finished(Job::Start, Outcome::Ok, t0);
        s.finished(Job::Login, Outcome::Ok, t);
        let t = t0 + FULL_EVERY;
        assert_eq!(s.due(t), Some(Job::Full));
        s.finished(Job::Full, Outcome::ListFailed, t);
        assert!(s.logged_in());
        assert_eq!(s.due(t + Duration::from_secs(20)), Some(Job::Full));
        // Logged in but the first list failed: the list is fetched again, not the login.
        let mut s = sched(t0);
        s.finished(Job::Start, Outcome::ListFailed, t0);
        assert!(s.logged_in() && !s.refresh_ok());
        assert_eq!(s.due(t0 + Duration::from_secs(19)), None);
        assert_eq!(s.wake(), t0 + Duration::from_secs(20));
        assert_eq!(s.due(t0 + Duration::from_secs(20)), Some(Job::Full));
        s.finished(Job::Full, Outcome::Ok, t0 + Duration::from_secs(20));
        assert!(s.refresh_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn something_is_due_when_the_schedule_wakes() {
        let t0 = Instant::now();
        for (job, outcome) in [(Job::Start, Outcome::Ok), (Job::Start, Outcome::ListFailed), (Job::Start, Outcome::Refused), (Job::Start, Outcome::NetError)] {
            let mut s = sched(t0);
            s.finished(job, outcome, t0);
            for _ in 0..20 {
                let at = s.wake();
                let j = s.due(at).unwrap_or_else(|| panic!("nothing due at wake after {job:?} {outcome:?}"));
                s.finished(j, if j == Job::Diff { Outcome::ListFailed } else { Outcome::Ok }, at);
            }
        }
    }

    #[test]
    fn login_version_is_r_for_nodes_and_b_for_conferences() {
        assert_eq!(login_version("N0CALL-R"), "1.00R");
        assert_eq!(login_version("N0CALL-L"), "1.00R");
        assert_eq!(login_version("*ECHOTEST*"), "1.00B");
        assert_eq!(login_version("*X"), "1.00R");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_failure_keeps_the_login_and_retries_the_list() {
        let (addr, seen) = fake_with(b"OK\r\n", b"garbage");
        let mut r = start(settings(&addr));
        let st = tokio::time::timeout(Duration::from_secs(10), r.state.wait_for(|s| !s.error.is_empty())).await.expect("error in time").unwrap().clone();
        assert!(st.logged_in, "{st:?}");
        assert!(seen.recv_timeout(Duration::from_secs(5)).unwrap().starts_with(b"l"));
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), b"F0\r".to_vec());
        // Retried as a list request alone.
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), b"F0\r".to_vec());
        assert!(r.state.borrow().logged_in);
        let _ = r.stop.send(true);
    }

    #[test]
    fn clock_is_in_range() {
        let (h, d) = clock();
        assert!(h < 24 && (1..=31).contains(&d));
    }
}
