//! Registration with the AllStar network: every minute, tell it the node's password and IAX2
//! port, so it publishes where the node is (see `nodedns`) and other nodes can link to it.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;

const URL: &str = "https://register.allstarlink.org/";
const EVERY: Duration = Duration::from_secs(60);
const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (AllStar registration)");

/// A hub's registration, as of the last attempt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RegState {
    pub registered: bool,
    /// Our address as the network sees it.
    pub apparent: Option<String>,
    pub error: Option<String>,
    pub at_unix_ms: u64,
}

static STATES: Mutex<Option<HashMap<String, RegState>>> = Mutex::new(None);

pub(crate) fn state(system: &str) -> Option<RegState> {
    STATES.lock().expect("registration states").as_ref().and_then(|m| m.get(system).cloned())
}

fn set_state(system: &str, s: RegState) {
    STATES.lock().expect("registration states").get_or_insert_with(HashMap::new).insert(system.to_string(), s);
}

fn clear_state(system: &str) {
    if let Some(m) = STATES.lock().expect("registration states").as_mut() {
        m.remove(system);
    }
}

/// Worth a log line: the first result, or a different outcome (not merely a later time).
fn changed(prev: Option<&RegState>, next: &RegState) -> bool {
    prev.is_none_or(|p| (p.registered, &p.apparent, &p.error) != (next.registered, &next.apparent, &next.error))
}

/// `text` with the password masked (a server may echo what it was sent).
fn scrub(text: &str, password: &str) -> String {
    if password.is_empty() {
        text.to_string()
    } else {
        text.replace(password, "***")
    }
}

fn body(node: &str, password: &str, port: u16) -> Value {
    json!({ "port": port, "data": { "nodes": { node: { "node": node, "passwd": password, "remote": 0 } } } })
}

/// `ipaddr:port` as the network saw us, or why the registration failed.
fn parse_reply(text: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(text).map_err(|_| "the registration server sent something other than JSON".to_string())?;
    let data = v.get("data").map(Value::to_string).unwrap_or_default();
    if !data.contains("successfully registered") {
        let why = v.get("data").and_then(|d| d.get("nodes")).and_then(Value::as_object).and_then(|n| n.values().next()).and_then(Value::as_str).map(str::to_string);
        return Err(why.unwrap_or_else(|| format!("not registered: {}", data.chars().take(200).collect::<String>())));
    }
    match v.get("ipaddr").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(ip) => Ok(format!("{ip}:{}", v.get("port").and_then(Value::as_u64).unwrap_or(4569))),
        None => Err("registered, but the server did not say our address".into()),
    }
}

fn post(node: &str, password: &str, port: u16) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).user_agent(USER_AGENT).build();
    let r = agent.post(URL).set("Content-Type", "application/json").send_string(&body(node, password, port).to_string());
    let text = match r {
        Ok(r) => r.into_string().map_err(|e| format!("reading the reply: {e}"))?,
        Err(ureq::Error::Status(code, r)) => return Err(format!("HTTP {code}: {}", r.into_string().unwrap_or_default().chars().take(200).collect::<String>())),
        Err(e) => return Err(format!("cannot reach the registration server: {e}")),
    };
    parse_reply(&text)
}

/// Keep `node` registered until `stop`. The password never appears in logs or status.
pub(crate) async fn task(system: String, node: String, password: String, port: u16, mut stop: watch::Receiver<bool>) {
    loop {
        let (n, p) = (node.clone(), password.clone());
        let job = tokio::task::spawn_blocking(move || post(&n, &p, port));
        let r = tokio::select! {
            r = job => r.unwrap_or_else(|e| Err(format!("registration task failed: {e}"))),
            _ = stop.changed() => break,
        };
        let next = RegState { registered: r.is_ok(), apparent: r.as_ref().ok().cloned(), error: r.err().map(|e| scrub(&e, &password)), at_unix_ms: crate::status::now_ms() as u64 };
        if changed(state(&system).as_ref(), &next) {
            match &next.error {
                None => tracing::info!(system = %system, node = %node, seen_as = next.apparent.as_deref().unwrap_or(""), "AllStar node registered"),
                Some(e) => tracing::warn!(system = %system, node = %node, error = %e, "AllStar registration failed"),
            }
        }
        set_state(&system, next);
        if *stop.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(EVERY) => {}
            _ = stop.changed() => break,
        }
    }
    clear_state(&system);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn body_matches_the_registration_format() {
        assert_eq!(body("41001", "pw", 4569), json!({ "port": 4569, "data": { "nodes": { "41001": { "node": "41001", "passwd": "pw", "remote": 0 } } } }));
    }

    #[test]
    fn success_needs_the_phrase_and_ipaddr() {
        let ok = r#"{"ipaddr":"198.51.100.67","port":4569,"refresh":180,"data":{"nodes":{"41001":"successfully registered"}}}"#;
        assert_eq!(parse_reply(ok), Ok("198.51.100.67:4569".to_string()));
        let no_ip = r#"{"ipaddr":"","port":4569,"data":{"nodes":{"41001":"successfully registered"}}}"#;
        assert!(parse_reply(no_ip).is_err());
        assert!(parse_reply("not json").is_err());
    }

    #[test]
    fn failure_reply_is_an_error() {
        let e = parse_reply(r#"{"ipaddr":"198.51.100.67","port":4569,"data":{"nodes":{"41001":"Invalid password"}}}"#).unwrap_err();
        assert!(e.contains("Invalid password"), "{e}");
    }

    #[test]
    fn failure_logged_once_per_change() {
        let ok = RegState { registered: true, apparent: Some("1.2.3.4:4569".into()), error: None, at_unix_ms: 1 };
        let ok_later = RegState { at_unix_ms: 2, ..ok.clone() };
        let bad = RegState { registered: false, apparent: None, error: Some("no network".into()), at_unix_ms: 3 };
        let bad_later = RegState { at_unix_ms: 4, ..bad.clone() };
        assert!(changed(None, &ok));
        assert!(!changed(Some(&ok), &ok_later));
        assert!(changed(Some(&ok), &bad));
        assert!(!changed(Some(&bad), &bad_later));
        assert!(changed(Some(&bad), &ok));
    }

    #[test]
    fn state_is_kept_per_system() {
        set_state("T-A", RegState { registered: true, apparent: None, error: None, at_unix_ms: 9 });
        assert!(state("T-A").unwrap().registered);
        assert!(state("T-B").is_none());
        clear_state("T-A");
        assert!(state("T-A").is_none());
    }

    #[test]
    fn errors_never_carry_the_password() {
        assert_eq!(scrub("HTTP 400: bad passwd hunter2 for 41001", "hunter2"), "HTTP 400: bad passwd *** for 41001");
        assert_eq!(scrub("no network", ""), "no network");
    }
}

