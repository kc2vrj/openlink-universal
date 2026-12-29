//! The management API end to end over HTTP on loopback: roles, CSRF, applying configuration
//! (with backups, comments kept, and rollback when the new one fails to start), users, tokens,
//! metrics, audit, route tests and the event stream.

use futures_util::StreamExt;
use olud::auth::{Auth, Role};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Resp {
    status: u16,
    headers: String,
    body: Value,
}

async fn http(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> Resp {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n", b.len());
    if !b.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&b);
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, rest) = text.split_once("\r\n\r\n").expect("HTTP response");
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    // Chunked bodies: join the chunks.
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut out = String::new();
        let mut r = rest;
        while let Some((len, more)) = r.split_once("\r\n") {
            let n = usize::from_str_radix(len.trim(), 16).unwrap_or(0);
            if n == 0 {
                break;
            }
            out.push_str(&more[..n]);
            r = &more[n + 2..];
        }
        out
    } else {
        rest.to_string()
    };
    let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
    Resp { status, headers: head.to_string(), body }
}

/// The one file kept for a secret typed on a page.
fn secret_file(dir: &std::path::Path, start: &str, end: &str) -> std::path::PathBuf {
    let v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_str().is_some_and(|n| n.starts_with(start) && n.ends_with(end))).collect();
    assert_eq!(v.len(), 1, "{v:?}");
    v[0].clone()
}

fn bearer(t: &str) -> String {
    format!("Bearer {t}")
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("olu-api-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn config(dir: &std::path::Path, api_port: u16) -> String {
    format!(
        r#"version = 1
# Kept: comments survive edits made through the API.
[api]
listen = "127.0.0.1:{api_port}"
users_file = "{users}"
audit_file = "{audit}"
backups = 4

[[system]]
name = "REF"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "ABC"

[[system]]
name = "REF2"  # the second reflector
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-TWO"
modules = "ABC"

[[m17_bridge]]
name = "LINK"
members = ["REF:A", "REF2:B"]
"#,
        users = dir.join("users.toml").display(),
        audit = dir.join("audit.log").display()
    )
}

async fn login(api: SocketAddr, user: &str, pw: &str) -> (String, String) {
    let r = http(api, "POST", "/api/v1/auth/login", &[], Some(json!({ "user": user, "password": pw }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let cookie = r.headers.lines().find(|l| l.to_ascii_lowercase().starts_with("set-cookie:")).unwrap().split_once(':').unwrap().1.trim().split(';').next().unwrap().to_string();
    (r.body["token"].as_str().unwrap().to_string(), cookie)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_api_is_read_only() {
    let h = olud::start(olu_config::Config::from_toml("version = 1\n[api]\nlisten = \"127.0.0.1:0\"\n[[system]]\nname = \"Y\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"Y\"\npoll_name = \"Y\"\n").unwrap()).await.unwrap();
    let api = h.api_addr.unwrap();
    assert_eq!(http(api, "GET", "/api/v1/systems", &[], None).await.status, 200);
    assert_eq!(http(api, "GET", "/metrics", &[], None).await.status, 200);
    let r = http(api, "PUT", "/api/v1/systems/Y/enabled", &[], Some(json!({ "enabled": false }))).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(http(api, "POST", "/api/v1/auth/login", &[], Some(json!({ "user": "a", "password": "b" }))).await.status, 404);
    assert_eq!(http(api, "GET", "/api/v1/config", &[], None).await.status, 403);
    // The UI and security headers.
    let r = http(api, "GET", "/", &[], None).await;
    assert_eq!(r.status, 200);
    let headers = r.headers.to_ascii_lowercase();
    let csp = headers.lines().find_map(|l| l.strip_prefix("content-security-policy:")).expect("a content security policy");
    // The Weather page's map and alert texts, and nothing else from elsewhere.
    assert!(csp.contains("connect-src 'self' https://api.weather.gov;"), "{csp}");
    assert!(csp.contains("img-src 'self' data: https://tile.openstreetmap.org https://opengeo.ncep.noaa.gov;"), "{csp}");
    assert!(csp.contains("script-src 'self';"), "{csp}");
    assert_eq!(csp.matches("https://").count(), 3, "{csp}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roles_config_users_tokens_audit_events() {
    let dir = tmpdir("full");
    let path = dir.join("olu.toml");
    // A free port for the API (the configuration names it, so it survives a reload unchanged).
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    std::fs::write(&path, config(&dir, api_port)).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);

    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();

    // Nobody: refused. Wrong password: refused.
    assert_eq!(http(api, "GET", "/api/v1/systems", &[], None).await.status, 401);
    assert_eq!(http(api, "POST", "/api/v1/auth/login", &[], Some(json!({ "user": "op", "password": "nope nope nope" }))).await.status, 401);
    assert_eq!(http(api, "GET", "/api/v1/health", &[], None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/public", &[], None).await.status, 404);
    // Ready: every enabled system is up. Names only for those who may see them.
    let r = http(api, "GET", "/api/v1/ready", &[], None).await;
    assert_eq!((r.status, &r.body["ready"], r.body.get("down")), (200, &json!(true), None), "{}", r.body);
    assert_eq!(r.body["up"], r.body["enabled"]);

    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let (op, op_cookie) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;

    // Readonly sees, cannot change.
    let r = http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&viewer))], None).await;
    assert!(r.body["REF2"].is_object());
    assert_eq!(http(api, "PUT", "/api/v1/systems/REF2/enabled", &[("Authorization", &bearer(&viewer))], Some(json!({ "enabled": false }))).await.status, 403);
    assert_eq!(http(api, "GET", "/api/v1/config", &[("Authorization", &bearer(&op))], None).await.status, 403);

    // Route test: REF:A reaches REF2:B.
    let r = http(api, "POST", "/api/v1/routes/test", &[("Authorization", &bearer(&viewer))], Some(json!({ "system": "REF", "room": "A" }))).await;
    assert_eq!(r.body["destinations"][0]["system"], "REF2", "{}", r.body);
    assert_eq!(r.body["destinations"][0]["target"], "B");

    // The event stream, as the operator.
    let events = |query: String, token: Option<&str>| {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut r = format!("ws://{api}/api/v1/events{query}").into_client_request().unwrap();
        if let Some(t) = token {
            r.headers_mut().insert("Authorization", bearer(t).parse().unwrap());
        }
        tokio_tungstenite::connect_async(r)
    };
    // A token in the address is refused, also a valid one, and also beside a good header.
    for t in [None, Some(op.as_str())] {
        match events(format!("?token={op}"), t).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => assert_eq!(r.status(), 400),
            r => panic!("{:?}", r.map(|_| ())),
        }
    }
    let (mut ws, _) = events(String::new(), Some(&op)).await.unwrap();
    let hello: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(hello["kind"], "hello");
    assert_eq!(hello["data"]["role"], "operator");

    // Operator, by cookie: needs the CSRF header.
    let r = http(api, "PUT", "/api/v1/systems/REF2/enabled", &[("Cookie", &op_cookie)], Some(json!({ "enabled": false }))).await;
    assert_eq!(r.status, 403);
    assert!(r.body["error"].as_str().unwrap().contains("CSRF"));
    let r = http(api, "PUT", "/api/v1/systems/REF2/enabled", &[("Cookie", &op_cookie), ("X-OLU-CSRF", "1")], Some(json!({ "enabled": false }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["applied"], true);
    assert!(r.body["changes"].as_array().unwrap().iter().any(|c| c == "system REF2 changed"), "{}", r.body);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("enabled = false") && text.contains("# Kept: comments survive") && text.contains("# the second reflector"), "{text}");
    let r = http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&op))], None).await;
    assert!(r.body.get("REF2").is_none() && r.body["REF"].is_object(), "{}", r.body);
    // ...and a warning: the bridge's member is disabled.
    let r = http(api, "GET", "/api/v1/warnings", &[("Authorization", &bearer(&op))], None).await;
    assert!(r.body.as_array().unwrap().iter().any(|w| w["kind"] == "member" && w["message"].as_str().unwrap().contains("REF2:B")), "{}", r.body);
    // The config event reached the stream.
    let mut saw_config = false;
    for _ in 0..50 {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
        let v: Value = serde_json::from_str(m.to_text().unwrap()).unwrap();
        if v["kind"] == "config" {
            saw_config = true;
            break;
        }
    }
    assert!(saw_config);

    // Admin: check a bad configuration (nothing changes).
    let r = http(api, "POST", "/api/v1/config/check", &[("Authorization", &bearer(&root))], Some(json!({ "text": "version = 1\n[[system]]\nname = \"X\"\n" }))).await;
    assert_eq!(r.status, 422);

    // A configuration that cannot start (a port in use): refused, the previous one restored.
    let busy = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    let before = std::fs::read_to_string(&path).unwrap();
    let bad = before.replacen("listen = \"127.0.0.1:0\"", &format!("listen = \"127.0.0.1:{busy_port}\""), 1);
    let r = http(api, "PUT", "/api/v1/config", &[("Authorization", &bearer(&root))], Some(json!({ "text": bad }))).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body["error"].as_str().unwrap().contains("previous configuration restored"), "{}", r.body);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let r = http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&root))], None).await;
    assert!(r.body["REF"].is_object(), "the previous engine runs again: {}", r.body);
    drop(busy);

    // A change to [api]: saved, needs a restart.
    let moved = before.replace(&format!("127.0.0.1:{api_port}"), "127.0.0.1:1");
    let r = http(api, "POST", "/api/v1/config/check", &[("Authorization", &bearer(&root))], Some(json!({ "text": moved }))).await;
    assert_eq!(r.body["restart_required"], json!(["api.listen"]), "{}", r.body);

    // Add a bridge through config/items: a second path between the same members is a loop.
    let r = http(api, "PUT", "/api/v1/config/items/m17_bridge/AGAIN", &[("Authorization", &bearer(&root))], Some(json!({ "members": ["REF:A", "REF2:B"] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/warnings", &[("Authorization", &bearer(&root))], None).await;
    assert!(r.body.as_array().unwrap().iter().any(|w| w["kind"] == "loop"), "{}", r.body);
    let r = http(api, "GET", "/api/v1/config/items/m17_bridge/AGAIN", &[("Authorization", &bearer(&root))], None).await;
    assert_eq!(r.body["members"], json!(["REF:A", "REF2:B"]));
    let r = http(api, "DELETE", "/api/v1/config/items/m17_bridge/AGAIN", &[("Authorization", &bearer(&root))], None).await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Backups: one per change (4 so far, the limit); rolling back to the original re-enables
    // REF2, and the backup it makes pushes the oldest out.
    let r = http(api, "GET", "/api/v1/config/backups", &[("Authorization", &bearer(&root))], None).await;
    let names: Vec<String> = r.body.as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), 4, "{names:?}");
    let mut found = false;
    for n in names.iter().rev() {
        let t = http(api, "GET", &format!("/api/v1/config/backups/{n}"), &[("Authorization", &bearer(&root))], None).await;
        if !t.body["text"].as_str().unwrap().contains("enabled = false") {
            let r = http(api, "POST", "/api/v1/config/rollback", &[("Authorization", &bearer(&root))], Some(json!({ "name": n }))).await;
            assert_eq!(r.status, 200, "{}", r.body);
            found = true;
            break;
        }
    }
    assert!(found, "a backup from before REF2 was disabled");
    let r = http(api, "GET", "/api/v1/config/backups", &[("Authorization", &bearer(&root))], None).await;
    assert_eq!(r.body.as_array().unwrap().len(), 4, "pruned to api.backups");
    let r = http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&root))], None).await;
    assert!(r.body["REF2"].is_object(), "{}", r.body);
    assert_eq!(http(api, "GET", "/api/v1/config/backups/..%2Fusers.toml", &[("Authorization", &bearer(&root))], None).await.status, 404);

    // Users: the last admin stays; a new user can log in; deleting it ends its session.
    let r = http(api, "DELETE", "/api/v1/users/root", &[("Authorization", &bearer(&root))], None).await;
    assert_eq!(r.status, 400);
    let r = http(api, "POST", "/api/v1/users", &[("Authorization", &bearer(&root))], Some(json!({ "name": "temp", "role": "readonly", "password": "temporary password" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let (temp, _) = login(api, "temp", "temporary password").await;
    assert_eq!(http(api, "GET", "/api/v1/auth/me", &[("Authorization", &bearer(&temp))], None).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/users/temp", &[("Authorization", &bearer(&root))], None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/auth/me", &[("Authorization", &bearer(&temp))], None).await.status, 401);

    // Tokens: metrics need one.
    assert_eq!(http(api, "GET", "/metrics", &[], None).await.status, 401);
    let r = http(api, "POST", "/api/v1/tokens", &[("Authorization", &bearer(&root))], Some(json!({ "name": "prom", "role": "readonly" }))).await;
    let tok = r.body["token"].as_str().unwrap().to_string();
    let r = http(api, "GET", "/metrics", &[("Authorization", &bearer(&tok))], None).await;
    assert_eq!(r.status, 200);
    let m = r.body.as_str().unwrap();
    assert!(m.contains("olu_system_up{system=\"REF\",mode=\"m17-reflector\"} 1"), "{m}");
    assert!(m.contains("olu_process_resident_memory_bytes"));
    assert_eq!(http(api, "DELETE", "/api/v1/tokens/prom", &[("Authorization", &bearer(&root))], None).await.status, 200);
    assert_eq!(http(api, "GET", "/metrics", &[("Authorization", &bearer(&tok))], None).await.status, 401);

    // Host, codecs, logs, topology.
    let r = http(api, "GET", "/api/v1/host", &[("Authorization", &bearer(&viewer))], None).await;
    assert!(r.body["rss_bytes"].as_u64().unwrap() > 0);
    let r = http(api, "GET", "/api/v1/codecs", &[("Authorization", &bearer(&viewer))], None).await;
    assert!(r.body["providers"].as_array().unwrap().iter().any(|p| p["name"] == "builtin"), "{}", r.body);
    let r = http(api, "GET", "/api/v1/topology", &[("Authorization", &bearer(&viewer))], None).await;
    assert_eq!(r.body["bridges"][0]["members"], json!(["REF:A", "REF2:B"]));

    // Audit: admins only; the file has the same entries, no passwords or tokens.
    assert_eq!(http(api, "GET", "/api/v1/audit", &[("Authorization", &bearer(&op))], None).await.status, 403);
    let r = http(api, "GET", "/api/v1/audit", &[("Authorization", &bearer(&root))], None).await;
    let actions: Vec<&str> = r.body.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for a in ["login", "disable system", "apply config", "put m17_bridge", "rollback config", "add user", "delete user", "add token", "delete token"] {
        assert!(actions.contains(&a), "{a} not audited: {actions:?}");
    }
    let file = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(file.lines().count() >= actions.len());
    for secret in ["operator password", "admin password 1", "temporary password", tok.as_str(), root.as_str()] {
        assert!(!file.contains(secret), "audit log contains a secret");
    }

    // Logout ends the session.
    http(api, "POST", "/api/v1/auth/logout", &[("Authorization", &bearer(&viewer))], None).await;
    assert_eq!(http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&viewer))], None).await.status, 401);

    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_actions_apply_to_http_and_events() {
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

    let dir = tmpdir("session-actions");
    let path = dir.join("olu.toml");
    std::fs::write(&path, config(&dir, 0)).unwrap();
    let users = Auth::load(&dir.join("users.toml"), 12).unwrap();
    users.add_user("owner", Role::Admin, "owner password").unwrap();
    users.add_user("member", Role::Admin, "member password").unwrap();
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (owner, _) = login(api, "owner", "owner password").await;
    let (member, cookie) = login(api, "member", "member password").await;

    let mut request = format!("ws://{api}/api/v1/events").into_client_request().unwrap();
    request.headers_mut().insert("origin", format!("http://{api}").parse().unwrap());
    request.headers_mut().insert("cookie", cookie.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let hello: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(hello["data"]["role"], "admin");

    let reply = http(api, "PATCH", "/api/v1/users/member", &[("Authorization", &bearer(&owner))], Some(json!({"role": "readonly"}))).await;
    assert_eq!(reply.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/audit", &[("Authorization", &bearer(&member))], None).await.status, 403);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Close(_) => break,
                Message::Text(text) => {
                    let event: Value = serde_json::from_str(&text).unwrap();
                    assert_ne!(event["kind"], "audit");
                }
                _ => {}
            }
        }
    }).await.unwrap();

    assert_eq!(http(api, "POST", "/api/v1/auth/logout", &[("Cookie", &cookie)], None).await.status, 403);
    assert_eq!(http(api, "GET", "/api/v1/auth/me", &[("Cookie", &cookie)], None).await.status, 200);
    let change = http(api, "POST", "/api/v1/auth/password", &[("Cookie", &cookie), ("X-OLU-CSRF", "1")],
        Some(json!({"old": "member password", "new": "updated member password"}))).await;
    assert_eq!(change.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/auth/me", &[("Cookie", &cookie)], None).await.status, 401);
    let (_, cookie) = login(api, "member", "updated member password").await;
    assert_eq!(http(api, "POST", "/api/v1/auth/logout", &[("Cookie", &cookie), ("X-OLU-CSRF", "1")], None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/auth/me", &[("Cookie", &cookie)], None).await.status, 401);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_configuration_edits_keep_both_changes() {
    let dir = tmpdir("concurrent-config");
    let path = dir.join("olu.toml");
    std::fs::write(&path, config(&dir, 0)).unwrap();
    let users = Auth::load(&dir.join("users.toml"), 12).unwrap();
    users.add_user("op", Role::Operator, "operator password").unwrap();
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (token, _) = login(api, "op", "operator password").await;
    let auth = [("Authorization", bearer(&token))];
    let headers = [(auth[0].0, auth[0].1.as_str())];
    let disabled = Some(json!({"enabled": false}));
    let (first, second) = tokio::join!(
        http(api, "PUT", "/api/v1/systems/REF/enabled", &headers, disabled.clone()),
        http(api, "PUT", "/api/v1/systems/REF2/enabled", &headers, disabled),
    );
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(second.status, 200, "{}", second.body);
    let saved = olu_config::Config::from_toml(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(saved.systems.iter().all(|s| !s.enabled));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_use_the_configured_store_and_return_only_metadata() {
    let dir = tmpdir("keys");
    let path = dir.join("olu.toml");
    let keys = dir.join("keys.env");
    let config = config(&dir, 0).replace("[api]", &format!("[api]\nkeys_file = \"{}\"", keys.display()));
    std::fs::write(&path, config).unwrap();
    std::fs::write(&keys, "# Keep this comment\r\nEXISTING=initial-value\r\n").unwrap();
    let users = Auth::load(&dir.join("users.toml"), 12).unwrap();
    users.add_user("admin", Role::Admin, "administrator password").unwrap();
    users.add_user("reader", Role::Readonly, "read only password").unwrap();
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (token, _) = login(api, "admin", "administrator password").await;
    let (reader, _) = login(api, "reader", "read only password").await;
    let auth = bearer(&token);
    let headers = [("Authorization", auth.as_str())];
    let endpoint = "/api/v1/keys";
    assert_eq!(http(api, "GET", endpoint, &[("Authorization", &bearer(&reader))], None).await.status, 403);
    let initial = http(api, "GET", endpoint, &headers, None).await;
    assert_eq!(initial.body, json!({"keys": [
        {"name": "EXISTING", "source": "file", "description": null, "set": true, "masked": "•••••••••alue"},
        {"name": "OLU_APRSFI_KEY", "source": "known", "description": "aprs.fi API key for station lookups", "set": false, "masked": null}
    ]}));

    let updated = http(api, "PATCH", "/api/v1/keys/existing", &headers, Some(json!({"value": "updated-value"}))).await;
    assert_eq!(updated.status, 200, "{}", updated.body);
    assert_eq!(std::fs::read_to_string(&keys).unwrap(), "# Keep this comment\r\nEXISTING=updated-value\r\n");
    let (first, second) = tokio::join!(
        http(api, "POST", endpoint, &headers, Some(json!({"name": "FIRST", "value": "one"}))),
        http(api, "POST", endpoint, &headers, Some(json!({"name": "SECOND", "value": "two"}))),
    );
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(second.status, 200, "{}", second.body);
    let contents = std::fs::read_to_string(&keys).unwrap();
    assert!(contents.contains("FIRST=one") && contents.contains("SECOND=two"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&keys).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(http(api, "DELETE", "/api/v1/keys/first", &headers, None).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/keys/first", &headers, None).await.status, 404);
    std::fs::write(&keys, [0xff]).unwrap();
    assert_eq!(http(api, "POST", endpoint, &headers, Some(json!({"name": "THIRD", "value": "three"}))).await.status, 500);
    assert_eq!(std::fs::read(&keys).unwrap(), [0xff]);
    h.stop().await;
}

/// Connect from a chosen loopback source address.
async fn connect_from(src: &str, api: SocketAddr) -> tokio::net::TcpStream {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind(format!("{src}:0").parse().unwrap()).unwrap();
    s.connect(api).await.unwrap()
}

/// True if the server closes the connection (or resets it) within `wait`.
async fn closed_within(s: &mut tokio::net::TcpStream, wait: Duration) -> bool {
    let mut b = [0u8; 256];
    loop {
        match tokio::time::timeout(wait, s.read(&mut b)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue,
            Err(_) => return false,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_facing_limits() {
    let dir = tmpdir("limits");
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    let text = config(&dir, 0).replace("backups = 4", "backups = 4\ntrusted_proxies = [\"127.0.0.1/32\"]\nmax_requests_per_second = 5");
    let h = olud::start(olu_config::Config::from_toml(&text).unwrap()).await.unwrap();
    let api = h.api_addr.unwrap();
    let body = json!({ "user": "root", "password": "admin password 1" });

    // Through a trusted proxy: the client address is the forwarded one, and a proxy that took
    // HTTPS gets a Secure cookie and HSTS.
    let r = http(api, "POST", "/api/v1/auth/login", &[("X-Forwarded-For", "1.2.3.4, 203.0.113.5"), ("X-Forwarded-Proto", "https")], Some(body.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let hd = r.headers.to_ascii_lowercase();
    assert!(hd.contains("strict-transport-security:") && hd.lines().any(|l| l.starts_with("set-cookie:") && l.contains("; secure")), "{hd}");
    let token = r.body["token"].as_str().unwrap().to_string();
    let a = http(api, "GET", "/api/v1/audit", &[("Authorization", &bearer(&token)), ("X-Forwarded-For", "203.0.113.5")], None).await;
    assert_eq!(a.body[0]["client"], "203.0.113.5", "{}", a.body);
    let r = http(api, "POST", "/api/v1/auth/login", &[("X-Forwarded-For", "203.0.113.6")], Some(body.clone())).await;
    assert!(!r.headers.to_ascii_lowercase().contains("; secure") && !r.headers.to_ascii_lowercase().contains("strict-transport"), "{}", r.headers);
    // From an address that is not a trusted proxy, forwarding headers are ignored.
    let mut s = connect_from("127.0.0.2", api).await;
    s.write_all(format!("GET /api/v1/audit HTTP/1.1\r\nHost: {api}\r\nAuthorization: Bearer {token}\r\nX-Forwarded-For: 198.51.100.1\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).await.unwrap();
    assert!(raw.starts_with("HTTP/1.1 200"), "{raw}");

    // Per-client rate limit (5/s, burst 10), per forwarded client.
    let mut limited = 0;
    for _ in 0..30 {
        let r = http(api, "GET", "/api/v1/health", &[("X-Forwarded-For", "203.0.113.50")], None).await;
        if r.status == 429 {
            assert!(r.headers.to_ascii_lowercase().contains("retry-after: 1"));
            limited += 1;
        }
    }
    assert!(limited >= 15, "{limited}");
    assert_eq!(http(api, "GET", "/api/v1/health", &[("X-Forwarded-For", "203.0.113.51")], None).await.status, 200);

    // A client that never finishes its headers is cut off.
    let mut slow = connect_from("127.0.0.3", api).await;
    slow.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\n").await.unwrap();
    let t = std::time::Instant::now();
    assert!(closed_within(&mut slow, olud::httpguard::HEADER_TIMEOUT + Duration::from_secs(5)).await);
    assert!(t.elapsed() >= olud::httpguard::HEADER_TIMEOUT - Duration::from_secs(1), "{:?}", t.elapsed());

    // Connections per address are capped (a trusted proxy is not).
    let mut held = vec![];
    for _ in 0..olud::httpguard::MAX_CONNECTIONS_PER_ADDRESS {
        held.push(connect_from("127.0.0.4", api).await);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut extra = connect_from("127.0.0.4", api).await;
    assert!(closed_within(&mut extra, Duration::from_secs(2)).await);
    let mut other = connect_from("127.0.0.5", api).await;
    assert!(!closed_within(&mut other, Duration::from_millis(500)).await);
    let proxied: Vec<_> = futures_util::future::join_all((0..olud::httpguard::MAX_CONNECTIONS_PER_ADDRESS + 4).map(|_| tokio::net::TcpStream::connect(api))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut last = proxied.into_iter().last().unwrap().unwrap();
    assert!(!closed_within(&mut last, Duration::from_millis(500)).await);
    drop(held);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut again = connect_from("127.0.0.4", api).await;
    again.write_all(format!("GET /api/v1/health HTTP/1.1\r\nHost: {api}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut raw = String::new();
    again.read_to_string(&mut raw).await.unwrap();
    assert!(raw.starts_with("HTTP/1.1 200"), "{raw}");
    h.stop().await;
}

/// `api.public_dashboard`: anyone reads the dashboard and routing data (systems, calls,
/// bridges, topology, live calls), with no address in it; everything else still needs a login.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_dashboard_shows_no_addresses() {
    let dir = tmpdir("public");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = config(&dir, api_port).replace("backups = 4", "backups = 4\npublic_dashboard = true")
        + "\n[[system]]\nname = \"OB\"\nmode = \"openbridge\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\ntarget = \"127.0.0.1:9\"\nnetwork_id = 1\n";
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();

    for p in ["/api/v1/systems", "/api/v1/lastheard", "/api/v1/bridges", "/api/v1/topology", "/api/v1/public"] {
        let r = http(api, "GET", p, &[], None).await;
        assert_eq!(r.status, 200, "{p}: {}", r.body);
        assert!(!r.body.to_string().contains("127.0.0.1"), "{p} shows an address: {}", r.body);
    }
    let r = http(api, "GET", "/api/v1/systems", &[], None).await;
    assert_eq!(r.body["REF2"]["listen"], "");
    assert_eq!(r.body["OB"]["state"], "target (address hidden)");
    let r = http(api, "GET", "/api/v1/topology", &[], None).await;
    assert_eq!(r.body["bridges"][0]["name"], "LINK", "{}", r.body);
    for p in ["/api/v1/auth/me", "/api/v1/host", "/api/v1/logs", "/api/v1/warnings", "/api/v1/codecs", "/api/v1/config", "/api/v1/users", "/api/v1/audit", "/metrics"] {
        assert_eq!(http(api, "GET", p, &[], None).await.status, 401, "{p}");
    }
    assert_eq!(http(api, "POST", "/api/v1/routes/test", &[], Some(json!({ "system": "REF", "room": "A" }))).await.status, 401);
    assert_eq!(http(api, "PUT", "/api/v1/systems/REF2/enabled", &[], Some(json!({ "enabled": false }))).await.status, 401);

    // Logged in: addresses shown as before.
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let r = http(api, "GET", "/api/v1/systems", &[("Authorization", &bearer(&viewer))], None).await;
    assert!(r.body["REF2"]["listen"].as_str().unwrap().starts_with("127.0.0.1:"), "{}", r.body);

    // Stations on the map: for logged-in users, while fresh.
    let seen = |callsign: &str, ago: u128| olud::status::Heard { callsign: callsign.into(), mode: "YSF", latitude: 35.75, longitude: -78.64, symbol: '[', time_unix_ms: olud::status::now_ms() - ago };
    h.status.write().unwrap().positions = vec![seen("N0CALL", 1000), seen("N0OLD", 3_700_000)];
    assert_eq!(http(api, "GET", "/api/v1/positions", &[], None).await.status, 401);
    for p in ["/api/v1/systems", "/api/v1/lastheard", "/api/v1/public", "/api/v1/topology"] {
        assert!(!http(api, "GET", p, &[], None).await.body.to_string().contains("35.75"), "{p}");
    }
    let r = http(api, "GET", "/api/v1/positions", &[("Authorization", &bearer(&viewer))], None).await;
    assert_eq!((r.body.as_array().unwrap().len(), &r.body[0]["callsign"], &r.body[0]["latitude"]), (1, &json!("N0CALL"), &json!(35.75)), "{}", r.body);

    // Live updates for a guest: calls and system states, no logs, no addresses.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{api}/api/v1/events")).await.unwrap();
    let hello: Value = match ws.next().await.unwrap().unwrap() {
        tokio_tungstenite::tungstenite::Message::Text(t) => serde_json::from_str(&t).unwrap(),
        m => panic!("{m:?}"),
    };
    assert_eq!(hello["data"]["user"], "guest");
    tracing::info!("a log line a guest must not see");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut systems = false;
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(deadline, ws.next()).await {
        if let tokio_tungstenite::tungstenite::Message::Text(t) = m {
            let v: Value = serde_json::from_str(&t).unwrap();
            assert_ne!(v["kind"], "log", "{v}");
            assert!(!t.contains("127.0.0.1"), "{t}");
            systems |= v["kind"] == "systems";
        }
    }
    assert!(systems, "no system states sent");
    h.stop().await;

    // Public dashboard off: nothing without a login.
    std::fs::write(&path, config(&dir, api_port)).unwrap();
    let h = olud::run(&path).await.unwrap();
    assert_eq!(http(h.api_addr.unwrap(), "GET", "/api/v1/systems", &[], None).await.status, 401);
    h.stop().await;
}

/// `global.dprs.public_map`: guests of the public dashboard see the map's stations too, and are
/// told so by /api/v1/public; without `api.public_dashboard` they still see nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_map_shows_stations_to_guests() {
    let dir = tmpdir("public-map");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let dprs = "\n[global.dprs]\nshow_on_map = true\npublic_map = true\n\n[[global.dprs.source]]\nsystem = \"REF\"\nmodules = \"A\"\nstations = [\"*\"]\n";
    std::fs::write(&path, config(&dir, api_port).replace("backups = 4", "backups = 4\npublic_dashboard = true") + dprs).unwrap();
    Auth::load(&dir.join("users.toml"), 12).unwrap().add_user("viewer", Role::Readonly, "readonly password").unwrap();
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    h.status.write().unwrap().positions = vec![station()];

    assert_eq!(http(api, "GET", "/api/v1/public", &[], None).await.body["positions"], json!(true));
    let r = http(api, "GET", "/api/v1/positions", &[], None).await;
    assert_eq!((r.status, &r.body[0]["callsign"], &r.body[0]["latitude"]), (200, &json!("N0CALL"), &json!(35.75)), "{}", r.body);
    h.stop().await;

    // Public dashboard off: guests see no stations, public_map or not.
    std::fs::write(&path, config(&dir, api_port) + dprs).unwrap();
    let h = olud::run(&path).await.unwrap();
    h.status.write().unwrap().positions = vec![station()];
    assert_eq!(http(h.api_addr.unwrap(), "GET", "/api/v1/positions", &[], None).await.status, 401);
    h.stop().await;
}

fn station() -> olud::status::Heard {
    olud::status::Heard { callsign: "N0CALL".into(), mode: "NXDN", latitude: 35.75, longitude: -78.64, symbol: '/', time_unix_ms: olud::status::now_ms() - 1000 }
}

/// Weather areas edited through the API: the areas and the DMR bridges carrying their talkgroups
/// change together. The alerts service is a closed local port: nothing leaves the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weather_areas_and_their_talkgroups() {
    let dir = tmpdir("wx");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        r#"version = 1
[api]
listen = "127.0.0.1:{api_port}"
users_file = "{users}"

[[system]]
name = "M1"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "x"

[[system]]
name = "M2"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "x"

[[system]]
name = "WX"
mode = "weather"
radio_id = 9990
tts = ["true"]
api = "http://127.0.0.1:9"
geocoder = "http://127.0.0.1:9"

[[system.area]]
name = "First County"
zones = ["XXC001"]
tg = 10
ts = 1

[[system.area]]
name = "Second County"
zones = ["XXC002", "XXZ002"]
tg = 11
ts = 1

[[bridge]]
name = "TG10"  # carries the first area
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "WX"
ts = 1
tgid = 10
active = true
timeout_secs = 0
timer_type = "NONE"

[[bridge]]
name = "TG11"
[[bridge.rule]]
system = "WX"
ts = 1
tgid = 11
active = true
timeout_secs = 0
timer_type = "NONE"

[[bridge]]
name = "TG12"
[[bridge.rule]]
system = "M2"
ts = 1
tgid = 12
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (root, _) = login(api, "root", "admin password 1").await;
    let (op, _) = login(api, "op", "operator password").await;
    let a = [("Authorization", bearer(&root))];
    let a: Vec<(&str, &str)> = a.iter().map(|(k, v)| (*k, v.as_str())).collect();

    // Keep the first area; drop the second; add one on TG 12 (a bridge carries it: WX joins) and
    // one on TG 20 (none does: a new bridge with M1 and M2).
    let body = json!({ "areas": [
        { "name": "First County", "zones": ["XXC001"], "tg": 10, "ts": 1 },
        { "name": "Third Town", "zones": ["xxc003", "XXZ003"], "tg": 12, "ts": 2 },
        { "name": "Fourth Town", "zones": ["XXC004"], "tg": 20, "ts": 1, "also": [{ "system": "M1", "ts": 2 }, { "system": "M2", "ts": 1 }] }
    ]});
    assert_eq!(http(api, "PUT", "/api/v1/weather/WX", &[("Authorization", &bearer(&op))], Some(body.clone())).await.status, 403);
    let r = http(api, "PUT", "/api/v1/weather/WX", &a, Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let c = olu_config::Config::load(&path).unwrap();
    let wx = c.systems.iter().find(|s| s.name == "WX").unwrap();
    let olu_config::Mode::Weather { areas, .. } = &wx.mode else { panic!("weather") };
    assert_eq!(areas.iter().map(|a| (a.name.as_str(), a.tg, a.ts)).collect::<Vec<_>>(), [("First County", 10, 1), ("Third Town", 12, 2), ("Fourth Town", 20, 1)]);
    assert_eq!(areas[1].zones, ["XXC003", "XXZ003"]);
    let rules = |b: &str| c.bridges.iter().find(|x| x.name == b).map(|x| x.rules.iter().map(|r| (r.system.clone(), r.ts, r.tgid)).collect::<Vec<_>>());
    assert_eq!(rules("TG10").unwrap(), [("M1".into(), 2, 10), ("WX".into(), 1, 10)]);
    assert_eq!(rules("TG11"), None, "left with no members: removed");
    assert_eq!(rules("TG12").unwrap(), [("M2".into(), 1, 12), ("WX".into(), 2, 12)]);
    assert_eq!(rules("Fourth Town WX").unwrap(), [("WX".into(), 1, 20), ("M1".into(), 2, 20), ("M2".into(), 1, 20)]);
    // Comments elsewhere survive.
    assert!(std::fs::read_to_string(&path).unwrap().contains("# carries the first area"));

    // Bad input is refused and changes nothing.
    let before = std::fs::read_to_string(&path).unwrap();
    for bad in [
        json!({ "areas": [{ "name": "X", "zones": ["nonsense"], "tg": 10, "ts": 1 }] }),
        json!({ "areas": [{ "name": "X", "zones": ["XXC001"], "tg": 10, "ts": 1 }, { "name": "Y", "zones": ["XXC002"], "tg": 10, "ts": 1 }] }),
        json!({ "areas": [] }),
    ] {
        let r = http(api, "PUT", "/api/v1/weather/WX", &a, Some(bad)).await;
        assert_eq!(r.status, 422, "{}", r.body);
    }
    assert_eq!(http(api, "PUT", "/api/v1/weather/M1", &a, Some(json!({ "areas": [] }))).await.status, 422);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // Lookups: admins only; the short query is refused before any request is made.
    assert_eq!(http(api, "GET", "/api/v1/weather/lookup?q=Raleigh%2C%20NC", &[("Authorization", &bearer(&op))], None).await.status, 403);
    assert_eq!(http(api, "GET", "/api/v1/weather/lookup?q=x", &a, None).await.status, 400);
    // The place search is unreachable here: reported as a gateway error.
    assert_eq!(http(api, "GET", "/api/v1/weather/lookup?q=Raleigh%2C%20NC", &a, None).await.status, 502);
    h.stop().await;
}

/// Not ready while a link is down; which one is told only to those who may see the systems.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn not_ready_while_a_link_is_down() {
    let dir = tmpdir("ready");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\n[[system]]\nname = \"UPLINK\"\nmode = \"peer\"\nlisten = \"127.0.0.1:0\"\nmaster = \"127.0.0.1:9\"\npassphrase = \"x\"\nradio_id = 312999\n[[system]]\nname = \"REF\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"Y\"\npoll_name = \"Y\"\n",
        dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let r = http(api, "GET", "/api/v1/ready", &[], None).await;
    assert_eq!((r.status, r.body), (503, json!({ "ready": false, "enabled": 2, "up": 1 })));
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let r = http(api, "GET", "/api/v1/ready", &[("Authorization", &bearer(&viewer))], None).await;
    assert_eq!((r.status, &r.body["down"]), (503, &json!(["UPLINK"])), "{}", r.body);
    assert_eq!(http(api, "GET", "/api/v1/health", &[], None).await.status, 200);
    h.stop().await;
}

/// Phone calls of weather areas: saved through the API, kept from guests, tried with a test call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weather_calls_are_saved_and_kept_from_guests() {
    let dir = tmpdir("wxcalls");
    let path = dir.join("olu.toml");
    let secret = dir.join("trunk.pass");
    std::fs::write(&secret, "trunk secret").unwrap();
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        r#"version = 1
[api]
listen = "127.0.0.1:{api_port}"
users_file = "{users}"
public_dashboard = true

[[system]]
name = "PBX"
mode = "iax2"
listen = "127.0.0.1:0"

[[system.trunk]]
name = "office"
to = "127.0.0.1:9"
user = "olu"
passphrase_file = "{secret}"

[[system]]
name = "WX"
mode = "weather"
radio_id = 9990
tts = ["sh", "-c", "head -c 16000 /dev/zero"]
tts_sample_rate = 8000
api = "http://127.0.0.1:9"
geocoder = "http://127.0.0.1:9"

[[system.area]]
name = "First County"
zones = ["XXC001"]
tg = 10
"#,
        users = dir.join("users.toml").display(),
        secret = secret.display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (root, _) = login(api, "root", "admin password 1").await;
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let a = [("Authorization", bearer(&root))];
    let a: Vec<(&str, &str)> = a.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let v = [("Authorization", bearer(&viewer))];
    let v: Vec<(&str, &str)> = v.iter().map(|(k, x)| (*k, x.as_str())).collect();

    let trunks = http(api, "GET", "/api/v1/weather/pbx/trunks", &a, None).await;
    assert_eq!((trunks.status, trunks.body), (200, json!([{ "system": "PBX", "trunk": "office" }])));
    assert_eq!(http(api, "GET", "/api/v1/weather/pbx/trunks", &v, None).await.status, 403);

    let body = json!({ "areas": [{ "name": "First County", "zones": ["XXC001"], "tg": 10, "ts": 1,
        "calls": [{ "system": "PBX", "trunk": "office", "exten": "8000", "kind": "phone", "ring_secs": 5 }] }] });
    let r = http(api, "PUT", "/api/v1/weather/WX", &a, Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let c = olu_config::Config::load(&path).unwrap();
    let olu_config::Mode::Weather { areas, .. } = &c.systems.iter().find(|s| s.name == "WX").unwrap().mode else { panic!("weather") };
    assert_eq!((areas[0].calls[0].exten.as_str(), areas[0].calls[0].kind, areas[0].calls[0].ring_secs()), ("8000", olu_config::WeatherCallKind::Phone, 5));
    // A call to a trunk that does not exist is refused.
    let bad = json!({ "areas": [{ "name": "First County", "zones": ["XXC001"], "tg": 10, "ts": 1, "calls": [{ "system": "PBX", "trunk": "home", "exten": "8000", "kind": "page" }] }] });
    assert_eq!(http(api, "PUT", "/api/v1/weather/WX", &a, Some(bad)).await.status, 422);

    // Logged in, the area lists its calls once the weather system has run.
    let mut listed = Value::Null;
    for _ in 0..50 {
        let r = http(api, "GET", "/api/v1/systems", &v, None).await;
        listed = r.body["WX"]["clients"][0]["calls"].clone();
        if listed.is_array() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(listed[0]["exten"], "8000", "{listed}");
    // A guest sees the areas, but no numbers or trunks.
    let r = http(api, "GET", "/api/v1/systems", &[], None).await;
    assert!(r.body["WX"]["clients"][0]["area"].is_string(), "{}", r.body);
    assert!(r.body["WX"]["clients"][0].get("calls").is_none(), "{}", r.body);
    let text = r.body.to_string();
    assert!(!text.contains("8000") && !text.contains("office"), "{text}");

    // A test call: admins only; this PBX never answers, so it ends "no answer".
    let q = json!({ "area": 0, "call": 0 });
    assert_eq!(http(api, "POST", "/api/v1/weather/WX/test-call", &v, Some(q.clone())).await.status, 403);
    assert_eq!(http(api, "POST", "/api/v1/weather/WX/test-call", &a, Some(json!({ "area": 3, "call": 0 }))).await.status, 404);
    // A second call to the same number waits for the one already ringing.
    let path = "/api/v1/weather/WX/test-call";
    let (first, second) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(http(api, "POST", path, &a, Some(q.clone())), http(api, "POST", path, &a, Some(q)))
    }).await.expect("both calls finished");
    for r in [first, second] {
        assert_eq!((r.status, r.body["result"].as_str()), (200, Some("no answer")), "{}", r.body);
        assert!(r.headers.to_ascii_lowercase().contains("transfer-encoding: chunked"));
    }
    h.stop().await;
}

/// Announcements over the API: readonly users see them, operators change them, bad ones are
/// refused, and they are kept in data_dir. Without an AMBE+2 encoder nothing speaks them, so
/// playing and previewing are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcements_api() {
    let dir = tmpdir("ann");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        r#"version = 1
[global]
data_dir = "{data}"
[api]
listen = "127.0.0.1:{api_port}"
users_file = "{users}"

[[system]]
name = "M1"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "x"

[[system]]
name = "ANN"
mode = "announce"
radio_id = 9991
tts = ["true"]

[[bridge]]
name = "NET"
[[bridge.rule]]
system = "M1"
ts = 2
tgid = 31340
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        data = dir.join("data").display(),
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (op, _) = login(api, "op", "operator password").await;
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let admin = bearer(&login(api, "admin", "admin password").await.0);
    let admin = [("Authorization", admin.as_str())];
    let op = [("Authorization", bearer(&op))];
    let op: Vec<(&str, &str)> = op.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let viewer = [("Authorization", bearer(&viewer))];
    let viewer: Vec<(&str, &str)> = viewer.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let r = http(api, "GET", "/api/v1/announcements", &viewer, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["available"], true);
    assert_eq!(r.body["bridges"], json!(["NET"]));
    assert_eq!(r.body["items"], json!([]));

    let good = json!({ "name": "Net reminder", "text": "The net starts in five minutes.", "bridges": ["NET"], "schedule": { "kind": "daily", "time": "19:25", "days": [2] } });
    assert_eq!(http(api, "POST", "/api/v1/announcements", &viewer, Some(good.clone())).await.status, 403);
    let r = http(api, "POST", "/api/v1/announcements", &op, Some(good.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert!(r.body["next_ms"].as_u64().is_some(), "{}", r.body);
    for bad in [
        json!({ "name": "x", "text": "y", "bridges": ["NOPE"], "schedule": { "kind": "manual" } }),
        json!({ "name": "x", "text": "", "bridges": ["NET"], "schedule": { "kind": "manual" } }),
        json!({ "name": "x", "text": "y", "bridges": ["NET"], "schedule": { "kind": "interval", "every_mins": 1, "from": "08:00", "to": "09:00", "days": [1] } }),
        json!({ "name": "x", "text": "y", "bridges": ["NET"], "schedule": { "kind": "once", "at": "2001-01-01T00:00" } }),
    ] {
        let r = http(api, "POST", "/api/v1/announcements", &op, Some(bad)).await;
        assert!(r.status == 422 || r.status == 400, "{} {}", r.status, r.body);
    }
    // Edit: turned off, no next time.
    let mut off = good.clone();
    off["enabled"] = json!(false);
    let r = http(api, "PUT", &format!("/api/v1/announcements/{id}"), &op, Some(off)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["next_ms"].is_null());
    // Kept on disk.
    // Its talkgroup is renamed: the announcement follows, in the file too.
    let mut b = http(api, "GET", "/api/v1/config/items/bridge/NET", &admin, None).await.body;
    b["rename_to"] = json!("Evening net");
    let r = http(api, "PUT", "/api/v1/config/items/bridge/NET", &admin, Some(b)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/announcements", &viewer, None).await;
    assert_eq!((&r.body["bridges"], &r.body["items"][0]["bridges"]), (&json!(["Evening net"]), &json!(["Evening net"])));
    let kept = std::fs::read_to_string(dir.join("data/announcements.json")).unwrap();
    assert!(kept.contains("Evening net") && !kept.contains("\"NET\""), "{kept}");
    assert!(kept.contains("Net reminder") && kept.contains("\"enabled\": false"));
    // No encoder here: nothing speaks.
    assert_eq!(http(api, "POST", &format!("/api/v1/announcements/{id}/play"), &op, None).await.status, 409);
    assert_eq!(http(api, "POST", "/api/v1/announcements/preview", &op, Some(json!({ "text": "hello" }))).await.status, 409);
    assert_eq!(http(api, "DELETE", &format!("/api/v1/announcements/{id}"), &viewer, None).await.status, 403);
    assert_eq!(http(api, "DELETE", &format!("/api/v1/announcements/{id}"), &op, None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/announcements", &viewer, None).await.body["items"], json!([]));
    h.stop().await;
}

/// Changing a DMR bridge that is not the last in the file, through config/items, keeps its
/// [[bridge.rule]] tables with it (they were once written above the bridges, and the file no
/// longer parsed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn editing_a_bridge_keeps_its_rules_in_place() {
    let dir = tmpdir("bredit");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let rule = |sys: &str, ts: u8, tg: u32| format!("[[bridge.rule]]\nsystem = \"{sys}\"\nts = {ts}\ntgid = {tg}\nactive = false\ntimeout_secs = 900\ntimer_type = \"NONE\"\non = [{tg}]\n");
    let cfg = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n\n[[system]]\nname = \"M1\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n\n[[system]]\nname = \"M2\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n\n[[bridge]]\nname = \"FIRST\"\n{}{}\n[[bridge]]\nname = \"SECOND\"\n{}{}\n[[bridge]]\nname = \"THIRD\"\n{}",
        rule("M1", 2, 31340), rule("M2", 1, 31340), rule("M1", 2, 3100), rule("M2", 2, 3100), rule("M1", 1, 9),
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let auth = bearer(&tok);
    let hdr = [("Authorization", auth.as_str())];
    let mut b = http(api, "GET", "/api/v1/config/items/bridge/FIRST", &hdr, None).await.body;
    b["rule"][0]["active"] = json!(true);
    let r = http(api, "PUT", "/api/v1/config/items/bridge/FIRST", &hdr, Some(b)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // And a new one goes at the end.
    let r = http(api, "PUT", "/api/v1/config/items/bridge/NEW", &hdr, Some(json!({ "rule": [{ "system": "M2", "ts": 1, "tgid": 7, "active": true, "timeout_secs": 0, "timer_type": "NONE" }] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let text = std::fs::read_to_string(&path).unwrap();
    let c = olu_config::Config::from_toml(&text).unwrap();
    let names: Vec<_> = c.bridges.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["FIRST", "SECOND", "THIRD", "NEW"], "{text}");
    assert!(c.bridges[0].rules[0].active && !c.bridges[0].rules[1].active);
    assert_eq!(c.bridges[0].rules.len(), 2);
    assert_eq!(c.bridges[1].rules.len(), 2);
    // Each bridge's rules follow it in the file.
    let first = text.find("name = \"FIRST\"").unwrap();
    let second = text.find("name = \"SECOND\"").unwrap();
    assert!(text[first..second].matches("[[bridge.rule]]").count() == 2, "{text}");
    h.stop().await;
}

/// D-STAR links from the API: two modules of one reflector (OLU's own, on 127.0.0.1) as two
/// links that both link; the same module twice is refused; a link moves to another module and
/// stays linked; removing one leaves the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dstar_links_one_per_module() {
    let dir = tmpdir("dlinks");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let refl = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n\n[[system]]\nname = \"REFL\"\nmode = \"dstar-reflector\"\nprotocol = \"dextra\"\nlisten = \"127.0.0.1:{refl}\"\ncallsign = \"XRF999\"\nmodules = \"ABCD\"\n",
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let (vtok, _) = login(api, "viewer", "readonly password").await;
    let (a, v) = (bearer(&tok), bearer(&vtok));
    let admin = [("Authorization", a.as_str())];
    let viewer = [("Authorization", v.as_str())];
    let addr = format!("127.0.0.1:{refl}");
    let new = |m: &str| json!({ "reflector": "XRF999", "protocol": "dextra", "address": addr, "module": m, "callsign": "N0OLU" });
    assert_eq!(http(api, "POST", "/api/v1/dstar/links", &viewer, Some(new("A"))).await.status, 403);
    let r = http(api, "POST", "/api/v1/dstar/links", &admin, Some(new("A"))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["name"], "XRF999-A");
    let r = http(api, "POST", "/api/v1/dstar/links", &admin, Some(new("b"))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "POST", "/api/v1/dstar/links", &admin, Some(new("A"))).await;
    assert_eq!(r.status, 422);
    assert!(r.body["error"].as_str().unwrap().contains("already linked"), "{}", r.body);
    // Both link, each to its own module, from its own module letter and port.
    let linked = |want: Vec<(&'static str, &'static str)>| async move {
        let t0 = std::time::Instant::now();
        loop {
            let r = http(api, "GET", "/api/v1/dstar/links", &viewer, None).await;
            let l = r.body["links"].as_array().unwrap().clone();
            let ok = want.iter().all(|(n, m)| l.iter().any(|x| x["name"] == *n && x["module"] == *m && x["state"].as_str().unwrap_or("").starts_with("linked")));
            if ok {
                return l;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(10), "{l:?}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    let l = linked(vec![("XRF999-A", "A"), ("XRF999-B", "B")]).await;
    let own: Vec<_> = l.iter().map(|x| x["own_module"].as_str().unwrap().to_string()).collect();
    assert_ne!(own[0], own[1]);
    assert_ne!(l[0]["listen"], l[1]["listen"]);
    // Move A to C.
    let r = http(api, "PUT", "/api/v1/dstar/links/XRF999-A", &admin, Some(json!({ "module": "C" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(http(api, "PUT", "/api/v1/dstar/links/XRF999-A", &admin, Some(json!({ "module": "B" }))).await.status, 422);
    linked(vec![("XRF999-A", "C"), ("XRF999-B", "B")]).await;
    // Remove one; the other stays.
    let r = http(api, "DELETE", "/api/v1/dstar/links/XRF999-A", &admin, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let l = linked(vec![("XRF999-B", "B")]).await;
    assert_eq!(l.len(), 1);
    // The file still parses and holds what the API says.
    let c = olu_config::Config::from_toml(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(c.systems.iter().filter(|s| matches!(s.mode, olu_config::Mode::DstarClient { .. })).count(), 1);
    h.stop().await;
}

/// Talkgroups over the API: a new talkgroup with DMR systems and AllStar joined, changed, and
/// removed with its cross bridge; readonly users see but do not change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn talkgroups_join_any_mode() {
    let dir = tmpdir("tgs");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n\n[[system]]\nname = \"M1\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n\n[[system]]\nname = \"M2\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n\n[[system]]\nname = \"NODE\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"1999\"\nlisten = \"127.0.0.1:0\"\n[[system.accept]]\nexten = \"1999\"\nfrom = [\"41002\"]\n",
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let (vtok, _) = login(api, "viewer", "readonly password").await;
    let (a, v) = (bearer(&tok), bearer(&vtok));
    let admin = [("Authorization", a.as_str())];
    let viewer = [("Authorization", v.as_str())];
    let r = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["dmr_systems"], json!(["M1", "M2"]));
    assert_eq!(r.body["choices"][0]["member"], "NODE:1999");
    let new = json!({ "name": "Club net", "tg": 3100, "dmr": [{ "system": "M1", "ts": 2 }, { "system": "M2", "ts": 1 }], "others": ["NODE:1999"] });
    assert_eq!(http(api, "POST", "/api/v1/talkgroups", &viewer, Some(new.clone())).await.status, 403);
    let r = http(api, "POST", "/api/v1/talkgroups", &admin, Some(new.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await;
    let t = &r.body["talkgroups"][0];
    assert_eq!((t["name"].as_str(), t["tg"].as_u64()), (Some("Club net"), Some(3100)));
    assert_eq!(t["others"], json!(["NODE:1999"]));
    assert_eq!(t["dmr"].as_array().unwrap().len(), 2);
    assert_eq!(r.body["choices"][0]["used_by"], t["cross_bridge"]);
    // The running router has the bridge and the cross bridge.
    let topo = http(api, "GET", "/api/v1/topology", &viewer, None).await.body;
    assert!(topo["bridges"].as_array().unwrap().iter().any(|b| b["kind"] == "cross_bridge" && b["members"].as_array().unwrap().iter().any(|m| m == "NODE:1999")), "{topo}");
    // A new name, in the same change as the rest; the cross bridge follows.
    let r = http(api, "PUT", "/api/v1/talkgroups/Club%20net", &admin, Some(json!({ "tg": 3100, "dmr": [{ "system": "M1", "ts": 2 }], "others": ["NODE:1999"], "rename_to": "Sunday net" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let t = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await.body["talkgroups"].clone();
    assert_eq!((t.as_array().unwrap().len(), &t[0]["name"], &t[0]["cross_bridge"], &t[0]["others"]), (1, &json!("Sunday net"), &json!("Sunday-net-XC"), &json!(["NODE:1999"])));
    // The cross bridge alone, through config/items: only it restarts.
    let x = "/api/v1/config/items/cross_bridge/Sunday-net-XC";
    let mut b = http(api, "GET", x, &admin, None).await.body;
    b["rename_to"] = json!("Node Link");
    assert_eq!(http(api, "PUT", x, &viewer, Some(b.clone())).await.status, 403);
    let r = http(api, "PUT", x, &admin, Some(b.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["live"], true, "{}", r.body);
    assert!(r.body["restarted"].as_array().unwrap().iter().all(|s| s.as_str().unwrap().contains("xc:")), "{}", r.body);
    assert_eq!(http(api, "GET", x, &admin, None).await.status, 404);
    let t = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await.body["talkgroups"].clone();
    assert_eq!((&t[0]["cross_bridge"], &t[0]["others"]), (&json!("Node Link"), &json!(["NODE:1999"])));
    // Refused, with nothing changed: a colon, no text, a name that is gone, a system.
    let renamed = "/api/v1/config/items/cross_bridge/Node%20Link";
    b["rename_to"] = json!("a:b");
    assert_eq!(http(api, "PUT", renamed, &admin, Some(b.clone())).await.status, 422);
    b["rename_to"] = json!(5);
    assert_eq!(http(api, "PUT", renamed, &admin, Some(b.clone())).await.status, 400);
    b["rename_to"] = json!("Other");
    assert_eq!(http(api, "PUT", x, &admin, Some(b)).await.status, 422);
    assert_eq!(http(api, "PUT", "/api/v1/config/items/system/M1", &admin, Some(json!({ "rename_to": "M9" }))).await.status, 400);
    let r = http(api, "PUT", "/api/v1/talkgroups/Sunday%20net", &admin, Some(json!({ "tg": 3100, "dmr": [{ "system": "M1", "ts": 2 }], "others": ["NODE:1999"], "rename_to": "Club net" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // Change: only M1, AllStar off; the cross bridge goes.
    let r = http(api, "PUT", "/api/v1/talkgroups/Club%20net", &admin, Some(json!({ "tg": 3100, "dmr": [{ "system": "M1", "ts": 2 }], "others": [] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await;
    assert!(r.body["talkgroups"][0]["cross_bridge"].is_null());
    // An unknown system is refused by the configuration's checks.
    let r = http(api, "PUT", "/api/v1/talkgroups/Club%20net", &admin, Some(json!({ "tg": 3100, "dmr": [{ "system": "NOPE", "ts": 2 }] }))).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(http(api, "DELETE", "/api/v1/talkgroups/Club%20net", &admin, None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/talkgroups", &viewer, None).await.body["talkgroups"], json!([]));
    h.stop().await;
}

fn free_udp() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Built-in reflectors and AllStar nodes over the API: added (and listening), changed, joined to
/// a talkgroup, and removed with their memberships.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reflectors_and_allstar_from_the_api() {
    let dir = tmpdir("refl");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n\n[[system]]\nname = \"M1\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"x\"\n\n[[bridge]]\nname = \"NET\"\n[[bridge.rule]]\nsystem = \"M1\"\nts = 2\ntgid = 31340\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n",
        users = dir.join("users.toml").display()
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let (vtok, _) = login(api, "viewer", "readonly password").await;
    let (a, v) = (bearer(&tok), bearer(&vtok));
    let admin = [("Authorization", a.as_str())];
    let viewer = [("Authorization", v.as_str())];
    let r = http(api, "GET", "/api/v1/reflectors", &viewer, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["kinds"].as_array().unwrap().len(), 7);
    let adds = [
        json!({ "kind": "m17", "port": free_udp(), "callsign": "M17-OLU" }),
        json!({ "kind": "ysf", "port": free_udp(), "reflector_name": "OLU", "description": "Test" }),
        json!({ "kind": "nxdn", "port": free_udp(), "tg": 31340 }),
        json!({ "kind": "p25", "port": free_udp(), "tg": 31340 }),
        json!({ "kind": "dextra", "port": free_udp(), "callsign": "XLX999", "modules": "ABC" }),
    ];
    assert_eq!(http(api, "POST", "/api/v1/reflectors", &viewer, Some(adds[0].clone())).await.status, 403);
    for b in &adds {
        let r = http(api, "POST", "/api/v1/reflectors", &admin, Some(b.clone())).await;
        assert_eq!(r.status, 200, "{b}: {}", r.body);
    }
    let r = http(api, "GET", "/api/v1/reflectors", &viewer, None).await;
    let list = r.body["reflectors"].as_array().unwrap().clone();
    assert_eq!(list.len(), 5, "{}", r.body);
    // Each is running: its port is taken.
    for x in &list {
        let port = x["port"].as_u64().unwrap() as u16;
        assert!(std::net::UdpSocket::bind(("0.0.0.0", port)).is_err(), "{} not listening on {port}", x["name"]);
    }
    // A port in use elsewhere is refused.
    let busy = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let r = http(api, "POST", "/api/v1/reflectors", &admin, Some(json!({ "kind": "p25", "name": "P2", "port": busy.local_addr().unwrap().port(), "tg": 1 }))).await;
    assert_eq!(r.status, 422, "{}", r.body);
    // Change the NXDN talkgroup.
    let r = http(api, "PUT", "/api/v1/reflectors/NXDN-REFLECTOR", &admin, Some(json!({ "tg": 3100 }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // AllStar: a node with a link out and a node allowed in.
    let ap = free_udp();
    let r = http(api, "POST", "/api/v1/allstar", &admin, Some(json!({ "name": "HUB", "node": "1997", "port": ap, "links": [{ "node": "2000", "to": "127.0.0.1:9" }], "allow": ["2000", "2001"] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/allstar", &viewer, None).await;
    let hub = &r.body["systems"][0];
    assert_eq!((hub["node"].as_str(), hub["links"][0]["node"].as_str()), (Some("1997"), Some("2000")));
    assert_eq!(hub["allow"], json!(["2000", "2001"]));
    // Join M17 module A, the D-STAR module B and the AllStar node to TG 31340.
    let r = http(api, "PUT", "/api/v1/talkgroups/NET", &admin, Some(json!({ "tg": 31340, "dmr": [{ "system": "M1", "ts": 2 }], "others": ["M17-REFLECTOR:A", "DSTAR-DEXTRA:B", "HUB:1997"] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(api, "GET", "/api/v1/reflectors", &viewer, None).await;
    assert!(r.body["reflectors"].as_array().unwrap().iter().any(|x| x["name"] == "M17-REFLECTOR" && x["bridges"] == json!(["NET-XC"])), "{}", r.body);
    // Remove: memberships go with it; the cross bridge stays while two members are left.
    assert_eq!(http(api, "DELETE", "/api/v1/reflectors/M17-REFLECTOR", &admin, None).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/allstar/HUB", &admin, None).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/allstar/M1", &admin, None).await.status, 422);
    let r = http(api, "GET", "/api/v1/talkgroups", &viewer, None).await;
    assert_eq!(r.body["talkgroups"][0]["others"], json!(["DSTAR-DEXTRA:B"]));
    h.stop().await;
}

/// A configuration change restarts the engine; a D-STAR reflector whose settings did not change
/// keeps its socket and its linked stations, so a hotspot that only polls is not forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unchanged_reflector_keeps_its_stations_across_an_apply() {
    use olu_dstar::dextra::Packet;
    use olu_dstar::header::Call;
    let dir = tmpdir("handover");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let refl = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = |other: &str| {
        format!(
            "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n\n[[system]]\nname = \"REFL\"\nmode = \"dstar-reflector\"\nprotocol = \"dextra\"\nlisten = \"127.0.0.1:{refl}\"\ncallsign = \"XRF999\"\nmodules = \"ABCD\"\n\n[[system]]\nname = \"OTHER\"\nmode = \"m17-reflector\"\nlisten = \"127.0.0.1:0\"\ncallsign = \"{other}\"\nmodules = \"A\"\n",
            users = dir.join("users.toml").display()
        )
    };
    std::fs::write(&path, cfg("M17-AAA")).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let a = bearer(&tok);
    let admin = [("Authorization", a.as_str())];

    // A hotspot links once, then only polls.
    let hs = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut call = Call::from_slice(b"N0RAW   ");
    call.0[7] = b'B';
    hs.send_to(&Packet::Link { call, target: b'A' }.encode(), ("127.0.0.1", refl)).await.unwrap();
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), hs.recv(&mut buf)).await.unwrap().unwrap();
    assert!(matches!(Packet::parse(&buf[..n]), Some(Packet::Ack { .. })), "{:?}", &buf[..n]);
    let stations = || async {
        let r = http(api, "GET", "/api/v1/systems", &admin, None).await;
        r.body["REFL"]["clients"].as_array().cloned().unwrap_or_default()
    };
    let mut ok = false;
    for _ in 0..30 {
        if stations().await.iter().any(|c| c["callsign"].as_str().unwrap_or("").starts_with("N0RAW")) {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "station linked");

    // Change only the other system: REFL is handed over with its station.
    let r = http(api, "PUT", "/api/v1/config", &admin, Some(json!({ "text": cfg("M17-BBB") }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let mut kept = false;
    for _ in 0..30 {
        if stations().await.iter().any(|c| c["callsign"].as_str().unwrap_or("").starts_with("N0RAW")) {
            kept = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(kept, "the station is still linked after the apply, without relinking");
    // No goodbye reached the hotspot.
    while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(200), hs.recv(&mut buf)).await {
        assert!(!matches!(Packet::parse(&buf[..n]), Some(Packet::Disconnected | Packet::Unlink { .. })), "goodbye sent");
    }

    // Changing the reflector itself starts it afresh.
    let changed = cfg("M17-BBB").replace("modules = \"ABCD\"", "modules = \"ABC\"");
    let r = http(api, "PUT", "/api/v1/config", &admin, Some(json!({ "text": changed }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(stations().await.is_empty(), "a changed reflector starts with no stations");
    h.stop().await;
}

/// XLX call home follows the configuration: an apply restarts it with the new settings, and
/// removing the section stops the reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn xlx_callhome_follows_config_applies() {
    let dir = tmpdir("xlxcfg");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    // A stand-in directory: records each POST body.
    let dirsrv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api.php", dirsrv.local_addr().unwrap());
    let (tx, mut posts) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = dirsrv.accept().await else { return };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let Ok(n) = s.read(&mut buf).await else { return };
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let t = String::from_utf8_lossy(&req).to_string();
                    if let Some(i) = t.find("\r\n\r\n") {
                        let len: usize = t.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                        if req.len() >= i + 4 + len {
                            let _ = tx.send(t[i + 4..].to_string());
                            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                            return;
                        }
                    }
                }
            });
        }
    });
    let cfg = |xlx: &str| {
        format!(
            "version = 1\n[global]\ndata_dir = \"{data}\"\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\n{xlx}\n[[system]]\nname = \"Y\"\nmode = \"ysf-reflector\"\nlisten = \"127.0.0.1:0\"\nreflector_name = \"Y\"\n",
            data = dir.display(),
            users = dir.join("users.toml").display()
        )
    };
    let section = |comment: &str| format!("[xlx_callhome]\nreflector = \"XLX999\"\ncountry = \"Testland\"\ncomment = \"{comment}\"\nserver_url = \"{url}\"\n");
    std::fs::write(&path, cfg(&section("first"))).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, _) = login(api, "admin", "admin password").await;
    let a = bearer(&tok);
    let admin = [("Authorization", a.as_str())];
    async fn next(posts: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(10), posts.recv()).await.expect("a report").expect("server running")
    }
    let first = next(&mut posts).await;
    assert!(first.contains("first") && first.contains("XLX999"), "{first}");

    let r = http(api, "PUT", "/api/v1/config", &admin, Some(json!({ "text": cfg(&section("second")) }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let second = next(&mut posts).await;
    assert!(second.contains("second"), "the new comment is reported at once: {second}");
    let hash = |p: &str| p.split("%3Chash%3E").nth(1).and_then(|r| r.split("%3C").next()).unwrap_or("").to_string();
    assert_eq!(hash(&first), hash(&second), "the same ownership hash after an apply");

    let r = http(api, "PUT", "/api/v1/config", &admin, Some(json!({ "text": cfg("") }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(tokio::time::timeout(Duration::from_secs(2), posts.recv()).await.is_err(), "no reports once the section is removed");
    h.stop().await;
}

/// A far AllStar node that accepts calls for `number` from 41001, on its own socket.
async fn far_node(number: &'static str) -> (SocketAddr, std::sync::Arc<std::sync::Mutex<Vec<olu_iax2::Event>>>) {
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let mut c = olu_iax2::EndpointConfig::new(olu_iax2::Profile::Allstar, number);
    c.accept.push(olu_iax2::Accept { user: "radio".into(), secret: None, exten: number.into(), from: vec!["41001".into()] });
    let mut ep = olu_iax2::Endpoint::new(c, std::time::Instant::now());
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ev = events.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        loop {
            let out = tokio::select! {
                r = sock.recv_from(&mut buf) => { let (n, f) = r.unwrap(); ep.handle(&buf[..n], f, std::time::Instant::now()) }
                _ = tokio::time::sleep(Duration::from_millis(20)) => ep.tick(std::time::Instant::now()),
            };
            for o in out {
                match o {
                    olu_iax2::Output::Send(a, b) => { let _ = sock.send_to(&b, a).await; }
                    olu_iax2::Output::Event(e) => ev.lock().unwrap().push(e),
                    _ => {}
                }
            }
        }
    });
    (addr, events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allstar_hub_api() {
    let dir = tmpdir("hub");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\naudit_file = \"{}\"\n[[system]]\nname = \"HUB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\npassphrase = \"hunter2-secret-pw\"\nverify_ip = false\n",
        dir.join("users.toml").display(),
        dir.join("audit.log").display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    let (op, _) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;

    // The hub is listed; its password never is.
    let r = http(api, "GET", "/api/v1/allstar", &[("Authorization", &bearer(&viewer))], None).await;
    assert_eq!(r.status, 200);
    let hub = &r.body["systems"][0]["hub"];
    assert_eq!((hub["register"].as_bool(), hub["verify_ip"].as_bool(), hub["password_set"].as_bool()), (Some(false), Some(false), Some(true)), "{}", r.body);
    assert!(!r.body.to_string().contains("hunter2"));

    // A hub in no bridge is warned about.
    let w = http(api, "GET", "/api/v1/warnings", &[("Authorization", &bearer(&viewer))], None).await;
    assert!(w.body.to_string().contains("HUB") && w.body.to_string().contains("no bridge"), "{}", w.body);

    // Linking needs an operator, a node number, and a running hub.
    let (far, events) = far_node("4004").await;
    let link = json!({ "node": format!("4004@{far}") });
    assert_eq!(http(api, "POST", "/api/v1/allstar/HUB/link", &[("Authorization", &bearer(&viewer))], Some(link.clone())).await.status, 403);
    assert_eq!(http(api, "POST", "/api/v1/allstar/HUB/link", &[("Authorization", &bearer(&op))], Some(json!({ "node": "40x4" }))).await.status, 422);
    assert_eq!(http(api, "POST", "/api/v1/allstar/NOPE/link", &[("Authorization", &bearer(&op))], Some(link.clone())).await.status, 404);
    let r = http(api, "POST", "/api/v1/allstar/HUB/link", &[("Authorization", &bearer(&op))], Some(link)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let t = std::time::Instant::now();
    while !events.lock().unwrap().iter().any(|e| matches!(e, olu_iax2::Event::CallUp { .. })) {
        assert!(t.elapsed() < Duration::from_secs(10), "no link to 4004");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let t = std::time::Instant::now();
    loop {
        let r = http(api, "GET", "/api/v1/allstar", &[("Authorization", &bearer(&viewer))], None).await;
        if r.body["systems"][0]["hub"]["nodes"].to_string().contains("4004") {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "4004 not shown: {}", r.body);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Unlinking ends the call, and it is not redialled.
    assert_eq!(http(api, "DELETE", "/api/v1/allstar/HUB/link/4004", &[("Authorization", &bearer(&op))], None).await.status, 200);
    let t = std::time::Instant::now();
    while !events.lock().unwrap().iter().any(|e| matches!(e, olu_iax2::Event::CallDown { .. })) {
        assert!(t.elapsed() < Duration::from_secs(10), "4004 still linked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("link AllStar node") && audit.contains("unlink AllStar node"), "{audit}");

    // The editor sets hub options; the password stays in the file.
    let body = json!({ "node": "41001", "links": [], "allow": [], "hub": { "enabled": true, "register": false, "verify_ip": true, "deny": ["123"], "links": ["2000"] } });
    let r = http(api, "PUT", "/api/v1/allstar/HUB", &[("Authorization", &bearer(&root))], Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("deny = [\"123\"]") && saved.contains("links = [\"2000\"]") && saved.contains("hunter2-secret-pw"), "{saved}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allstar_hub_password_and_keep_linked() {
    let dir = tmpdir("hub-pw");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = format!(
        "version = 1\n[global]\ndata_dir = \"{}\"\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\naudit_file = \"{}\"\n[[system]]\nname = \"HUBPW\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\nverify_ip = false\n",
        data.display(),
        dir.join("users.toml").display(),
        dir.join("audit.log").display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (op, _) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;

    // The password is typed on the page: kept in a private file in the data folder, never in the
    // configuration, and never shown.
    let body = json!({ "node": "41001", "links": [], "allow": [], "hub": { "enabled": true, "register": false, "verify_ip": false, "password": "s3cret-node-pw", "deny": [], "links": [] } });
    let r = http(api, "PUT", "/api/v1/allstar/HUBPW", &[("Authorization", &bearer(&root))], Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("s3cret-node-pw"), "{saved}");
    let file = secret_file(&data, "allstar-HUBPW.", ".pass");
    assert!(saved.contains(&file.display().to_string()), "{saved}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "s3cret-node-pw");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let r = http(api, "GET", "/api/v1/allstar", &[("Authorization", &bearer(&root))], None).await;
    assert_eq!(r.body["systems"][0]["hub"]["password_set"].as_bool(), Some(true), "{}", r.body);
    assert!(!r.body.to_string().contains("s3cret"));
    let r = http(api, "GET", "/api/v1/config", &[("Authorization", &bearer(&root))], None).await;
    assert!(!r.body.to_string().contains("s3cret"));

    // Connect with "keep linked": saved as a permanent link, without restarting the hub.
    let (far, events) = far_node("4004").await;
    let ups = || events.lock().unwrap().iter().filter(|e| matches!(e, olu_iax2::Event::CallUp { .. })).count();
    let downs = || events.lock().unwrap().iter().filter(|e| matches!(e, olu_iax2::Event::CallDown { .. })).count();
    let link = format!("4004@{far}");
    let r = http(api, "POST", "/api/v1/allstar/HUBPW/link", &[("Authorization", &bearer(&op))], Some(json!({ "node": link, "keep": true }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let t = std::time::Instant::now();
    while ups() == 0 {
        assert!(t.elapsed() < Duration::from_secs(10), "no link to 4004");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(std::fs::read_to_string(&path).unwrap().contains(&link), "not kept");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!((ups(), downs()), (1, 0), "saving the permanent link dropped the call");

    // No longer kept: still linked.
    let r = http(api, "DELETE", "/api/v1/allstar/HUBPW/keep/4004", &[("Authorization", &bearer(&op))], None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("4004"));
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!((ups(), downs()), (1, 0), "un-keeping dropped the call");

    // Kept again, then disconnected: gone from the permanent links too.
    let r = http(api, "POST", "/api/v1/allstar/HUBPW/link", &[("Authorization", &bearer(&op))], Some(json!({ "node": link, "keep": true }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(std::fs::read_to_string(&path).unwrap().contains(&link));
    assert_eq!(http(api, "DELETE", "/api/v1/allstar/HUBPW/link/4004", &[("Authorization", &bearer(&op))], None).await.status, 200);
    let t = std::time::Instant::now();
    while downs() == 0 {
        assert!(t.elapsed() < Duration::from_secs(10), "4004 still linked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!std::fs::read_to_string(&path).unwrap().contains("4004"));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn systems_can_be_renamed() {
    let dir = tmpdir("rename");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = format!(
        "version = 1\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\naudit_file = \"{}\"\n[[system]]\nname = \"HUBA\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41001\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\n[[system]]\nname = \"HUBB\"\nmode = \"iax2\"\nprofile = \"allstar\"\nnode = \"41003\"\nlisten = \"127.0.0.1:0\"\n[system.hub]\nregister = false\n[[analog_bridge]]\nname = \"A\"\nmembers = [\"HUBA\", \"HUBB\"]\n",
        dir.join("users.toml").display(),
        dir.join("audit.log").display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (op, _) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;
    let to = |n: &str| Some(json!({ "name": n }));
    assert_eq!(http(api, "POST", "/api/v1/systems/HUBA/rename", &[("Authorization", &bearer(&op))], to("DSTAR-HUB")).await.status, 403);
    assert_eq!(http(api, "POST", "/api/v1/systems/HUBA/rename", &[("Authorization", &bearer(&root))], to("HUBB")).await.status, 422);
    assert_eq!(http(api, "POST", "/api/v1/systems/NOPE/rename", &[("Authorization", &bearer(&root))], to("X")).await.status, 422);
    let r = http(api, "POST", "/api/v1/systems/HUBA/rename", &[("Authorization", &bearer(&root))], to("DSTAR-HUB")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("name = \"DSTAR-HUB\"") && saved.contains(r#"members = ["DSTAR-HUB", "HUBB"]"#) && !saved.contains("HUBA"), "{saved}");
    let r = http(api, "GET", "/api/v1/allstar", &[("Authorization", &bearer(&root))], None).await;
    let names: Vec<&str> = r.body["systems"].as_array().unwrap().iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(names, ["DSTAR-HUB", "HUBB"], "{}", r.body);
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("rename system"), "{audit}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn openbridge_api() {
    let dir = tmpdir("obp");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = format!(
        "version = 1\n[global]\ndata_dir = \"{}\"\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\naudit_file = \"{}\"\n",
        data.display(),
        dir.join("users.toml").display(),
        dir.join("audit.log").display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (op, _) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let new = json!({ "name": "OBP-1", "port": port, "target": "198.51.100.7:62040", "network_id": 123456740u32, "passphrase": "obp-s3cret-key" });

    // Adding needs an admin, a target host:port, a network ID and (when new) a passphrase.
    assert_eq!(http(api, "POST", "/api/v1/openbridge", &[("Authorization", &bearer(&op))], Some(new.clone())).await.status, 403);
    for (k, v) in [("target", json!("nohostport")), ("network_id", json!(0)), ("passphrase", json!(""))] {
        let mut b = new.clone();
        b[k] = v;
        let r = http(api, "POST", "/api/v1/openbridge", &[("Authorization", &bearer(&root))], Some(b)).await;
        assert_eq!(r.status, 422, "{k}: {}", r.body);
    }
    let r = http(api, "POST", "/api/v1/openbridge", &[("Authorization", &bearer(&root))], Some(new.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("mode = \"openbridge\"") && saved.contains("target = \"198.51.100.7:62040\"") && saved.contains("network_id = 123456740") && saved.contains(&format!(":{port}\"")), "{saved}");
    assert!(!saved.contains("obp-s3cret-key"), "{saved}");
    assert_eq!(std::fs::read_to_string(secret_file(&data, "openbridge-OBP-1.", ".pass")).unwrap(), "obp-s3cret-key");
    assert_eq!(http(api, "POST", "/api/v1/openbridge", &[("Authorization", &bearer(&root))], Some(new.clone())).await.status, 422, "a second one by the same name");

    // Listed with its settings and state, never the passphrase.
    let r = http(api, "GET", "/api/v1/openbridge", &[("Authorization", &bearer(&op))], None).await;
    assert_eq!(r.status, 200);
    let o = &r.body["systems"][0];
    assert_eq!((o["name"].as_str(), o["target"].as_str(), o["network_id"].as_u64(), o["port"].as_u64(), o["passphrase_set"].as_bool(), o["both_slots"].as_bool()), (Some("OBP-1"), Some("198.51.100.7:62040"), Some(123456740), Some(port as u64), Some(true), Some(false)), "{}", r.body);
    assert!(!r.body.to_string().contains("s3cret"));

    // Changing settings keeps the passphrase when none is given.
    let r = http(api, "PUT", "/api/v1/openbridge/OBP-1", &[("Authorization", &bearer(&root))], Some(json!({ "port": port, "target": "203.0.113.9:62041", "network_id": 3134001u32, "both_slots": true }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("target = \"203.0.113.9:62041\"") && saved.contains("network_id = 3134001") && saved.contains("both_slots = true") && saved.contains(&secret_file(&data, "openbridge-OBP-1.", ".pass").display().to_string()), "{saved}");
    assert_eq!(http(api, "PUT", "/api/v1/openbridge/NOPE", &[("Authorization", &bearer(&root))], Some(json!({ "target": "203.0.113.9:62041", "network_id": 1 }))).await.status, 422);

    // Talkgroups it accepts: kept when left out, written to its own table, "" for any.
    let put = |acl: Value| {
        let mut b = json!({ "port": port, "target": "203.0.113.9:62041", "network_id": 3134001u32 });
        b.as_object_mut().unwrap().extend(acl.as_object().unwrap().clone());
        let auth = bearer(&root);
        async move { http(api, "PUT", "/api/v1/openbridge/OBP-1", &[("Authorization", &auth)], Some(b)).await }
    };
    let acl = || {
        let c = olu_config::Config::from_toml(&std::fs::read_to_string(&path).unwrap()).unwrap();
        c.systems.iter().find(|s| s.name == "OBP-1").unwrap().acl.clone().map(|a| (a.subscriber, a.tg_ts1, a.tg_ts2))
    };
    let mut second = new.clone();
    second["name"] = json!("OBP-2");
    second["port"] = json!(std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port());
    second["tg_ts1"] = json!("DENY:9");
    assert_eq!(http(api, "POST", "/api/v1/openbridge", &[("Authorization", &bearer(&root))], Some(second)).await.status, 200);
    let r = put(json!({ "tg_ts1": "permit: 3134, 31370-31378", "tg_ts2": "DENY:9" })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let both = Some((None, Some("PERMIT:3134,31370-31378".to_string()), Some("DENY:9".to_string())));
    assert_eq!(acl(), both);
    assert_eq!(put(json!({})).await.status, 200);
    assert_eq!(acl(), both, "kept when left out");
    for bad in ["PERMIT:", "PERMIT:abc", "3134", "PERMIT:20-10", "PERMIT:99999999"] {
        let r = put(json!({ "tg_ts1": bad })).await;
        assert_eq!(r.status, 422, "{bad}: {}", r.body);
    }
    assert_eq!(acl(), both, "a refused change leaves the file alone");
    let r = http(api, "GET", "/api/v1/openbridge", &[("Authorization", &bearer(&op))], None).await;
    assert_eq!((&r.body["systems"][0]["tg_ts1"], &r.body["systems"][1]["tg_ts1"]), (&json!("PERMIT:3134,31370-31378"), &json!("DENY:9")), "{}", r.body);
    assert_eq!(put(json!({ "tg_ts1": "", "tg_ts2": "PERMIT:ALL" })).await.status, 200);
    assert_eq!(acl(), None);

    // Removed.
    assert_eq!(http(api, "DELETE", "/api/v1/openbridge/OBP-1", &[("Authorization", &bearer(&root))], None).await.status, 200);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("OBP-1"));
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("add OpenBridge") && audit.contains("change OpenBridge") && audit.contains("remove an OpenBridge"), "{audit}");
    h.stop().await;
}

#[tokio::test]
async fn ipsc_api() {
    let dir = tmpdir("ipsc");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let text = format!(
        "version = 1\n[global]\ndata_dir = \"{}\"\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{}\"\naudit_file = \"{}\"\n",
        data.display(),
        dir.join("users.toml").display(),
        dir.join("audit.log").display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("op", Role::Operator, "operator password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (op, _) = login(api, "op", "operator password").await;
    let (root, _) = login(api, "root", "admin password 1").await;
    let free = || std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (pport, mport) = (free(), free());
    let peer = json!({ "name": "CB-1", "role": "peer", "port": pport, "master": "198.51.100.7:50000", "peer_id": 312999u32, "key": "1A2B3C" });

    // Adding needs an admin and sound settings.
    assert_eq!(http(api, "POST", "/api/v1/ipsc", &[("Authorization", &bearer(&op))], Some(peer.clone())).await.status, 403);
    for (k, v) in [("master", json!("nohostport")), ("peer_id", json!(0)), ("key", json!("not hex")), ("role", json!("relay")), ("slots", json!("3"))] {
        let mut b = peer.clone();
        b[k] = v;
        let r = http(api, "POST", "/api/v1/ipsc", &[("Authorization", &bearer(&root))], Some(b)).await;
        assert_eq!(r.status, 422, "{k}: {}", r.body);
    }
    let r = http(api, "POST", "/api/v1/ipsc", &[("Authorization", &bearer(&root))], Some(peer.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("mode = \"ipsc-peer\"") && saved.contains("master = \"198.51.100.7:50000\"") && saved.contains("peer_id = 312999") && saved.contains(&format!(":{pport}\"")), "{saved}");
    assert!(!saved.contains("1A2B3C"), "{saved}");
    assert_eq!(std::fs::read_to_string(secret_file(&data, "ipsc-CB-1.", ".key")).unwrap(), "1A2B3C");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(secret_file(&data, "ipsc-CB-1.", ".key")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(http(api, "POST", "/api/v1/ipsc", &[("Authorization", &bearer(&root))], Some(peer.clone())).await.status, 422, "a second one by the same name");

    // A master, without a key.
    let master = json!({ "name": "IM-1", "role": "master", "port": mport, "peer_id": 312998u32, "max_peers": 5, "allowed_peers": [1, 2] });
    let r = http(api, "POST", "/api/v1/ipsc", &[("Authorization", &bearer(&root))], Some(master)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("mode = \"ipsc-master\"") && saved.contains("max_peers = 5") && saved.contains("allowed_peers = [1, 2]"), "{saved}");

    // Listed with settings, state and members; never the key.
    let r = http(api, "GET", "/api/v1/ipsc", &[("Authorization", &bearer(&op))], None).await;
    assert_eq!(r.status, 200);
    let list = r.body["systems"].as_array().unwrap();
    let cb = list.iter().find(|s| s["name"] == "CB-1").unwrap();
    assert_eq!((cb["role"].as_str(), cb["master"].as_str(), cb["peer_id"].as_u64(), cb["port"].as_u64(), cb["key_set"].as_bool(), cb["slots"].as_str()), (Some("peer"), Some("198.51.100.7:50000"), Some(312999), Some(pport as u64), Some(true), Some("both")), "{}", r.body);
    assert!(cb["members"].is_array());
    let im = list.iter().find(|s| s["name"] == "IM-1").unwrap();
    assert_eq!((im["role"].as_str(), im["key_set"].as_bool(), im["max_peers"].as_u64()), (Some("master"), Some(false), Some(5)), "{}", r.body);
    assert!(!r.body.to_string().contains("1A2B3C"));

    // Changing settings keeps the key unless told to drop it.
    let r = http(api, "PUT", "/api/v1/ipsc/CB-1", &[("Authorization", &bearer(&root))], Some(json!({ "role": "peer", "port": pport, "master": "203.0.113.9:50000", "peer_id": 312999u32, "slots": "2" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("master = \"203.0.113.9:50000\"") && saved.contains("slots = \"2\"") && saved.contains(&secret_file(&data, "ipsc-CB-1.", ".key").display().to_string()), "{saved}");
    let r = http(api, "PUT", "/api/v1/ipsc/CB-1", &[("Authorization", &bearer(&root))], Some(json!({ "role": "peer", "master": "203.0.113.9:50000", "peer_id": 312999u32, "no_key": true }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("ipsc-CB-1."));
    assert_eq!(http(api, "PUT", "/api/v1/ipsc/IM-1", &[("Authorization", &bearer(&root))], Some(json!({ "role": "peer", "master": "203.0.113.9:50000", "peer_id": 1 }))).await.status, 422, "the role does not change");
    assert_eq!(http(api, "PUT", "/api/v1/ipsc/NOPE", &[("Authorization", &bearer(&root))], Some(json!({ "role": "peer", "master": "h:1", "peer_id": 1 }))).await.status, 422);

    // Removed.
    assert_eq!(http(api, "DELETE", "/api/v1/ipsc/CB-1", &[("Authorization", &bearer(&root))], None).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/ipsc/IM-1", &[("Authorization", &bearer(&root))], None).await.status, 200);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("CB-1"));
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("add IPSC") && audit.contains("change IPSC") && audit.contains("remove an IPSC"), "{audit}");
    h.stop().await;
}

/// A server with the three kinds of user and an EchoLink node (or none); the EchoLink ports are
/// ephemeral and its directory is a closed loopback port.
async fn echolink_server(name: &str, node: Option<&str>) -> (olud::Handle, SocketAddr, PathBuf, [String; 3]) {
    echolink_server_at(name, node, "127.0.0.1:1").await
}

/// A directory server on loopback: `OK` to logins, a small fixed list to list requests.
fn fake_directory() -> String {
    use std::io::{Read, Write};
    const LIST: &[u8] = b"@@@\n3:1\nN0ABC-L\n.Link [ON 10:00]\n4001\n192.0.2.11\nN0ABC\n.Pat [BUSY 10:01]\n4002\n192.0.2.12\nW1XYZ\n.somewhere\n4003\n192.0.2.13\n+++\n";
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            c.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = [0u8; 1024];
            let n = c.read(&mut buf).unwrap_or(0);
            match buf[..n].first() {
                Some(b'l') => {
                    let _ = c.write_all(b"OK");
                }
                Some(b'F') => {
                    let _ = c.write_all(LIST);
                }
                _ => {}
            }
        }
    });
    addr
}

async fn echolink_server_at(name: &str, node: Option<&str>, directory: &str) -> (olud::Handle, SocketAddr, PathBuf, [String; 3]) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| std::env::set_var("OLU_TEST_ECHOLINK_PORTS", "1"));
    let dir = tmpdir(name);
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let el = match node {
        Some(n) => {
            std::fs::write(dir.join(format!("echolink-{n}.pass")), "first-pw").unwrap();
            format!("[[system]]\nname = \"{n}\"\nmode = \"echolink\"\nlisten = \"127.0.0.1:5198\"\ncallsign = \"KC0OLU-R\"\npassphrase_file = \"{}/echolink-{n}.pass\"\nservers = [\"{directory}\"]\n", dir.display())
        }
        None => String::new(),
    };
    let text = format!(
        "version = 1\n[global]\ndata_dir = \"{d}\"\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{d}/users.toml\"\naudit_file = \"{d}/audit.log\"\n[[system]]\nname = \"REF\"\nmode = \"m17-reflector\"\nlisten = \"127.0.0.1:0\"\ncallsign = \"M17-OLU\"\nmodules = \"ABC\"\n{el}",
        d = dir.display()
    );
    std::fs::write(&path, text).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", Role::Admin, "admin password 1").unwrap();
    auth.add_user("viewer", Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (root, _) = login(api, "root", "admin password 1").await;
    let (viewer, _) = login(api, "viewer", "readonly password").await;
    (h, api, dir, [bearer(&root), bearer(&viewer), String::new()])
}

/// Waits until the EchoLink node is running (it reports its directory login).
async fn echolink_up(api: SocketAddr, auth: &str) {
    let t = std::time::Instant::now();
    while http(api, "GET", "/api/v1/echolink", &[("Authorization", auth)], None).await.body["status"]["login"].is_null() {
        assert!(t.elapsed() < Duration::from_secs(10), "the EchoLink node did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn echolink_settings_round_trip_without_the_password() {
    let (h, api, dir, [root, viewer, _]) = echolink_server("el-settings", None).await;
    let (root, viewer) = ([("Authorization", root.as_str())], [("Authorization", viewer.as_str())]);
    assert_eq!(http(api, "GET", "/api/v1/echolink", &viewer, None).await.body["system"], Value::Null);
    let body = json!({ "name": "EL", "callsign": "KC0OLU-R", "sysop_name": "Op", "location": "Nowhere", "email": "a@b.c", "max_stations": 5, "allow": ["K1ABC"], "deny": ["W9XYZ"], "links": ["N1ABC-L"],
        "welcome": "hello", "servers": ["127.0.0.1:1"], "rtcp_timeout": 7, "password": "pw" });
    let r = http(api, "POST", "/api/v1/echolink", &root, Some(body.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.to_string().contains("\"pw\""));
    // A second EchoLink system is refused.
    assert_eq!(http(api, "POST", "/api/v1/echolink", &root, Some(json!({ "name": "EL2", "callsign": "N0CALL-L", "password": "x" }))).await.status, 422);
    let r = http(api, "GET", "/api/v1/echolink", &viewer, None).await;
    assert_eq!(r.status, 200);
    let s = &r.body["system"];
    assert_eq!((s["name"].as_str(), s["callsign"].as_str(), s["max_stations"].as_u64(), s["rtcp_timeout"].as_u64(), s["password_set"].as_bool()), (Some("EL"), Some("KC0OLU-R"), Some(5), Some(7), Some(true)), "{s}");
    assert_eq!((&s["allow"], &s["deny"], &s["links"], &s["servers"], s["welcome"].as_str()), (&json!(["K1ABC"]), &json!(["W9XYZ"]), &json!(["N1ABC-L"]), &json!(["127.0.0.1:1"]), Some("hello")));
    let all = serde_json::to_string(&r.body).unwrap() + &r.headers;
    assert!(!all.contains("\"pw\"") && !all.contains("password\":\"") && !all.contains(&dir.display().to_string()), "{all}");
    let pass = secret_file(&dir, "echolink-EL.", ".pass");
    assert_eq!(std::fs::read_to_string(&pass).unwrap(), "pw");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&pass).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // A change without a password keeps it.
    let mut b2 = body.clone();
    b2["password"] = Value::Null;
    b2["welcome"] = json!("bye");
    assert_eq!(http(api, "PUT", "/api/v1/echolink/EL", &root, Some(b2)).await.status, 200);
    let r = http(api, "GET", "/api/v1/echolink", &viewer, None).await;
    assert_eq!((r.body["system"]["welcome"].as_str(), r.body["system"]["password_set"].as_bool()), (Some("bye"), Some(true)));
    assert_eq!(std::fs::read_to_string(&pass).unwrap(), "pw");
    // A bad callsign is refused and leaves the password alone.
    let mut b3 = body.clone();
    b3["callsign"] = json!("no");
    b3["password"] = json!("other");
    assert_eq!(http(api, "PUT", "/api/v1/echolink/EL", &root, Some(b3)).await.status, 422);
    assert_eq!(std::fs::read_to_string(&pass).unwrap(), "pw");
    // The name in the path is checked like a new system's (it names the password file).
    let r = http(api, "PUT", "/api/v1/echolink/..%2Fescape", &root, Some(body.clone())).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.to_string().contains("letters, digits"), "{}", r.body);
    assert!(!dir.join("escape.pass").exists() && !dir.parent().unwrap().join("escape.pass").exists());
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("EchoLink") && !audit.contains("pw\n"), "{audit}");
    assert_eq!(http(api, "DELETE", "/api/v1/echolink/EL", &root, None).await.status, 200);
    assert_eq!(http(api, "GET", "/api/v1/echolink", &viewer, None).await.body["system"], Value::Null);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readonly_users_cannot_change_echolink() {
    let (h, api, _dir, [root, viewer, _]) = echolink_server("el-readonly", Some("EL1")).await;
    echolink_up(api, &root).await;
    let v = [("Authorization", viewer.as_str())];
    let body = json!({ "name": "EL1", "callsign": "KC0OLU-R" });
    assert_eq!(http(api, "GET", "/api/v1/echolink", &v, None).await.status, 200);
    assert_eq!(http(api, "POST", "/api/v1/echolink", &v, Some(body.clone())).await.status, 403);
    assert_eq!(http(api, "PUT", "/api/v1/echolink/EL1", &v, Some(body)).await.status, 403);
    assert_eq!(http(api, "DELETE", "/api/v1/echolink/EL1", &v, None).await.status, 403);
    assert_eq!(http(api, "POST", "/api/v1/echolink/EL1/connect", &v, Some(json!({ "target": "1234", "keep": false }))).await.status, 403);
    assert_eq!(http(api, "DELETE", "/api/v1/echolink/EL1/station/N0CALL", &v, None).await.status, 403);
    assert_eq!(http(api, "DELETE", "/api/v1/echolink/EL1/keep/N0CALL-L", &v, None).await.status, 403);
    // The admin can; a running node is needed for it, and an unknown one is 404.
    let r = [("Authorization", root.as_str())];
    assert_eq!(http(api, "POST", "/api/v1/echolink/NOPE/connect", &r, Some(json!({ "target": "1234", "keep": false }))).await.status, 404);
    let c = http(api, "POST", "/api/v1/echolink/EL1/connect", &r, Some(json!({ "target": "1234", "keep": false }))).await;
    assert_eq!(c.status, 200, "{}", c.body);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn echolink_directory_search_has_roles_and_no_addresses() {
    let (h, api, _dir, [root, viewer, _]) = echolink_server_at("el-search", Some("EL5"), &fake_directory()).await;
    echolink_up(api, &root).await;
    let (r, v) = ([("Authorization", root.as_str())], [("Authorization", viewer.as_str())]);
    let t = std::time::Instant::now();
    let found = loop {
        let f = http(api, "GET", "/api/v1/echolink/EL5/directory?q=n0abc", &r, None).await;
        if f.status == 200 {
            break f;
        }
        assert!(f.status == 503 && t.elapsed() < Duration::from_secs(10), "{} {}", f.status, f.body);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let res = found.body["results"].as_array().unwrap();
    assert_eq!(found.body["total"], 2);
    assert_eq!((res[0]["callsign"].as_str(), res[0]["node"].as_u64(), res[0]["kind"].as_str(), res[0]["online"].as_bool(), res[0]["busy"].as_bool()), (Some("N0ABC"), Some(4002), Some("station"), Some(true), Some(true)), "{}", found.body);
    assert_eq!((res[1]["callsign"].as_str(), res[1]["kind"].as_str(), res[1]["busy"].as_bool()), (Some("N0ABC-L"), Some("link"), Some(false)));
    assert_eq!(res[1]["description"], "Link [ON 10:00]");
    let all = found.body.to_string();
    assert!(!all.contains("192.0.2") && !all.contains("\"ip\"") && !all.contains("addr"), "{all}");
    assert_eq!(http(api, "GET", "/api/v1/echolink/EL5/directory?q=4003", &r, None).await.body["results"][0]["online"], Value::Null);
    assert_eq!(http(api, "GET", "/api/v1/echolink/EL5/directory?q=n", &r, None).await.body, json!({ "results": [], "total": 0 }));
    assert_eq!(http(api, "GET", "/api/v1/echolink/EL5/directory?q=n0&limit=1", &r, None).await.body["results"].as_array().unwrap().len(), 1);
    assert_eq!(http(api, "GET", "/api/v1/echolink/EL5/directory?q=n0abc", &v, None).await.status, 403);
    assert_eq!(http(api, "GET", "/api/v1/echolink/EL5/directory?q=n0abc", &[], None).await.status, 401);
    assert_eq!(http(api, "GET", "/api/v1/echolink/NOPE/directory?q=n0abc", &r, None).await.status, 404);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn echolink_directory_search_before_a_list_is_503() {
    let (h, api, _dir, [root, _, _]) = echolink_server("el-nolist", Some("EL6")).await;
    echolink_up(api, &root).await;
    let r = http(api, "GET", "/api/v1/echolink/EL6/directory?q=n0abc", &[("Authorization", root.as_str())], None).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.body["error"].is_string());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_is_refused_for_a_personal_station() {
    let (h, api, dir, [root, _, _]) = echolink_server("el-keep", Some("EL2")).await;
    echolink_up(api, &root).await;
    let r = [("Authorization", root.as_str())];
    let c = |t: &str, keep: bool| http(api, "POST", "/api/v1/echolink/EL2/connect", &r, Some(json!({ "target": t, "keep": keep })));
    assert_eq!(c("N0CALL", true).await.status, 400);
    assert_eq!(c("1234", true).await.status, 400, "a node number cannot be kept");
    assert_eq!(c("N0CALL", false).await.status, 200);
    // A node can: kept in the configuration, and dropped again.
    let k = c("N0CALL-L", true).await;
    assert_eq!(k.status, 200, "{}", k.body);
    assert!(std::fs::read_to_string(dir.join("olu.toml")).unwrap().contains("N0CALL-L"));
    assert_eq!(http(api, "DELETE", "/api/v1/echolink/EL2/keep/N0CALL-L", &r, None).await.status, 200);
    assert!(!std::fs::read_to_string(dir.join("olu.toml")).unwrap().contains("N0CALL-L"));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kept_links_must_be_nodes_or_conferences() {
    let (h, api, dir, [root, _, _]) = echolink_server("el-links", None).await;
    let r = [("Authorization", root.as_str())];
    let body = |links: Value| json!({ "name": "EL4", "callsign": "KC0OLU-R", "servers": ["127.0.0.1:1"], "password": "pw", "links": links });
    let before = std::fs::read_to_string(dir.join("olu.toml")).unwrap();
    for bad in [json!(["N0CALL"]), json!(["1234"]), json!(["N1ABC-L", "N0CALL"])] {
        assert_eq!(http(api, "POST", "/api/v1/echolink", &r, Some(body(bad))).await.status, 400);
    }
    assert_eq!(std::fs::read_to_string(dir.join("olu.toml")).unwrap(), before, "a refused create leaves the configuration alone");
    assert!(!std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("echolink-EL4")), "and no password file");
    let ok = http(api, "POST", "/api/v1/echolink", &r, Some(body(json!(["N1ABC-L", "*TEST*"])))).await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let saved = std::fs::read_to_string(dir.join("olu.toml")).unwrap();
    for bad in [json!(["N0CALL"]), json!(["1234"])] {
        let mut b = body(bad);
        b["password"] = Value::Null;
        assert_eq!(http(api, "PUT", "/api/v1/echolink/EL4", &r, Some(b)).await.status, 400);
    }
    assert_eq!(std::fs::read_to_string(dir.join("olu.toml")).unwrap(), saved, "a refused change leaves the configuration alone");
    let mut b = body(json!(["N2DEF-R"]));
    b["password"] = Value::Null;
    assert_eq!(http(api, "PUT", "/api/v1/echolink/EL4", &r, Some(b)).await.status, 200);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_links_only_change_does_not_restart_the_node() {
    let (h, api, _dir, [root, _, _]) = echolink_server("el-norestart", Some("EL3")).await;
    echolink_up(api, &root).await;
    let r = [("Authorization", root.as_str())];
    let status = || async { http(api, "GET", "/api/v1/echolink", &r, None).await.body };
    let first = status().await;
    let socket = first["status"]["control_listen"].as_str().unwrap().to_string();
    let put = |links: Value, welcome: &str| http(api, "PUT", "/api/v1/echolink/EL3", &r, Some(json!({ "callsign": "KC0OLU-R", "servers": ["127.0.0.1:1"], "links": links, "welcome": welcome })));
    // Only the kept links change: the running node takes them, on the same socket.
    assert_eq!(put(json!(["N1ABC-L"]), "").await.status, 200);
    let t = std::time::Instant::now();
    loop {
        let s = status().await;
        if s["status"]["links"] == json!(["N1ABC-L"]) {
            assert_eq!(s["status"]["control_listen"].as_str(), Some(socket.as_str()), "the node was restarted");
            assert_eq!(s["system"]["links"], json!(["N1ABC-L"]));
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "the new link was not applied: {s}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Any other setting does restart it (a new socket), which shows the check above can fail.
    assert_eq!(put(json!(["N1ABC-L"]), "changed").await.status, 200);
    let t = std::time::Instant::now();
    loop {
        let s = status().await;
        if s["status"]["control_listen"].as_str().is_some_and(|c| c != socket) {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "a welcome change did not restart the node");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    h.stop().await;
}

async fn rpc(api: SocketAddr, auth: Option<&str>, method: &str, params: Value) -> Resp {
    let hdr: Vec<(&str, &str)> = auth.iter().map(|a| ("Authorization", *a)).collect();
    http(api, "POST", "/mcp", &hdr, Some(json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }))).await
}

/// A tool's answer: Ok(structured) or Err(message).
async fn tool(api: SocketAddr, auth: Option<&str>, name: &str, args: Value) -> Result<Value, String> {
    let r = rpc(api, auth, "tools/call", json!({ "name": name, "arguments": args })).await;
    assert_eq!(r.status, 200, "{name}: {}", r.body);
    let v = &r.body["result"];
    assert!(v.is_object(), "{name}: {}", r.body);
    if v["isError"] == true { Err(v["content"][0]["text"].as_str().unwrap().to_string()) } else { Ok(v["structuredContent"].clone()) }
}

/// The MCP server: looking up as a guest (no addresses), an MCP token that opens nothing else,
/// the editing switch, items read-only until marked, and each kind of change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_reads_for_guests_and_edits_what_is_marked() {
    let dir = tmpdir("mcp");
    let path = dir.join("olu.toml");
    let api_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let rule = |sys: &str, tg: u32| format!("[[bridge.rule]]\nsystem = \"{sys}\"\nts = 2\ntgid = {tg}\nactive = false\ntimeout_secs = 900\ntimer_type = \"ON\"\non = [{tg}]\noff = [4000]\n");
    let cfg = format!(
        "version = 1\n# Kept.\n[api]\nlisten = \"127.0.0.1:{api_port}\"\nusers_file = \"{users}\"\naudit_file = \"{audit}\"\npublic_dashboard = true\n\n[global]\ndata_dir = \"{data}\"\n\n[[system]]\nname = \"M1\"\nmode = \"master\"\nlisten = \"127.0.0.1:0\"\npassphrase = \"master-secret\"\n\n[[system]]\nname = \"OBP\"\nmode = \"openbridge\"\nlisten = \"127.0.0.1:0\"\ntarget = \"192.0.2.44:62040\"\nnetwork_id = 3100\npassphrase = \"bridge-secret\"\n\n[[bridge]]\nname = \"Club net\"\n{a}\n[[bridge]]\nname = \"Private\"\n{b}",
        users = dir.join("users.toml").display(), audit = dir.join("audit.log").display(), data = dir.display(), a = rule("M1", 3100), b = rule("M1", 3999)
    );
    std::fs::write(&path, cfg).unwrap();
    let auth = Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("admin", Role::Admin, "admin password").unwrap();
    drop(auth);
    let h = olud::run(&path).await.unwrap();
    let api = h.api_addr.unwrap();
    let (tok, cookie) = login(api, "admin", "admin password").await;
    let a = bearer(&tok);
    let admin = [("Authorization", a.as_str())];
    let put = |body: Value| http(api, "PUT", "/api/v1/mcp", &admin, Some(body));

    // Off until switched on, and the page is for admins.
    assert_eq!(rpc(api, None, "ping", json!({})).await.status, 404);
    assert_eq!(http(api, "GET", "/api/v1/mcp", &[], None).await.status, 401);
    let r = put(json!({ "enabled": true })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["restarted"], Value::Null, "nothing restarts: {}", r.body);

    // The protocol, as a guest.
    let r = rpc(api, None, "initialize", json!({ "protocolVersion": "2025-06-18" })).await;
    assert_eq!(r.body["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(rpc(api, None, "initialize", json!({ "protocolVersion": "1999-01-01" })).await.body["result"]["protocolVersion"], "2025-11-25");
    let r = http(api, "POST", "/mcp", &[], Some(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))).await;
    assert_eq!(r.status, 202);
    assert_eq!(http(api, "GET", "/mcp", &[], None).await.status, 405);
    // A browser is sent to the page that explains it.
    let r = http(api, "GET", "/mcp", &[("Accept", "text/html,*/*")], None).await;
    assert!(r.status == 303 && r.headers.contains("/#/mcp-guide"), "{}", r.headers);
    assert_eq!(rpc(api, None, "nope", json!({})).await.body["error"]["code"], -32601);
    let r = http(api, "POST", "/mcp", &[("Origin", "https://evil.example")], Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))).await;
    assert_eq!(r.status, 403);
    let names = |v: &Value| v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let guest_tools = names(&rpc(api, None, "tools/list", json!({})).await.body);
    assert_eq!(guest_tools, ["server_info", "find_talkgroups", "radio_settings", "list_reflectors", "list_stations", "list_systems", "list_bridges"]);

    // Looking up; nothing secret in any answer.
    let f = tool(api, None, "find_talkgroups", json!({ "query": "TG 3100" })).await.unwrap();
    assert_eq!(f["found"], 1);
    assert_eq!(f["talkgroups"][0]["dmr"][0]["how"], "on demand: keying TG 3100 turns it on; it turns off 15 minutes after the last call; keying TG 4000 turns it off at once");
    let s = tool(api, None, "radio_settings", json!({ "talkgroups": ["club net", "777"], "system": "m1" })).await.unwrap();
    assert_eq!((&s["channels"][0]["slot"], &s["channels"][0]["tx_contact"], &s["not_found"]), (&json!(2), &json!(3100), &json!(["777"])));
    let l = tool(api, None, "list_stations", json!({ "system": "m1" })).await.unwrap();
    assert_eq!((&l["connected"], &l["systems"][0]["system"], &l["systems"][0]["stations"]), (&json!(0), &json!("M1"), &json!([])));
    assert!(tool(api, None, "list_stations", json!({ "system": "OBP" })).await.unwrap_err().contains("no DMR master or reflector called OBP"));
    let mut seen = String::new();
    for t in &guest_tools {
        let args = if t == "radio_settings" { json!({ "talkgroups": ["3100"] }) } else { json!({}) };
        seen += &tool(api, None, t, args).await.unwrap().to_string();
    }
    for secret in ["master-secret", "bridge-secret", "192.0.2.44", "127.0.0.1", "olu.toml", "users.toml"] {
        assert!(!seen.contains(secret), "{secret} in {seen}");
    }

    // Changes: not as a guest, not with a cookie, not with the admin's own login or API token.
    let new = json!({ "name": "Chat", "tg": 3200, "dmr": [{ "system": "M1", "slot": 1, "on_demand": true }, { "system": "OBP", "slot": 1 }] });
    assert!(tool(api, None, "save_talkgroup", new.clone()).await.unwrap_err().contains("access token"));
    let r = http(api, "POST", "/mcp", &[("Cookie", &cookie), ("X-OLU-CSRF", "1")], Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "save_talkgroup", "arguments": new } }))).await;
    assert_eq!(r.body["result"]["isError"], true, "{}", r.body);
    assert!(tool(api, Some(&a), "save_talkgroup", new.clone()).await.unwrap_err().contains("access token"));
    assert_eq!(rpc(api, Some("Bearer olt_wrong"), "ping", json!({})).await.status, 401);

    // A token for the MCP server opens nothing else.
    let r = http(api, "POST", "/api/v1/mcp/tokens", &admin, Some(json!({ "name": "friend" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let mt = r.body["token"].as_str().unwrap().to_string();
    let mb = bearer(&mt);
    let m = Some(mb.as_str());
    for p in ["/api/v1/config", "/api/v1/users", "/api/v1/talkgroups", "/api/v1/tokens", "/api/v1/mcp", "/api/v1/keys"] {
        assert_eq!(http(api, "GET", p, &[("Authorization", mb.as_str())], None).await.status, 401, "{p}");
    }
    assert_eq!(names(&rpc(api, m, "tools/list", json!({})).await.body).len(), 20);
    assert!(tool(api, m, "save_talkgroup", new.clone()).await.unwrap_err().contains("switched off"));
    assert_eq!(put(json!({ "editing": true })).await.status, 200);

    // Adding: applied, on demand as asked, and editable from then on.
    let r = tool(api, m, "save_talkgroup", new).await.unwrap();
    assert!(r["changes"].as_array().unwrap().contains(&json!("bridge Chat added")), "{r}");
    let f = tool(api, m, "find_talkgroups", json!({ "query": "Chat" })).await.unwrap();
    let t = &f["talkgroups"][0];
    assert!(t["dmr"][0]["how"].as_str().unwrap().starts_with("on demand: keying TG 3200"), "{t}");
    assert_eq!((&t["dmr"][1]["how"], &t["editable"]), (&json!("always on"), &json!(true)));

    // Read-only until marked; a partial change keeps the rest.
    let e = tool(api, m, "save_talkgroup", json!({ "name": "Club net", "tg": 3101 })).await.unwrap_err();
    assert!(e.contains("Club net is read-only"), "{e}");
    assert!(tool(api, m, "remove", json!({ "kind": "talkgroup", "name": "Private" })).await.unwrap_err().contains("read-only"));
    assert!(tool(api, m, "set_enabled", json!({ "name": "M1", "enabled": false })).await.unwrap_err().contains("read-only"));
    assert!(tool(api, m, "save_talkgroup", json!({ "name": "Sneaky", "tg": 3999, "dmr": [{ "system": "M1", "slot": 2 }] })).await.unwrap_err().contains("already used by the talkgroup Private"));
    assert_eq!(put(json!({ "marks": { "bridge/Nope": true } })).await.status, 422);
    assert_eq!(put(json!({ "marks": { "bridge/Club net": true, "system/OBP": true } })).await.status, 200);
    tool(api, m, "save_talkgroup", json!({ "name": "Club net", "tg": 3101 })).await.unwrap();
    let f = tool(api, m, "find_talkgroups", json!({ "query": "3101" })).await.unwrap();
    assert!(f["talkgroups"][0]["dmr"][0]["how"].as_str().unwrap().contains("keying TG 3101 turns it on; it turns off 15 minutes"), "{f}");

    // A reflector, joined to the talkgroup, changed, renamed (the marks follow), stopped.
    tool(api, m, "save_reflector", json!({ "name": "YSF-NEW", "kind": "ysf", "port": free_udp(), "reflector_name": "New room" })).await.unwrap();
    tool(api, m, "save_reflector", json!({ "name": "YSF-NEW", "description": "changed" })).await.unwrap();
    tool(api, m, "save_talkgroup", json!({ "name": "Club net", "others": ["YSF-NEW"] })).await.unwrap();
    assert!(tool(api, m, "save_bridge", json!({ "kind": "cross_bridge", "name": "X", "members": ["bridge:Private:3999", "YSF-NEW"] })).await.is_err());
    tool(api, m, "rename_system", json!({ "name": "YSF-NEW", "new_name": "YSF-CLUB" })).await.unwrap();
    let l = tool(api, m, "list_reflectors", json!({})).await.unwrap();
    assert_eq!((&l["reflectors"][0]["name"], &l["reflectors"][0]["editable"], &l["reflectors"][0]["description"]), (&json!("YSF-CLUB"), &json!(true), &json!("changed")));
    tool(api, m, "set_enabled", json!({ "name": "YSF-CLUB", "enabled": false })).await.unwrap();

    // Other links: only what is given changes, and passwords go to files.
    tool(api, m, "save_openbridge", json!({ "name": "OBP", "network_id": 3101 })).await.unwrap();
    tool(api, m, "save_openbridge", json!({ "name": "OBP2", "target": "192.0.2.9:62040", "network_id": 5, "passphrase": "typed-secret", "port": free_udp() })).await.unwrap();
    tool(api, m, "save_allstar", json!({ "name": "NODE", "node": "1999", "port": free_udp(), "allow": ["41002"] })).await.unwrap();
    tool(api, m, "save_allstar", json!({ "name": "NODE", "allow": ["41003"] })).await.unwrap();
    assert!(tool(api, m, "save_allstar", json!({ "name": "NODE", "password_file": "/etc/passwd" })).await.is_err());
    tool(api, m, "save_ipsc", json!({ "name": "IPSC", "role": "master", "peer_id": 9, "port": free_udp() })).await.unwrap();
    tool(api, m, "save_ipsc", json!({ "name": "IPSC", "slots": "2" })).await.unwrap();
    assert!(tool(api, m, "save_openbridge", json!({ "name": "../x", "target": "192.0.2.9:62040", "network_id": 5, "passphrase": "p" })).await.is_err());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# Kept.") && text.contains("target = \"192.0.2.44:62040\"") && text.contains("network_id = 3101") && text.contains("41003"), "{text}");
    assert!(!text.contains("typed-secret"));
    assert_eq!(std::fs::read_to_string(secret_file(&dir, "openbridge-OBP2.", ".pass")).unwrap(), "typed-secret");

    // Removing: with its places in bridges, but not out of a read-only one.
    assert_eq!(put(json!({ "marks": { "bridge/Club net": false } })).await.status, 200);
    assert!(tool(api, m, "remove", json!({ "kind": "system", "name": "YSF-CLUB" })).await.unwrap_err().contains("Club net is read-only"));
    assert_eq!(put(json!({ "marks": { "bridge/Club net": true } })).await.status, 200);
    for (kind, name) in [("system", "YSF-CLUB"), ("system", "NODE"), ("system", "OBP2"), ("system", "IPSC"), ("talkgroup", "Chat")] {
        tool(api, m, "remove", json!({ "kind": kind, "name": name })).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let r = http(api, "GET", "/api/v1/mcp", &admin, None).await.body;
    let on: Vec<&str> = r["items"].as_array().unwrap().iter().filter(|i| i["editable"] == true).map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(on, ["bridge/Club net", "system/OBP"]);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("Chat"), "no mark left behind");

    // In the audit log under the token's name; the token also works in the address; cancelled,
    // it stops at once.
    let log = http(api, "GET", "/api/v1/audit", &admin, None).await.body.to_string();
    assert!(log.contains("mcp:friend") && !log.contains("typed-secret") && !log.contains(&mt), "{log}");
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    assert_eq!(http(api, "POST", &format!("/mcp/{mt}"), &[], Some(ping.clone())).await.status, 200);
    assert_eq!(http(api, "DELETE", "/api/v1/tokens/friend", &admin, None).await.status, 200);
    assert_eq!(rpc(api, m, "ping", json!({})).await.status, 401);
    assert_eq!(http(api, "POST", &format!("/mcp/{mt}"), &[], Some(ping)).await.status, 401);
    h.stop().await;
}
