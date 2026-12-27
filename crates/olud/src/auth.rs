//! API users, roles, sessions and tokens.
//!
//! Users and API tokens live in `api.users_file` (TOML, written with mode 0600). Passwords are
//! stored as Argon2id hashes, API tokens as SHA-256 hashes: neither can be read back. Logins
//! give a random session token, kept only in memory (a restart logs everyone out). Failed logins
//! are limited per client address.

use anyhow::{anyhow, bail, Context, Result};
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Sees status, calls, logs and codecs.
    Readonly,
    /// Also enables and disables systems, reloads the configuration, runs route tests.
    Operator,
    /// Also edits the configuration, users and tokens, and reads the audit log.
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Result<Role> {
        match s {
            "readonly" | "read-only" => Ok(Role::Readonly),
            "operator" => Ok(Role::Operator),
            "admin" => Ok(Role::Admin),
            _ => bail!("role must be admin, operator or readonly"),
        }
    }
}

/// Who is making a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Principal {
    pub name: String,
    pub role: Role,
    /// "session", "token", or "open" (no users file: read-only, unauthenticated).
    pub via: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    pub role: Role,
    /// Argon2id PHC string.
    pub hash: String,
    #[serde(default)]
    pub created_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub name: String,
    pub role: Role,
    /// Hex SHA-256 of the token.
    pub sha256: String,
    #[serde(default)]
    pub created_unix: u64,
    /// For the MCP server only: opens nothing else in the API.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsersFile {
    #[serde(default, rename = "user")]
    pub users: Vec<User>,
    #[serde(default, rename = "token")]
    pub tokens: Vec<Token>,
}

/// What the API shows about a user or token (no hashes).
#[derive(Debug, Clone, Serialize)]
pub struct Listed {
    pub name: String,
    pub role: Role,
    pub created_unix: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mcp: bool,
}

/// A logged-in session. Expiry is wall-clock time so sessions can be kept across restarts.
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    user: String,
    expires_unix: u64,
}

impl Session {
    fn live(&self) -> bool {
        self.expires_unix > now_unix()
    }
}

/// Sessions as saved next to the users file: SHA-256 of each token (never the token), user and
/// expiry, so a restart of olud does not log everyone out.
#[derive(Default, Serialize, Deserialize)]
struct SessionsFile {
    #[serde(default)]
    sessions: Vec<SavedSession>,
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    sha256: String,
    user: String,
    expires_unix: u64,
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if s.len() != 64 {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Failed logins allowed per client address in `FAIL_WINDOW`.
const FAIL_MAX: u32 = 5;
const FAIL_WINDOW: Duration = Duration::from_secs(300);
/// Failed logins to one user, from anywhere, in `USER_FAIL_WINDOW` before that user's
/// password logins pause for the rest of the window (API tokens still work).
pub const USER_FAIL_MAX: u32 = 20;
const USER_FAIL_WINDOW: Duration = Duration::from_secs(900);
/// Client addresses remembered for throttling.
const MAX_FAIL_ADDRESSES: usize = 65_536;
pub const MIN_PASSWORD: usize = 10;

pub struct Auth {
    file: Option<PathBuf>,
    data: RwLock<UsersFile>,
    sessions: Mutex<HashMap<[u8; 32], Session>>,
    setup_code: Mutex<Option<[u8; 32]>>,
    /// Session snapshots taken, and the newest one written.
    save_seq: std::sync::atomic::AtomicU64,
    saved: Mutex<u64>,
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    user_failures: Mutex<HashMap<String, (u32, Instant)>>,
    ttl: Duration,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn sha(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    format!("{prefix}{}", hex(&b))
}

pub fn hash_password(pw: &str) -> Result<String> {
    if pw.chars().count() < MIN_PASSWORD {
        bail!("password must be at least {MIN_PASSWORD} characters");
    }
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default().hash_password(pw.as_bytes(), &salt).map_err(|e| anyhow!("hashing: {e}"))?.to_string())
}

fn verify(pw: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

/// A hash to verify against when the user does not exist, so that a missing user takes as long
/// as a wrong password.
fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("not-a-real-password-0").expect("hash"))
}

pub fn load_file(path: &Path) -> Result<UsersFile> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).with_context(|| format!("reading users file {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UsersFile::default()),
        Err(e) => Err(e).with_context(|| format!("reading users file {}", path.display())),
    }
}

pub fn save_file(path: &Path, f: &UsersFile) -> Result<()> {
    let text = format!("# OpenLink Universal users and API tokens. Managed by `olud user` and the API.\n{}", toml::to_string_pretty(f)?);
    crate::control::write_atomic(path, text.as_bytes(), true)
}

impl Auth {
    /// No users file: the API is open and read-only.
    pub fn open() -> Auth {
        Auth::with(None, UsersFile::default(), 12)
    }

    pub fn load(path: &Path, session_hours: u32) -> Result<Auth> {
        let a = Auth::with(Some(path.to_path_buf()), load_file(path)?, session_hours);
        a.load_sessions();
        Ok(a)
    }

    /// Where sessions are kept: `users.toml` -> `users.sessions.json`.
    fn sessions_path(&self) -> Option<PathBuf> {
        self.file.as_ref().map(|p| p.with_extension("sessions.json"))
    }

    /// Sessions saved by an earlier run: live ones of users that still exist.
    fn load_sessions(&self) {
        let Some(path) = self.sessions_path() else { return };
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let Ok(f) = serde_json::from_str::<SessionsFile>(&text) else {
            tracing::warn!(file = %path.display(), "sessions file unreadable; starting without saved sessions");
            return;
        };
        let users: Vec<String> = self.data.read().expect("users").users.iter().map(|u| u.name.clone()).collect();
        let mut s = self.sessions.lock().expect("sessions");
        for x in f.sessions {
            let Some(h) = unhex(&x.sha256) else { continue };
            let v = Session { user: x.user, expires_unix: x.expires_unix };
            if v.live() && users.contains(&v.user) {
                s.insert(h, v);
            }
        }
    }

    /// Save the sessions. The snapshot is taken under the lock, which is released before the
    /// (fsynced) write, so other requests never wait on the disk; a numbered snapshot never
    /// overwrites a newer one.
    fn save_sessions(&self, s: std::sync::MutexGuard<'_, HashMap<[u8; 32], Session>>) {
        let Some(path) = self.sessions_path() else { return };
        let f = SessionsFile { sessions: s.iter().filter(|(_, v)| v.live()).map(|(h, v)| SavedSession { sha256: hex(h), user: v.user.clone(), expires_unix: v.expires_unix }).collect() };
        let seq = self.save_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        drop(s);
        let text = serde_json::to_string_pretty(&f).unwrap_or_default();
        let mut written = self.saved.lock().unwrap_or_else(|p| p.into_inner());
        if seq < *written {
            return;
        }
        *written = seq;
        if let Err(e) = crate::control::blocking_io(|| crate::control::write_atomic(&path, text.as_bytes(), true)) {
            tracing::warn!(file = %path.display(), error = %e, "saving sessions failed");
        }
    }

    fn with(file: Option<PathBuf>, data: UsersFile, session_hours: u32) -> Auth {
        Auth { file, data: RwLock::new(data), sessions: Mutex::new(HashMap::new()), setup_code: Mutex::new(None), save_seq: std::sync::atomic::AtomicU64::new(0), saved: Mutex::new(0), failures: Mutex::new(HashMap::new()), user_failures: Mutex::new(HashMap::new()), ttl: Duration::from_secs(u64::from(session_hours) * 3600) }
    }

    /// Whether users are configured (otherwise everything is read-only and open).
    pub fn enabled(&self) -> bool {
        self.file.is_some()
    }

    pub fn has_users(&self) -> bool {
        !self.data.read().expect("users").users.is_empty()
    }

    /// Enable web setup for an empty, configured users file. The cleartext code
    /// is returned once for the service log and kept out of the API log buffer.
    pub(crate) fn prepare_setup(&self) -> Option<String> {
        let mut setup = self.setup_code.lock().expect("setup");
        if !self.enabled() || setup.is_some() || self.has_users() {
            return None;
        }
        let code = random_token("olu_setup_");
        *setup = Some(sha(&code));
        Some(code)
    }

    pub(crate) fn setup_available(&self) -> bool {
        self.setup_code.try_lock().is_ok_and(|code| code.is_some()) && !self.has_users()
    }

    /// Serialize setup requests through the password hash and durable user write.
    /// A failed write leaves the code usable for a retry.
    pub(crate) fn create_first_admin(&self, code: &str, name: &str, password: &str) -> Result<Option<String>> {
        let mut setup = self.setup_code.lock().expect("setup");
        if !setup.as_ref().is_some_and(|expected| bool::from(expected.ct_eq(&sha(code)))) || self.has_users() {
            return Ok(None);
        }
        Self::valid_name(name)?;
        let hash = hash_password(password)?;
        self.change(|d| {
            if !d.users.is_empty() {
                bail!("users already exist");
            }
            d.users.push(User { name: name.into(), role: Role::Admin, hash, created_unix: now_unix() });
            Ok(())
        })?;
        *setup = None;
        drop(setup);
        Ok(Some(self.new_session(name)))
    }

    pub fn session_ttl(&self) -> Duration {
        self.ttl
    }

    /// Check a password. Blocking (Argon2 takes tens of milliseconds): call from a blocking task.
    pub fn login(&self, name: &str, password: &str, ip: IpAddr) -> Result<(String, Principal), LoginError> {
        let user = self.verify_login(name, password, ip)?;
        let data = self.data.read().expect("users");
        let current = data.users.iter().find(|u| u.name == name && u.hash == user.hash)
            .ok_or(LoginError::Bad)?;
        let token = self.new_session(name);
        Ok((token, Principal { name: current.name.clone(), role: current.role, via: "session" }))
    }

    fn verify_login(&self, name: &str, password: &str, ip: IpAddr) -> Result<User, LoginError> {
        {
            let mut f = self.failures.lock().expect("failures");
            f.retain(|_, (_, t)| t.elapsed() < FAIL_WINDOW);
            if f.get(&ip).is_some_and(|(n, _)| *n >= FAIL_MAX) {
                return Err(LoginError::Throttled);
            }
            let mut u = self.user_failures.lock().expect("user failures");
            u.retain(|_, (_, t)| t.elapsed() < USER_FAIL_WINDOW);
            if u.get(name).is_some_and(|(n, _)| *n >= USER_FAIL_MAX) {
                return Err(LoginError::UserLocked);
            }
        }
        let user = self.data.read().expect("users").users.iter().find(|u| u.name == name).cloned();
        let ok = match &user {
            Some(u) => verify(password, &u.hash),
            None => {
                verify(password, dummy_hash());
                false
            }
        };
        let known = user.is_some();
        let Some(user) = user.filter(|_| ok) else {
            let mut f = self.failures.lock().expect("failures");
            if f.len() < MAX_FAIL_ADDRESSES || f.contains_key(&ip) {
                f.entry(ip).or_insert((0, Instant::now())).0 += 1;
            }
            if known {
                // Only real users are counted, so made-up names cannot fill the table.
                let n = {
                    let mut u = self.user_failures.lock().expect("user failures");
                    let e = u.entry(name.to_string()).or_insert((0, Instant::now()));
                    e.0 += 1;
                    e.0
                };
                if n == USER_FAIL_MAX {
                    tracing::warn!(user = name, "password logins for this user paused: too many failures");
                }
            }
            return Err(LoginError::Bad);
        };
        self.failures.lock().expect("failures").remove(&ip);
        Ok(user)
    }

    fn new_session(&self, name: &str) -> String {
        let token = random_token("ols_");
        let mut s = self.sessions.lock().expect("sessions");
        s.retain(|_, v| v.live());
        s.insert(sha(&token), Session { user: name.into(), expires_unix: now_unix() + self.ttl.as_secs() });
        self.save_sessions(s);
        token
    }

    pub fn logout(&self, token: &str) {
        let mut s = self.sessions.lock().expect("sessions");
        if s.remove(&sha(token)).is_some() {
            self.save_sessions(s);
        }
    }

    /// Who a session or API token belongs to. A session's role is the user's current one, so a
    /// demoted or deleted user loses access at once. A session in use is renewed once less than
    /// half its time is left, so it ends `session_hours` after the last use, not after login.
    pub fn principal(&self, token: &str) -> Option<Principal> {
        self.lookup_principal(token, true)
    }

    pub(crate) fn active_principal(&self, token: &str) -> Option<Principal> {
        self.lookup_principal(token, false)
    }

    fn lookup_principal(&self, token: &str, renew: bool) -> Option<Principal> {
        let h = sha(token);
        let user = {
            let mut s = self.sessions.lock().expect("sessions");
            let now = now_unix();
            let ttl = self.ttl.as_secs();
            let mut renewed = false;
            let user = s.get_mut(&h).filter(|v| v.live()).map(|v| {
                if renew && v.expires_unix.saturating_sub(now) < ttl / 2 {
                    v.expires_unix = now + ttl;
                    renewed = true;
                }
                v.user.clone()
            });
            if renewed {
                self.save_sessions(s);
            }
            user
        };
        let d = self.data.read().expect("users");
        if let Some(name) = user {
            return d.users.iter().find(|u| u.name == name).map(|u| Principal { name: u.name.clone(), role: u.role, via: "session" });
        }
        let hx = hex(&h);
        d.tokens.iter().find(|t| t.sha256 == hx && !t.mcp).map(|t| Principal { name: format!("token:{}", t.name), role: t.role, via: "token" })
    }

    /// The name of the MCP token this is.
    pub fn mcp_token(&self, token: &str) -> Option<String> {
        let hx = hex(&sha(token));
        self.data.read().expect("users").tokens.iter().find(|t| t.mcp && t.sha256 == hx).map(|t| t.name.clone())
    }

    pub fn users(&self) -> Vec<Listed> {
        self.data.read().expect("users").users.iter().map(|u| Listed { name: u.name.clone(), role: u.role, created_unix: u.created_unix, mcp: false }).collect()
    }

    pub fn tokens(&self) -> Vec<Listed> {
        self.data.read().expect("users").tokens.iter().map(|t| Listed { name: t.name.clone(), role: t.role, created_unix: t.created_unix, mcp: t.mcp }).collect()
    }

    fn change(&self, f: impl FnOnce(&mut UsersFile) -> Result<()>) -> Result<()> {
        let path = self.file.as_ref().ok_or_else(|| anyhow!("no users file configured (api.users_file)"))?;
        let mut d = self.data.write().expect("users");
        let mut next = d.clone();
        f(&mut next)?;
        save_file(path, &next)?;
        *d = next;
        Ok(())
    }

    fn valid_name(name: &str) -> Result<()> {
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) {
            bail!("names are 1-64 letters, digits, - _ . or @");
        }
        Ok(())
    }

    /// Blocking (hashes the password).
    pub fn add_user(&self, name: &str, role: Role, password: &str) -> Result<()> {
        Self::valid_name(name)?;
        let hash = hash_password(password)?;
        self.change(|d| {
            if d.users.iter().any(|u| u.name == name) {
                bail!("user {name} exists");
            }
            d.users.push(User { name: name.into(), role, hash, created_unix: now_unix() });
            Ok(())
        })
    }

    pub(crate) fn change_password(&self, name: &str, old: &str, new: &str, ip: IpAddr) -> Result<()> {
        let verified = self.verify_login(name, old, ip).map_err(|_| anyhow!("the current password is wrong"))?;
        let hash = hash_password(new)?;
        self.change(|d| {
            let user = d.users.iter_mut().find(|u| u.name == name && u.hash == verified.hash)
                .ok_or_else(|| anyhow!("the current password has changed"))?;
            user.hash = hash;
            Ok(())
        })?;
        self.revoke_sessions(name);
        Ok(())
    }

    fn revoke_sessions(&self, name: &str) {
        let mut sessions = self.sessions.lock().expect("sessions");
        sessions.retain(|_, session| session.user != name);
        self.save_sessions(sessions);
    }

    /// Blocking when a password is given.
    pub fn update_user(&self, name: &str, role: Option<Role>, password: Option<&str>) -> Result<()> {
        let hash = password.map(hash_password).transpose()?;
        self.change(|d| {
            let admins = d.users.iter().filter(|u| u.role == Role::Admin).count();
            let u = d.users.iter_mut().find(|u| u.name == name).ok_or_else(|| anyhow!("no user {name}"))?;
            if let Some(r) = role {
                if u.role == Role::Admin && r != Role::Admin && admins == 1 {
                    bail!("{name} is the last admin");
                }
                u.role = r;
            }
            if let Some(h) = hash {
                u.hash = h;
            }
            Ok(())
        })?;
        if password.is_some() {
            // A new password ends the user's other sessions.
            self.revoke_sessions(name);
        }
        Ok(())
    }

    pub fn delete_user(&self, name: &str) -> Result<()> {
        self.change(|d| {
            let u = d.users.iter().find(|u| u.name == name).ok_or_else(|| anyhow!("no user {name}"))?;
            if u.role == Role::Admin && d.users.iter().filter(|u| u.role == Role::Admin).count() == 1 {
                bail!("{name} is the last admin");
            }
            d.users.retain(|u| u.name != name);
            Ok(())
        })?;
        self.revoke_sessions(name);
        Ok(())
    }

    /// A new API token; the token itself is returned once and not stored.
    pub fn add_token(&self, name: &str, role: Role) -> Result<String> {
        self.new_token(name, role, false)
    }

    /// A token for the MCP server only.
    pub fn add_mcp_token(&self, name: &str) -> Result<String> {
        self.new_token(name, Role::Readonly, true)
    }

    fn new_token(&self, name: &str, role: Role, mcp: bool) -> Result<String> {
        Self::valid_name(name)?;
        let token = random_token("olt_");
        let h = hex(&sha(&token));
        self.change(|d| {
            if d.tokens.iter().any(|t| t.name == name) {
                bail!("token {name} exists");
            }
            d.tokens.push(Token { name: name.into(), role, sha256: h, created_unix: now_unix(), mcp });
            Ok(())
        })?;
        Ok(token)
    }

    pub fn delete_token(&self, name: &str) -> Result<()> {
        self.change(|d| {
            let before = d.tokens.len();
            d.tokens.retain(|t| t.name != name);
            if d.tokens.len() == before {
                bail!("no token {name}");
            }
            Ok(())
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    Bad,
    /// Too many failures from this address.
    Throttled,
    /// Too many failures for this user, from anywhere.
    UserLocked,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("olu-auth-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("users.toml")
    }

    #[test]
    fn first_admin_consumes_the_setup_code_once() {
        assert!(Auth::open().prepare_setup().is_none());
        let p = tmp("first-admin");
        let a = Auth::load(&p, 2).unwrap();
        let code = a.prepare_setup().unwrap();
        assert!(a.setup_available());
        assert!(a.create_first_admin("incorrect", "first", "a valid password").unwrap().is_none());
        assert!(a.create_first_admin(&code, "first", "short").is_err());
        assert!(!p.exists());

        let sessions = std::thread::scope(|s| {
            let first = s.spawn(|| a.create_first_admin(&code, "first", "a valid password").unwrap());
            let second = s.spawn(|| a.create_first_admin(&code, "second", "a valid password").unwrap());
            [first.join().unwrap(), second.join().unwrap()]
        });
        let tokens: Vec<_> = sessions.into_iter().flatten().collect();
        assert_eq!(tokens.len(), 1);
        assert!(!a.setup_available());
        let loaded = Auth::load(&p, 2).unwrap();
        assert_eq!(loaded.users().len(), 1);
        assert_eq!(loaded.principal(&tokens[0]).unwrap().role, Role::Admin);
        assert!(loaded.prepare_setup().is_none());
        assert!(!std::fs::read_to_string(&p).unwrap().contains(&code));
    }

    #[test]
    fn sessions_survive_a_restart() {
        let p = tmp("persist");
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let a = Auth::load(&p, 2).unwrap();
        a.add_user("root", Role::Admin, "correct horse battery").unwrap();
        a.add_user("op", Role::Operator, "operator password").unwrap();
        let (t1, _) = a.login("root", "correct horse battery", ip).unwrap();
        let (t2, _) = a.login("op", "operator password", ip).unwrap();
        let (t3, _) = a.login("root", "correct horse battery", ip).unwrap();
        a.logout(&t3);
        // Saved private, as hashes only.
        let sp = p.with_extension("sessions.json");
        let text = std::fs::read_to_string(&sp).unwrap();
        assert!(!text.contains(&t1) && text.contains(&hex(&sha(&t1))) && !text.contains(&hex(&sha(&t3))));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&sp).unwrap().permissions().mode() & 0o777, 0o600);
        }
        drop(a);
        // A new process: logged-in users stay logged in; logged-out stays out.
        let b = Auth::load(&p, 2).unwrap();
        assert_eq!(b.principal(&t1).map(|p| p.role), Some(Role::Admin));
        assert!(b.principal(&t2).is_some());
        assert!(b.principal(&t3).is_none());
        // A deleted user's sessions are not brought back.
        b.delete_user("op").unwrap();
        drop(b);
        let c = Auth::load(&p, 2).unwrap();
        assert!(c.principal(&t2).is_none() && c.principal(&t1).is_some());
        // An expired session is dropped; one in use is renewed.
        {
            let mut s = c.sessions.lock().unwrap();
            s.get_mut(&sha(&t1)).unwrap().expires_unix = now_unix() + 60;
        }
        assert!(c.principal(&t1).is_some());
        assert!(c.sessions.lock().unwrap()[&sha(&t1)].expires_unix > now_unix() + 3600, "renewed");
        {
            let mut s = c.sessions.lock().unwrap();
            s.get_mut(&sha(&t1)).unwrap().expires_unix = now_unix() - 1;
        }
        assert!(c.principal(&t1).is_none());
    }

    #[test]
    fn users_sessions_tokens_and_throttling() {
        let p = tmp("a");
        let a = Auth::load(&p, 1).unwrap();
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(a.add_user("op", Role::Operator, "short").is_err());
        a.add_user("root", Role::Admin, "correct horse battery").unwrap();
        a.add_user("op", Role::Operator, "operator password").unwrap();
        assert!(a.add_user("op", Role::Admin, "operator password").is_err());

        // Stored hashed, file private.
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("$argon2id$") && !text.contains("correct horse"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let (tok, who) = a.login("op", "operator password", ip).unwrap();
        assert_eq!(who.role, Role::Operator);
        assert_eq!(a.principal(&tok).unwrap().name, "op");
        assert_eq!(a.login("op", "wrong password!", ip).unwrap_err(), LoginError::Bad);
        assert_eq!(a.login("nobody", "wrong password!", ip).unwrap_err(), LoginError::Bad);

        // Demotion applies to live sessions; a new password ends them.
        a.update_user("op", Some(Role::Readonly), None).unwrap();
        assert_eq!(a.principal(&tok).unwrap().role, Role::Readonly);
        a.update_user("op", None, Some("another password")).unwrap();
        assert!(a.principal(&tok).is_none());

        // The last admin stays.
        assert!(a.delete_user("root").is_err());
        assert!(a.update_user("root", Some(Role::Operator), None).is_err());

        // Tokens: shown once, stored hashed, revocable.
        let t = a.add_token("prometheus", Role::Readonly).unwrap();
        assert!(!std::fs::read_to_string(&p).unwrap().contains(&t));
        assert_eq!(a.principal(&t).unwrap().name, "token:prometheus");
        a.delete_token("prometheus").unwrap();
        assert!(a.principal(&t).is_none());

        // Reloaded from disk.
        let b = Auth::load(&p, 1).unwrap();
        assert_eq!(b.users().len(), 2);
        assert!(b.login("root", "correct horse battery", ip).is_ok());

        // Throttling per address, even for a right password once over the limit.
        let bad: IpAddr = "192.0.2.7".parse().unwrap();
        for _ in 0..FAIL_MAX {
            assert_eq!(b.login("root", "nope nope nope", bad).unwrap_err(), LoginError::Bad);
        }
        assert_eq!(b.login("root", "correct horse battery", bad).unwrap_err(), LoginError::Throttled);
        assert!(b.login("root", "correct horse battery", ip).is_ok());

        // Guessing one user's password from many addresses pauses that user's logins (the
        // FAIL_MAX failures above count too).
        for i in 0..USER_FAIL_MAX - FAIL_MAX {
            let from = IpAddr::from([198, 51, 100, i as u8]);
            assert_eq!(b.login("root", "nope nope nope", from).unwrap_err(), LoginError::Bad);
        }
        assert_eq!(b.login("root", "correct horse battery", ip).unwrap_err(), LoginError::UserLocked);
        // Other users are not affected; unknown names are not tracked.
        for i in 0..USER_FAIL_MAX {
            let from = IpAddr::from([198, 51, 101, i as u8]);
            assert_eq!(b.login("ghost", "nope nope nope", from).unwrap_err(), LoginError::Bad);
        }
        assert_eq!(b.user_failures.lock().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod concurrent_save_tests {
    use super::*;

    /// Many threads logging in and out at once: the saved file ends up with exactly the live
    /// sessions (no older snapshot written over a newer one).
    #[test]
    fn concurrent_saves_keep_the_newest_state() {
        let dir = std::env::temp_dir().join(format!("olu-auth-conc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("users.toml");
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(dir.join("users.sessions.json"));
        let a = std::sync::Arc::new(Auth::load(&file, 12).unwrap());
        a.add_user("u", Role::Admin, "a long enough password").unwrap();
        let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let kept: Vec<String> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|i| {
                    let a = a.clone();
                    sc.spawn(move || {
                        let (t1, _) = a.login("u", "a long enough password", ip).unwrap();
                        let (t2, _) = a.login("u", "a long enough password", ip).unwrap();
                        a.logout(&t1);
                        (i, t2)
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap().1).collect()
        });
        drop(a);
        let b = Auth::load(&file, 12).unwrap();
        for t in &kept {
            assert!(b.principal(t).is_some(), "a live session survives the reload");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
