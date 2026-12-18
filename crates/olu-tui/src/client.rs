//! A small blocking client for the olud management API (`/api/v1`).
//!
//! Requests carry a Bearer token (a login session or an API token), so the browser-only CSRF
//! header is not needed.

use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// An API failure: the HTTP status (0 when the request never got an answer) and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            0 => write!(f, "{}", self.message),
            s => write!(f, "{} (HTTP {s})", self.message),
        }
    }
}

impl std::error::Error for ApiError {}

pub type Result<T> = std::result::Result<T, ApiError>;

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    base: String,
    token: Option<String>,
}

impl Client {
    /// `base` is the daemon's address, e.g. `http://127.0.0.1:8080`. `ca_pem` adds trusted
    /// certificates (PEM) for an HTTPS daemon whose certificate is not publicly signed.
    pub fn new(base: &str, ca_pem: Option<&[u8]>) -> std::result::Result<Client, String> {
        let base = base.trim_end_matches('/').to_string();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(format!("the URL must start with http:// or https://: {base}"));
        }
        let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).timeout(Duration::from_secs(60)).redirects(0);
        if let Some(pem) = ca_pem {
            b = b.tls_config(Arc::new(tls_with_ca(pem)?));
        }
        Ok(Client { agent: b.build(), base, token: None })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn set_token(&mut self, token: Option<String>) {
        self.token = token;
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Logs in with a user name and password; on success the client uses the new session.
    pub fn login(&mut self, user: &str, password: &str) -> Result<Value> {
        let v = self.call("POST", "/api/v1/auth/login", Some(&json!({ "user": user, "password": password }))).map_err(|e| match e.status {
            401 => ApiError { status: 401, message: "wrong user name or password".into() },
            404 => ApiError { status: 404, message: "this olud has no users (api.users_file): run without --user".into() },
            _ => e,
        })?;
        self.token = v["token"].as_str().map(str::to_string);
        Ok(v)
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.call("GET", path, None)
    }

    /// Any method; `path` starts with `/`. Returns the JSON answer (or `null` for an empty one).
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut req = self.agent.request(method, &format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(r) => {
                let text = r.into_string().map_err(|e| ApiError { status: 0, message: e.to_string() })?;
                if text.trim().is_empty() {
                    return Ok(Value::Null);
                }
                serde_json::from_str(&text).map_err(|e| ApiError { status: 0, message: format!("bad answer from olud: {e}") })
            }
            Err(ureq::Error::Status(status, r)) => {
                let text = r.into_string().unwrap_or_default();
                let message = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| text.trim().chars().take(200).collect());
                Err(ApiError { status, message: if message.is_empty() { format!("HTTP {status}") } else { message } })
            }
            Err(ureq::Error::Transport(t)) => Err(ApiError { status: 0, message: format!("cannot reach olud at {}: {t}", self.base) }),
        }
    }
}

/// Percent-encodes a path segment (a system, bridge or user name).
pub fn seg(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn tls_with_ca(pem: &[u8]) -> std::result::Result<rustls::ClientConfig, String> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let mut roots = rustls::RootCertStore::empty();
    let mut n = 0;
    for c in CertificateDer::pem_slice_iter(pem) {
        let c = c.map_err(|e| format!("bad certificate file: {e:?}"))?;
        roots.add(c).map_err(|e| format!("bad certificate: {e}"))?;
        n += 1;
    }
    if n == 0 {
        return Err("no certificates in the --ca file".into());
    }
    // The ring provider, as olud's TLS server uses; its post-quantum note does not apply here.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_encoded() {
        assert_eq!(seg("XRF237 A/b"), "XRF237%20A%2Fb");
        assert_eq!(seg("M17-HUB"), "M17-HUB");
    }

    #[test]
    fn urls_are_checked() {
        assert!(Client::new("127.0.0.1:8080", None).is_err());
        assert_eq!(Client::new("http://h:1/", None).unwrap().base(), "http://h:1");
        assert!(Client::new("https://h", Some(b"nothing")).is_err());
    }
}
