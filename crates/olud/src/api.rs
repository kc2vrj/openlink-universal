//! REST and WebSocket API, `/metrics`, and the web UI.
//!
//! Without `api.users_file` the API is read-only and open: keep it on loopback. With it, every
//! request needs a session (from `POST /api/v1/auth/login`, sent back as a cookie or a bearer
//! token) or an API token, and each action needs a role: readonly to look, operator to enable
//! or disable systems and reload, admin to change the configuration, users and tokens.
//! Requests that change something using the session cookie must carry `X-OLU-CSRF: 1`, which a
//! page on another site cannot add. The OpenAPI description is at `/api/v1/openapi.json`.

use crate::analysis;
use crate::auth::{LoginError, Principal, Role};
use crate::control::{Daemon, NewSecret};
use crate::httpguard::{HttpGuard, Https};
use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::Extension;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod mcp;

type St = Arc<Daemon>;

pub const COOKIE: &str = "olu_session";

// Keep the permit in the blocking job even if the request times out or disconnects.
static PASSWORD_CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

async fn password_slot() -> R<tokio::sync::SemaphorePermit<'static>> {
    tokio::time::timeout(Duration::from_secs(5), PASSWORD_CHECKS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| err(StatusCode::SERVICE_UNAVAILABLE, "too many password checks: try again"))
}

/// The running HTTP(S) server.
pub struct Server {
    pub addr: SocketAddr,
    handle: axum_server::Handle<SocketAddr>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    pub async fn stop(self) {
        self.handle.graceful_shutdown(Some(Duration::from_secs(2)));
        let _ = self.task.await;
    }
}

/// Bind and serve. HTTPS when `tls_cert` and `tls_key` are set.
pub async fn serve(daemon: St, cfg: &olu_config::Api) -> Result<Server> {
    let listener = std::net::TcpListener::bind(&cfg.listen).with_context(|| format!("API: binding {}", cfg.listen))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let tls = cfg.tls_cert.is_some();
    let proxies = cfg.proxies()?;
    if let Some(code) = daemon.auth.prepare_setup() {
        // The API's tracing ring is visible to read-only API tokens.
        eprintln!("OpenLink first-run setup code: {code}");
    }
    let app = router(daemon, tls).into_make_service_with_connect_info::<SocketAddr>();
    let handle = axum_server::Handle::new();
    let h = handle.clone();
    let task = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(cert), Some(key)) => {
            // ring: pure-Rust build, no C toolchain beyond cc (aws-lc-rs needs cmake). It lacks
            // post-quantum key exchange, hence the deprecation notice.
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rc = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await.with_context(|| format!("API: loading TLS certificate {cert} and key {key}"))?;
            let mut srv = axum_server::from_tcp_rustls(listener, rc)?.handle(h).map(|a| crate::httpguard::LimitAcceptor::new(a.handshake_timeout(Duration::from_secs(10)), proxies));
            limits(srv.http_builder());
            tokio::spawn(async move {
                if let Err(e) = srv.serve(app).await {
                    tracing::error!(error = %e, "API server stopped");
                }
            })
        }
        _ => {
            let mut srv = axum_server::from_tcp(listener)?.handle(h).map(|a| crate::httpguard::LimitAcceptor::new(a, proxies));
            limits(srv.http_builder());
            tokio::spawn(async move {
                if let Err(e) = srv.serve(app).await {
                    tracing::error!(error = %e, "API server stopped");
                }
            })
        }
    };
    tracing::info!(%addr, tls, "API listening");
    Ok(Server { addr, handle, task })
}

/// Header and HTTP/2 limits (the connection limits are in `httpguard::LimitAcceptor`).
fn limits(b: &mut hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor>) {
    b.http1().timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(crate::httpguard::HEADER_TIMEOUT).max_buf_size(64 * 1024);
    b.http2().timer(hyper_util::rt::TokioTimer::new()).max_concurrent_streams(64).max_header_list_size(64 * 1024).keep_alive_interval(Duration::from_secs(30));
}

/// Paths served (kept in step with `router` and checked against the OpenAPI description).
pub const PATHS: &[&str] = &[
    "/api/v1/health",
    "/api/v1/ready",
    "/api/v1/openapi.json",
    "/api/v1/public",
    "/api/v1/auth/login",
    "/api/v1/auth/logout",
    "/api/v1/auth/me",
    "/api/v1/auth/first-user",
    "/api/v1/auth/password",
    "/api/v1/systems",
    "/api/v1/systems/{name}/enabled",
    "/api/v1/lastheard",
    "/api/v1/positions",
    "/api/v1/calls/active",
    "/api/v1/bridges",
    "/api/v1/topology",
    "/api/v1/codecs",
    "/api/v1/host",
    "/api/v1/logs",
    "/api/v1/warnings",
    "/api/v1/routes/test",
    "/api/v1/events",
    "/api/v1/config",
    "/api/v1/config/check",
    "/api/v1/config/reload",
    "/api/v1/config/backups",
    "/api/v1/config/backups/{name}",
    "/api/v1/config/rollback",
    "/api/v1/config/items/{kind}/{name}",
    "/api/v1/users",
    "/api/v1/users/{name}",
    "/api/v1/tokens",
    "/api/v1/tokens/{name}",
    "/api/v1/audit",
    "/api/v1/echolink",
    "/api/v1/echolink/{name}",
    "/api/v1/echolink/{name}/connect",
    "/api/v1/echolink/{name}/station/{callsign}",
    "/api/v1/echolink/{name}/keep/{target}",
    "/api/v1/echolink/{name}/directory",
    "/api/v1/weather/lookup",
    "/api/v1/weather/pbx/trunks",
    "/api/v1/weather/{system}",
    "/api/v1/weather/{system}/test-call",
    "/api/v1/keys",
    "/api/v1/keys/{name}",
    "/api/v1/systems/{name}/rename",
    "/api/v1/openbridge",
    "/api/v1/openbridge/{name}",
    "/api/v1/ipsc",
    "/api/v1/ipsc/{name}",
    "/api/v1/reflectors",
    "/api/v1/reflectors/{name}",
    "/api/v1/allstar",
    "/api/v1/allstar/{name}",
    "/api/v1/allstar/{name}/link",
    "/api/v1/allstar/{name}/link/{node}",
    "/api/v1/allstar/{name}/keep/{node}",
    "/api/v1/talkgroups",
    "/api/v1/talkgroups/{name}",
    "/api/v1/dstar/links",
    "/api/v1/dstar/links/{name}",
    "/api/v1/dstar/reflectors",
    "/api/v1/announcements",
    "/api/v1/announcements/preview",
    "/api/v1/announcements/{id}",
    "/api/v1/announcements/{id}/play",
    "/api/v1/mcp",
    "/api/v1/mcp/tokens",
    "/mcp",
    "/mcp/{token}",
    "/metrics",
];

pub fn router(d: St, _tls: bool) -> Router {
    let guard = Arc::new(crate::httpguard::HttpGuard::new(&d.api_at_start));
    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/ready", get(ready))
        .route("/api/v1/openapi.json", get(openapi))
        .route("/api/v1/public", get(public))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/me", get(me))
        .route("/api/v1/auth/first-user", get(first_user_status).post(first_user))
        .route("/api/v1/auth/password", post(change_password))
        .route("/api/v1/systems", get(systems))
        .route("/api/v1/systems/:name/enabled", put(set_enabled))
        .route("/api/v1/systems/:name/rename", post(rename_system))
        .route("/api/v1/openbridge", get(obp_list).post(obp_add))
        .route("/api/v1/openbridge/:name", put(obp_put).delete(obp_delete))
        .route("/api/v1/ipsc", get(ipsc_list).post(ipsc_add))
        .route("/api/v1/ipsc/:name", put(ipsc_put).delete(ipsc_delete))
        .route("/api/v1/lastheard", get(last_heard))
        .route("/api/v1/positions", get(positions))
        .route("/api/v1/calls/active", get(active_calls))
        .route("/api/v1/bridges", get(bridges))
        .route("/api/v1/topology", get(topology))
        .route("/api/v1/codecs", get(codecs))
        .route("/api/v1/host", get(host))
        .route("/api/v1/logs", get(logs))
        .route("/api/v1/warnings", get(warnings))
        .route("/api/v1/routes/test", post(route_test))
        .route("/api/v1/events", get(events))
        .route("/api/v1/config", get(config_get).put(config_put))
        .route("/api/v1/config/check", post(config_check))
        .route("/api/v1/config/reload", post(config_reload))
        .route("/api/v1/config/backups", get(backups))
        .route("/api/v1/config/backups/:name", get(backup_get))
        .route("/api/v1/config/rollback", post(rollback))
        .route("/api/v1/config/items/:kind/:name", get(item_get).put(item_put).delete(item_delete))
        .route("/api/v1/users", get(users).post(user_add))
        .route("/api/v1/users/:name", axum::routing::patch(user_update).delete(user_delete))
        .route("/api/v1/tokens", get(tokens).post(token_add))
        .route("/api/v1/tokens/:name", axum::routing::delete(token_delete))
        .route("/api/v1/audit", get(audit))
        .route("/api/v1/weather/lookup", get(weather_lookup))
        .route("/api/v1/weather/pbx/trunks", get(weather_trunks))
        .route("/api/v1/reflectors", get(refl_list).post(refl_add))
        .route("/api/v1/reflectors/:name", put(refl_put).delete(refl_delete))
        .route("/api/v1/allstar", get(allstar_list).post(allstar_add))
        .route("/api/v1/allstar/:name", put(allstar_put).delete(allstar_delete))
        .route("/api/v1/allstar/:name/link", post(hub_link))
        .route("/api/v1/allstar/:name/link/:node", axum::routing::delete(hub_unlink))
        .route("/api/v1/allstar/:name/keep/:node", axum::routing::delete(hub_unkeep))
        .route("/api/v1/echolink", get(echolink_get).post(echolink_add))
        .route("/api/v1/echolink/:name", put(echolink_put).delete(echolink_delete))
        .route("/api/v1/echolink/:name/connect", post(echolink_connect))
        .route("/api/v1/echolink/:name/station/:callsign", axum::routing::delete(echolink_disconnect))
        .route("/api/v1/echolink/:name/keep/:target", axum::routing::delete(echolink_unkeep))
        .route("/api/v1/echolink/:name/directory", get(echolink_directory))
        .route("/api/v1/talkgroups", get(tg_list).post(tg_add))
        .route("/api/v1/talkgroups/:name", put(tg_put).delete(tg_delete))
        .route("/api/v1/dstar/links", get(dstar_links).post(dstar_add))
        .route("/api/v1/dstar/links/:name", put(dstar_put).delete(dstar_delete))
        .route("/api/v1/dstar/reflectors", get(dstar_search))
        .route("/api/v1/announcements", get(ann_list).post(ann_add))
        .route("/api/v1/announcements/preview", post(ann_preview))
        .route("/api/v1/announcements/:id", put(ann_put).delete(ann_delete))
        .route("/api/v1/announcements/:id/play", post(ann_play))
        .route("/api/v1/weather/:system", put(weather_put))
        .route("/api/v1/weather/:system/test-call", post(weather_test_call))
        .route("/api/v1/keys", get(keys_list).post(keys_add))
        .route("/api/v1/keys/:name", axum::routing::patch(keys_update).delete(keys_delete))
        .route("/api/v1/mcp", get(mcp::settings).put(mcp::change))
        .route("/api/v1/mcp/tokens", post(mcp::token_add))
        .route("/mcp", get(mcp::browser).post(mcp::serve))
        .route("/mcp/:token", post(mcp::serve_private))
        .route("/metrics", get(metrics))
        .merge(crate::web::router())
        .layer(DefaultBodyLimit::max(1 << 20))
        .layer(axum::middleware::from_fn_with_state(guard, crate::httpguard::front))
        .with_state(d)
}

/// An error response: `{"error": "..."}`.
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn err(code: StatusCode, m: impl Into<String>) -> ApiError {
    ApiError(code, m.into())
}

type R<T = Json<Value>> = std::result::Result<T, ApiError>;

fn bearer(h: &HeaderMap) -> Option<(String, bool)> {
    if let Some(v) = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(t) = v.strip_prefix("Bearer ") {
            return Some((t.trim().to_string(), false));
        }
    }
    let prefix = format!("{COOKIE}=");
    h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).map(str::trim).find_map(|c| c.strip_prefix(prefix.as_str())).filter(|t| !t.is_empty()).map(|t| (t.to_string(), true))
}

/// Who is calling, if anyone, and whether by cookie.
fn principal(d: &Daemon, h: &HeaderMap) -> Option<(Principal, bool)> {
    if !d.auth.enabled() {
        return Some((Principal { name: "anonymous".into(), role: Role::Readonly, via: "open" }, false));
    }
    let (t, cookie) = bearer(h)?;
    d.auth.principal(&t).map(|p| (p, cookie))
}

/// The caller, who must have at least `role`. `change`: the request changes something (a
/// cookie-authenticated request then needs the CSRF header).
fn need(d: &Daemon, h: &HeaderMap, role: Role, change: bool) -> R<Principal> {
    // Run by the MCP server for a token it checked; `mcp::permit` limits what it changes.
    if let Some(p) = mcp::editor() {
        return Ok(p);
    }
    let Some((p, cookie)) = principal(d, h) else {
        return Err(err(StatusCode::UNAUTHORIZED, "log in first"));
    };
    if change && !d.auth.enabled() {
        return Err(err(StatusCode::FORBIDDEN, "the API is read-only: set api.users_file and add a user (olud user add) to make changes"));
    }
    if p.role < role {
        return Err(err(StatusCode::FORBIDDEN, format!("needs the {role:?} role").to_lowercase()));
    }
    if change && cookie && h.get("x-olu-csrf").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(StatusCode::FORBIDDEN, "missing X-OLU-CSRF header"));
    }
    Ok(p)
}

/// A reader of the dashboard and routing data: a logged-in user (readonly or more), or, with
/// `api.public_dashboard`, anyone (`Ok(None)`: a guest, shown no addresses).
fn viewer(d: &Daemon, h: &HeaderMap) -> R<Option<Principal>> {
    match need(d, h, Role::Readonly, false) {
        Ok(p) => Ok(Some(p)),
        Err(e) if d.cur.read().expect("config").cfg.api.public_dashboard && principal(d, h).is_none() => {
            let _ = e;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// For guests: every string that is an IP address or a socket address is blanked, one inside a
/// longer text is replaced, and listening addresses dropped, so the public view shows no one's
/// address.
fn redact(v: &mut Value) {
    match v {
        Value::String(s) if is_address(s) => s.clear(),
        Value::String(s) => {
            if let Some(t) = hide_addresses(s) {
                *s = t;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        Value::Object(o) => {
            for k in ["listen", "address", "addr", "peer", "remote_addr", "local", "remote_host"] {
                if let Some(x) = o.get_mut(k) {
                    if x.is_string() {
                        *x = Value::String(String::new());
                    }
                }
            }
            o.values_mut().for_each(redact);
        }
        _ => {}
    }
}

fn is_address(s: &str) -> bool {
    s.parse::<std::net::IpAddr>().is_ok() || s.parse::<SocketAddr>().is_ok() || looks_like_host_port(s)
}

/// `s` with each address in it replaced; `None` when it has none.
fn hide_addresses(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut found = false;
    for piece in s.split_inclusive(|c: char| c.is_whitespace() || ",;()<>=\"'/|".contains(c)) {
        let word = piece.trim_end_matches(|c: char| c.is_whitespace() || ",;()<>=\"'/|".contains(c));
        // A full stop or colon may end the sentence rather than the address.
        let bare = word.trim_end_matches(['.', ':']);
        if is_address(word) || is_address(bare) {
            found = true;
            out.push_str("(address hidden)");
            out.push_str(&piece[if is_address(word) { word.len() } else { bare.len() }..]);
        } else {
            out.push_str(piece);
        }
    }
    found.then_some(out)
}

/// "host.name:1234" or "[v6]:1234".
fn looks_like_host_port(s: &str) -> bool {
    s.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.contains(' ') && h.contains('.') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn client(ci: &SocketAddr) -> String {
    ci.ip().to_string()
}

fn audit_result<T>(r: &std::result::Result<T, String>) -> &str {
    r.as_ref().err().map_or("", |s| s.as_str())
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}

/// Whether every enabled system runs and is up: 200, or 503 naming (to those who may see systems)
/// which are not. `health` only says that olud answers.
async fn ready(State(d): State<St>, h: HeaderMap) -> Response {
    let (enabled, down) = {
        let c = d.cur.read().expect("config");
        let st = d.status.read().expect("status lock");
        let on: Vec<&str> = c.cfg.systems.iter().filter(|s| s.enabled).map(|s| s.name.as_str()).collect();
        let down: Vec<String> = on.iter().filter(|n| !st.systems.get(**n).is_some_and(|s| crate::metrics::is_up(&s.state))).map(|n| n.to_string()).collect();
        (on.len(), down)
    };
    let mut v = json!({ "ready": down.is_empty(), "enabled": enabled, "up": enabled - down.len() });
    if viewer(&d, &h).is_ok() {
        v["down"] = json!(down);
    }
    let code = if down.is_empty() { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, Json(v)).into_response()
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], include_str!("openapi.json")).into_response()
}

/// Systems without addresses or peers, for the public dashboard.
fn public_systems(d: &Daemon) -> Value {
    let st = d.status.read().expect("status lock");
    Value::Array(st.systems.iter().map(|(n, s)| json!({ "name": n, "mode": s.mode, "state": s.state, "up": crate::metrics::is_up(&s.state) })).collect())
}

async fn public(State(d): State<St>, h: HeaderMap) -> R {
    let open = d.cur.read().expect("config").cfg.api.public_dashboard;
    if !open && d.auth.enabled() && principal(&d, &h).is_none() {
        return Err(err(StatusCode::NOT_FOUND, "the public dashboard is off (api.public_dashboard)"));
    }
    let lh: Vec<Value> = d.status.read().expect("status lock").last_heard.iter().take(50).map(|h| serde_json::to_value(h).unwrap_or_default()).collect();
    let mut v = json!({ "systems": public_systems(&d), "lastheard": lh });
    redact(&mut v);
    v["positions"] = json!(public_map(&d));
    Ok(Json(v))
}

/// Guests may see the map's stations (global.dprs.public_map, with api.public_dashboard).
fn public_map(d: &Daemon) -> bool {
    let c = d.cur.read().expect("config");
    c.cfg.api.public_dashboard && c.cfg.global.dprs.as_ref().is_some_and(|p| p.show_on_map && p.public_map)
}

#[derive(Deserialize)]
struct LoginReq {
    user: String,
    password: String,
}

fn session_cookie(token: &str, max_age: u64, tls: bool) -> HeaderValue {
    let secure = if tls { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}")).expect("cookie is ASCII")
}

async fn login(State(d): State<St>, ConnectInfo(ci): ConnectInfo<SocketAddr>, Extension(Https(tls)): Extension<Https>, Json(q): Json<LoginReq>) -> R<Response> {
    if !d.auth.enabled() {
        return Err(err(StatusCode::NOT_FOUND, "no users are configured (api.users_file): the API is open and read-only"));
    }
    if q.user.len() > 128 || q.password.len() > 1024 {
        return Err(err(StatusCode::BAD_REQUEST, "user or password too long"));
    }
    let slot = password_slot().await?;
    let d2 = d.clone();
    let (user, pw, ip) = (q.user.clone(), q.password, olu_core::net::canonical(ci.ip()));
    let r = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        d2.auth.login(&user, &pw, ip)
    }).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match r {
        Ok((token, p)) => {
            d.audit.record(&p.name, &client(&ci), "login", "", true, "");
            let mut resp = Json(json!({ "token": token, "user": p.name, "role": p.role, "expires_in_secs": d.auth.session_ttl().as_secs() })).into_response();
            resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&token, d.auth.session_ttl().as_secs(), tls));
            Ok(resp)
        }
        Err(LoginError::Throttled) => {
            d.audit.record(&q.user, &client(&ci), "login", "", false, "too many failures");
            Err(err(StatusCode::TOO_MANY_REQUESTS, "too many failed logins from this address: wait a few minutes"))
        }
        Err(LoginError::UserLocked) => {
            d.audit.record(&q.user, &client(&ci), "login", "", false, "user locked: too many failures");
            Err(err(StatusCode::TOO_MANY_REQUESTS, "too many failed logins for this user: wait up to 15 minutes, or use an API token"))
        }
        Err(LoginError::Bad) => {
            d.audit.record(&q.user, &client(&ci), "login", "", false, "wrong user or password");
            Err(err(StatusCode::UNAUTHORIZED, "wrong user or password"))
        }
    }
}

async fn logout(State(d): State<St>, Extension(Https(tls)): Extension<Https>, h: HeaderMap) -> R<Response> {
    let credential = bearer(&h);
    if !matches!(credential, Some((_, false))) && h.get("x-olu-csrf").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(StatusCode::FORBIDDEN, "missing X-OLU-CSRF header"));
    }
    if let Some((t, _)) = credential {
        d.auth.logout(&t);
    }
    let mut r = Json(json!({ "ok": true })).into_response();
    r.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, tls));
    Ok(r)
}

fn setup_transport(d: &Daemon, ci: SocketAddr, tls: bool) -> bool {
    tls || (d.api_at_start.trusted_proxies.is_empty() && olu_core::net::canonical(ci.ip()).is_loopback())
}

async fn first_user_status(
    State(d): State<St>,
    ConnectInfo(ci): ConnectInfo<SocketAddr>,
    Extension(Https(tls)): Extension<Https>,
) -> R {
    Ok(Json(json!({ "available": setup_transport(&d, ci, tls) && d.auth.setup_available() })))
}

#[derive(Deserialize)]
struct FirstUserReq {
    name: String,
    password: String,
    code: String,
}

async fn first_user(
    State(d): State<St>,
    ConnectInfo(ci): ConnectInfo<SocketAddr>,
    Extension(Https(tls)): Extension<Https>,
    Json(q): Json<FirstUserReq>,
) -> R<Response> {
    if !setup_transport(&d, ci, tls) {
        return Err(err(StatusCode::FORBIDDEN, "first-run setup requires HTTPS or a loopback connection"));
    }
    if q.name.len() > 64 || q.password.len() > 1024 || q.code.len() > 128 {
        return Err(err(StatusCode::BAD_REQUEST, "user, password or setup code too long"));
    }
    let d2 = d.clone();
    let name = q.name.clone();
    let result = tokio::task::spawn_blocking(move || d2.auth.create_first_admin(&q.code, &q.name, &q.password))
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let token = result
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?
        .ok_or_else(|| err(StatusCode::FORBIDDEN, "setup code is invalid or setup is complete"))?;
    d.audit.record(&name, &client(&ci), "add user", &name, true, "first user");
    let mut resp = Json(json!({ "ok": true, "user": name, "role": Role::Admin })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, session_cookie(&token, d.auth.session_ttl().as_secs(), tls));
    Ok(resp)
}

async fn me(State(d): State<St>, h: HeaderMap) -> R {
    let p = need(&d, &h, Role::Readonly, false)?;
    Ok(Json(json!({ "user": p.name, "role": p.role, "via": p.via, "auth": d.auth.enabled() })))
}

#[derive(Deserialize)]
struct PasswordReq {
    old: String,
    new: String,
}

async fn change_password(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<PasswordReq>) -> R {
    let p = need(&d, &h, Role::Readonly, true)?;
    if p.via != "session" {
        return Err(err(StatusCode::FORBIDDEN, "log in as the user to change its password"));
    }
    if q.old.len() > 1024 || q.new.len() > 1024 {
        return Err(err(StatusCode::BAD_REQUEST, "password too long"));
    }
    let slot = password_slot().await?;
    let d2 = d.clone();
    let name = p.name.clone();
    let ip = olu_core::net::canonical(ci.ip());
    let r = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        d2.auth.change_password(&name, &q.old, &q.new, ip).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    d.audit.record(&p.name, &client(&ci), "password", &p.name, r.is_ok(), audit_result(&r));
    r.map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "note": "log in again" })))
}

async fn systems(State(d): State<St>, h: HeaderMap) -> R {
    let guest = viewer(&d, &h)?.is_none();
    let mut v = json!(d.status.read().expect("status lock").systems);
    if guest {
        guest_systems(&d, &mut v);
    }
    Ok(Json(v))
}

/// System states as a guest sees them: no addresses, and no phone numbers: the calls of weather
/// areas, and the calls of systems with PBX trunks, are left out.
fn guest_systems(d: &Daemon, v: &mut Value) {
    redact(v);
    let pbx: Vec<String> = d.cur.read().expect("config").cfg.systems.iter().filter(|s| matches!(&s.mode, olu_config::Mode::Iax2 { trunks, .. } if !trunks.is_empty())).map(|s| s.name.clone()).collect();
    let Some(m) = v.as_object_mut() else { return };
    for (name, s) in m.iter_mut() {
        if pbx.contains(name) {
            s["clients"] = Value::Null;
        } else if s["mode"] == "weather" {
            for a in s["clients"].as_array_mut().into_iter().flatten() {
                if let Some(o) = a.as_object_mut() {
                    o.remove("calls");
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct EnabledReq {
    enabled: bool,
}

fn find_table<'a>(doc: &'a mut toml_edit::DocumentMut, kind: &str, name: &str) -> Option<&'a mut toml_edit::Table> {
    doc.get_mut(kind)?.as_array_of_tables_mut()?.iter_mut().find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
}

async fn set_enabled(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<EnabledReq>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let n = name.clone();
    let enabled = q.enabled;
    let r = d
        .edit(move |doc| {
            let t = find_table(doc, "system", &n).ok_or_else(|| format!("no system {n}"))?;
            t["enabled"] = toml_edit::value(enabled);
            Ok(())
        })
        .await;
    d.audit.record(&p.name, &client(&ci), if q.enabled { "enable system" } else { "disable system" }, &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn last_heard(State(d): State<St>, h: HeaderMap) -> R {
    let guest = viewer(&d, &h)?.is_none();
    let mut v = json!(d.status.read().expect("status lock").last_heard);
    if guest {
        redact(&mut v);
    }
    Ok(Json(v))
}

/// Stations for the map: for logged-in users, and for guests too with global.dprs.public_map.
/// Never for everyone who can reach an API without users.
async fn positions(State(d): State<St>, h: HeaderMap) -> R {
    if viewer(&d, &h)?.is_none() && !public_map(&d) {
        return Err(err(StatusCode::UNAUTHORIZED, "log in first"));
    }
    if !d.auth.enabled() {
        return Err(err(StatusCode::FORBIDDEN, "positions are shown to logged-in users only: set api.users_file and add a user"));
    }
    let now = crate::status::now_ms();
    let s = d.status.read().expect("status lock");
    let v: Vec<_> = s.positions.iter().filter(|p| now.saturating_sub(p.time_unix_ms) < crate::dprs::MAP_TTL_MS).collect();
    Ok(Json(json!(v)))
}

async fn active_calls(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let s = d.status.read().expect("status lock");
    // A call whose end was missed (e.g. the engine restarted) stops counting after 10 minutes.
    let now = crate::status::now_ms();
    let v: Vec<_> = s.last_heard.iter().filter(|h| h.duration_ms.is_none() && now.saturating_sub(h.time_unix_ms) < 600_000).collect();
    Ok(Json(json!(v)))
}

async fn bridges(State(d): State<St>, h: HeaderMap) -> R {
    let guest = viewer(&d, &h)?.is_none();
    let mut v = d.status.read().expect("status lock").bridges.clone();
    if guest {
        redact(&mut v);
    }
    Ok(Json(v))
}

async fn topology(State(d): State<St>, h: HeaderMap) -> R {
    let guest = viewer(&d, &h)?.is_none();
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let systems: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .map(|s| {
            let live = st.systems.get(&s.name);
            json!({
                "name": s.name,
                "mode": live.map(|l| l.mode.clone()).unwrap_or_default(),
                "family": analysis::family(s),
                "enabled": s.enabled,
                "listen": s.listen,
                "state": live.map(|l| l.state.clone()).unwrap_or_else(|| if s.enabled { "not running".into() } else { "disabled".into() }),
                "up": live.is_some_and(|l| crate::metrics::is_up(&l.state)),
            })
        })
        .collect();
    let bridges: Vec<Value> = analysis::bridge_graph(&c.cfg).into_iter().map(|(kind, name, members)| json!({ "kind": kind, "name": name, "members": members })).collect();
    let mut v = json!({ "systems": systems, "bridges": bridges });
    if guest {
        redact(&mut v);
    }
    Ok(Json(v))
}

async fn codecs(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let reg = d.cur.read().expect("config").registry.clone();
    let providers: Vec<Value> = reg
        .providers()
        .map(|p| {
            let caps: Vec<Value> = p.capabilities().iter().map(|c| json!({ "profile": c.profile.name(), "encode": c.encode, "decode": c.decode })).collect();
            json!({ "name": p.name(), "capabilities": caps, "channels": p.channels(), "device": p.device_status() })
        })
        .collect();
    let st = d.status.read().expect("status lock");
    let transcoders: Vec<Value> = st.systems.iter().filter(|(_, s)| s.mode == "transcoder").map(|(n, s)| json!({ "bridge": n.trim_start_matches("xc:"), "state": s.state, "load": s.clients })).collect();
    Ok(Json(json!({ "providers": providers, "transcoders": transcoders })))
}

async fn host(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    Ok(Json(json!(d.host.sample(d.started.elapsed().as_secs()))))
}

#[derive(Deserialize)]
struct LogsQ {
    #[serde(default)]
    since: u64,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn logs(State(d): State<St>, h: HeaderMap, Query(q): Query<LogsQ>) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let lvl = crate::logs::level_of(q.level.as_deref().unwrap_or("info"));
    let lines: Vec<crate::logs::LogLine> = crate::logs::recent(q.since, lvl, q.limit.unwrap_or(500).min(crate::logs::CAP)).iter().map(|l| (**l).clone()).collect();
    Ok(Json(json!(lines)))
}

async fn warnings(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    Ok(Json(json!(analysis::warnings(&c.cfg, &c.registry, &st, &c.restart_required))))
}

async fn route_test(State(d): State<St>, h: HeaderMap, Json(q): Json<analysis::RouteQuery>) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    analysis::route(&c.cfg, &st, &q).map(|r| Json(json!(r))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

#[derive(Deserialize)]
struct EventsQ {
    /// Accepted by earlier versions; now refused with an explanation.
    #[serde(default)]
    token: Option<serde::de::IgnoredAny>,
}

async fn events(State(d): State<St>, Extension(g): Extension<Arc<HttpGuard>>, ConnectInfo(ci): ConnectInfo<SocketAddr>, Extension(Https(tls)): Extension<Https>, h: HeaderMap, Query(q): Query<EventsQ>, ws: WebSocketUpgrade) -> R<Response> {
    // Browsers send the cookie (same origin only), other clients a header. An address ends up in
    // logs, so a token in one is refused even when it is valid.
    if q.token.is_some() {
        return Err(err(StatusCode::BAD_REQUEST, "a token in the address is not accepted, as addresses are logged: send the header Authorization: Bearer TOKEN"));
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        let scheme = if tls { "https" } else { "http" };
        let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
        let same_origin = origin.to_str().ok().zip(host).is_some_and(|(origin, host)| {
            origin.split_once("://").is_some_and(|(s, authority)| {
                s.eq_ignore_ascii_case(scheme) && authority.eq_ignore_ascii_case(host)
            })
        });
        if !same_origin {
            return Err(err(StatusCode::FORBIDDEN, "cross-origin WebSocket refused"));
        }
    }
    // A guest (public dashboard) gets calls and system states only: no logs, no addresses.
    let p = viewer(&d, &h)?;
    let token = bearer(&h).map(|(t, _)| t).filter(|_| p.is_some());
    let Some(permit) = g.event_stream(olu_core::net::canonical(ci.ip())) else {
        return Err(err(StatusCode::TOO_MANY_REQUESTS, "too many event streams open"));
    };
    Ok(ws.max_message_size(64 * 1024).on_upgrade(move |s| async move {
        event_stream(d, p, token, s).await;
        drop(permit);
    }))
}

async fn event_stream(d: St, p: Option<Principal>, token: Option<String>, mut ws: WebSocket) {
    let guest = p.is_none();
    let p = p.unwrap_or(Principal { name: "guest".into(), role: Role::Readonly, via: "public" });
    // Pinged so a quiet stream is not closed as idle, and a dead client is noticed.
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(30), Duration::from_secs(30));
    let mut bus = d.status.read().expect("status lock").bus.subscribe();
    let mut logs = crate::logs::subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let mut last_systems = Value::Null;
    let hello = json!({ "kind": "hello", "data": { "user": p.name, "role": p.role } });
    if ws.send(Message::Text(hello.to_string())).await.is_err() {
        return;
    }
    loop {
        let msg = tokio::select! {
            e = bus.recv() => match e {
                Ok(e) if e.kind == "audit" => {
                    if p.role < Role::Admin || token.as_deref().and_then(|t| d.auth.active_principal(t)).as_ref() != Some(&p) {
                        continue;
                    }
                    serde_json::to_string(&*e).unwrap_or_default()
                }
                Ok(e) if guest && !matches!(e.kind, "call_start" | "call_signal" | "call_end" | "config") => continue,
                Ok(e) if guest && e.kind == "config" => json!({ "kind": "config", "data": null }).to_string(),
                Ok(e) if guest => {
                    let mut v = serde_json::to_value(&*e).unwrap_or_default();
                    redact(&mut v);
                    v.to_string()
                }
                Ok(e) => serde_json::to_string(&*e).unwrap_or_default(),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => json!({ "kind": "lagged", "data": { "missed": n } }).to_string(),
                Err(_) => return,
            },
            l = logs.recv() => match l {
                Ok(_) if guest => continue,
                Ok(l) => json!({ "kind": "log", "data": &*l }).to_string(),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => json!({ "kind": "lagged", "data": { "missed": n } }).to_string(),
                Err(_) => return,
            },
            _ = tick.tick() => {
                // Revoked or expired: close. A guest's view ends when the public dashboard is
                // turned off.
                if guest && !d.cur.read().expect("config").cfg.api.public_dashboard {
                    let _ = ws.send(Message::Close(None)).await;
                    return;
                }
                if !guest && d.auth.enabled() && token.as_deref().and_then(|t| d.auth.active_principal(t)).as_ref() != Some(&p) {
                    let _ = ws.send(Message::Close(None)).await;
                    return;
                }
                let mut s = json!(d.status.read().expect("status lock").systems);
                if guest {
                    guest_systems(&d, &mut s);
                }
                if s == last_systems { continue; }
                last_systems = s.clone();
                json!({ "kind": "systems", "time_unix_ms": crate::status::now_ms(), "data": s }).to_string()
            },
            _ = ping.tick() => {
                if ws.send(Message::Ping(Vec::new())).await.is_err() {
                    return;
                }
                continue;
            },
            m = ws.recv() => match m {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                _ => continue,
            },
        };
        if ws.send(Message::Text(msg)).await.is_err() {
            return;
        }
    }
}

async fn config_get(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Admin, false)?;
    let c = d.cur.read().expect("config");
    Ok(Json(json!({ "path": d.path, "text": c.text, "applied_unix_ms": c.applied_unix_ms, "restart_required": c.restart_required, "writable": d.path.is_some() })))
}

#[derive(Deserialize)]
struct TextReq {
    text: String,
}

async fn config_check(State(d): State<St>, h: HeaderMap, Json(q): Json<TextReq>) -> R {
    need(&d, &h, Role::Admin, false)?;
    d.check(&q.text).map(|(_, r)| Json(json!(r))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

fn change_detail(r: &std::result::Result<crate::control::Report, String>) -> String {
    match r {
        Ok(rep) => rep.changes.join("; "),
        Err(e) => e.clone(),
    }
}

async fn config_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<TextReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let r = d.apply(&q.text, true).await;
    d.audit.record(&p.name, &client(&ci), "apply config", "", r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn config_reload(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let r = d.reload().await;
    d.audit.record(&p.name, &client(&ci), "reload config", "", r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn backups(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Admin, false)?;
    Ok(Json(json!(d.backups())))
}

async fn backup_get(State(d): State<St>, h: HeaderMap, Path(name): Path<String>) -> R {
    need(&d, &h, Role::Admin, false)?;
    d.backup_text(&name).map(|t| Json(json!({ "name": name, "text": t }))).map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

async fn rollback(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<NameReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let text = d.backup_text(&q.name).map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let r = d.apply(&text, true).await;
    d.audit.record(&p.name, &client(&ci), "rollback config", &q.name, r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// Tables that `config/items` can read and write.
pub const KINDS: [&str; 9] = ["system", "bridge", "m17_bridge", "ysf_bridge", "dstar_bridge", "nxdn_bridge", "p25_bridge", "analog_bridge", "cross_bridge"];

fn kind_ok(kind: &str) -> R<()> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(err(StatusCode::NOT_FOUND, format!("kind must be one of {}", KINDS.join(", "))))
    }
}

/// JSON object → a TOML table (via the `toml` crate's serializer).
/// Gives a table and every table under it one position in the file, so they are written
/// together, parent first.
pub(crate) fn place(t: &mut toml_edit::Table, at: usize) {
    t.set_position(at);
    for (_, item) in t.iter_mut() {
        match item {
            toml_edit::Item::Table(s) => place(s, at),
            toml_edit::Item::ArrayOfTables(a) => a.iter_mut().for_each(|s| place(s, at)),
            _ => {}
        }
    }
}

pub(crate) fn last_position(t: &toml_edit::Table) -> usize {
    let mut m = t.position().unwrap_or(0);
    for (_, item) in t.iter() {
        match item {
            toml_edit::Item::Table(s) => m = m.max(last_position(s)),
            toml_edit::Item::ArrayOfTables(a) => m = a.iter().map(last_position).fold(m, usize::max),
            _ => {}
        }
    }
    m
}

fn json_table(name: &str, mut v: Value) -> std::result::Result<toml_edit::Table, String> {
    let o = v.as_object_mut().ok_or("the body must be a JSON object")?;
    o.insert("name".into(), Value::String(name.into()));
    // Nulls have no TOML form: an absent field takes its default.
    o.retain(|_, v| !v.is_null());
    let t: toml::Table = serde_json::from_value(v).map_err(|e| format!("not representable in TOML: {e}"))?;
    let text = toml::to_string(&t).map_err(|e| e.to_string())?;
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    Ok(doc.as_table().clone())
}

async fn item_get(State(d): State<St>, h: HeaderMap, Path((kind, name)): Path<(String, String)>) -> R {
    need(&d, &h, Role::Admin, false)?;
    kind_ok(&kind)?;
    let text = d.cur.read().expect("config").text.clone();
    let v: toml::Table = toml::from_str(&text).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let found = v.get(&kind).and_then(|a| a.as_array()).and_then(|a| a.iter().find(|t| t.get("name").and_then(|n| n.as_str()) == Some(&name))).cloned();
    found.map(|t| Json(json!(t))).ok_or_else(|| err(StatusCode::NOT_FOUND, format!("no {kind} {name}")))
}

async fn item_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((kind, name)): Path<(String, String)>, Json(mut body): Json<Value>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    kind_ok(&kind)?;
    // A bridge can take a new name in the same change.
    let new = match body.as_object_mut().and_then(|o| o.remove("rename_to")) {
        None | Some(Value::Null) => None,
        Some(Value::String(_)) if kind == "system" => return Err(err(StatusCode::BAD_REQUEST, "rename a system with /api/v1/systems/{name}/rename")),
        Some(Value::String(n)) => Some(n.trim().to_string()),
        Some(_) => return Err(err(StatusCode::BAD_REQUEST, "rename_to must be text")),
    };
    let table = json_table(new.as_deref().unwrap_or(&name), body).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let (k, mut n, to) = (kind.clone(), name.clone(), new.clone());
    let r = d
        .edit(move |doc| {
            if let Some(to) = &to {
                n = crate::rename::rename_bridge(doc, &k, &n, to)?;
            }
            let mut table = table;
            if let Some(t) = find_table(doc, &k, &n) {
                // Keep it, and its [[kind.rule]] sub-tables, where it was in the file: the
                // positions it came with belong to the little document it was parsed from.
                let at = t.position().unwrap_or(0);
                place(&mut table, at);
                *t = table;
                return Ok(());
            }
            place(&mut table, last_position(doc.as_table()) + 1);
            let arr = doc.entry(&k).or_insert(toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
            arr.as_array_of_tables_mut().ok_or_else(|| format!("{k} is not a list of tables"))?.push(table);
            Ok(())
        })
        .await;
    let r = renamed(&d, &kind, &name, new.as_deref(), r);
    d.audit.record(&p.name, &client(&ci), &format!("put {kind}"), &rename_note(&name, new.as_deref()), r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// The bridges a system's members are in.
fn bridges_with(cfg: &olu_config::Config, system: &str) -> Vec<String> {
    let is = |m: &str| m == system || m.strip_prefix(system).is_some_and(|r| r.starts_with(':'));
    let mut out: Vec<String> = cfg.bridges.iter().filter(|b| b.rules.iter().any(|r| r.system == system)).map(|b| b.name.clone()).collect();
    out.extend(cfg.cross_bridges.iter().filter(|b| b.members.iter().any(|m| is(m))).map(|b| b.name.clone()));
    for list in [&cfg.m17_bridges, &cfg.ysf_bridges, &cfg.dstar_bridges, &cfg.nxdn_bridges, &cfg.p25_bridges, &cfg.analog_bridges] {
        out.extend(list.iter().filter(|b| b.members.iter().any(|m| is(m))).map(|b| b.name.clone()));
    }
    out
}

/// Built-in reflectors (M17, YSF, NXDN, P25, D-STAR) with their settings, state and linked
/// clients, and the kinds that can be added.
async fn refl_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    use olu_config::{DstarProtocol, Mode};
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let list: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .filter_map(|s| {
            let (kind, v) = match &s.mode {
                Mode::M17Reflector { callsign, modules, max_clients } => ("m17", json!({ "callsign": callsign, "modules": modules, "max_clients": max_clients })),
                Mode::YsfReflector { reflector_name, description, reflector_id, max_clients, .. } => ("ysf", json!({ "reflector_name": reflector_name, "description": description, "reflector_id": reflector_id, "max_clients": max_clients })),
                Mode::NxdnReflector { tg, max_clients } => ("nxdn", json!({ "tg": tg, "max_clients": max_clients })),
                Mode::P25Reflector { tg, max_clients } => ("p25", json!({ "tg": tg, "max_clients": max_clients })),
                Mode::DstarReflector { protocol, callsign, modules, max_clients } => (
                    match protocol {
                        DstarProtocol::Dextra => "dextra",
                        DstarProtocol::Dplus => "dplus",
                        DstarProtocol::Dcs => "dcs",
                    },
                    json!({ "callsign": callsign, "modules": modules, "max_clients": max_clients }),
                ),
                _ => return None,
            };
            let ss = st.systems.get(&s.name);
            let mut v = v;
            v["name"] = json!(s.name);
            v["kind"] = json!(kind);
            v["enabled"] = json!(s.enabled);
            v["listen"] = json!(s.listen);
            v["port"] = json!(s.listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()));
            v["state"] = json!(ss.map(|x| x.state.clone()));
            v["clients"] = ss.map(|x| x.clients.clone()).unwrap_or(Value::Null);
            v["bridges"] = json!(bridges_with(&c.cfg, &s.name));
            Some(v)
        })
        .collect();
    // The address hotspots use: this host's own (the web UI may be reached through a proxy
    // that carries no UDP). Finding the outward interface sends nothing.
    let host = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect("192.0.2.1:9").map(|_| u)).and_then(|u| u.local_addr()).map(|a| a.ip().to_string()).ok();
    Ok(Json(json!({ "reflectors": list, "kinds": crate::reflectors::KINDS, "host": host })))
}

#[derive(Deserialize)]
struct NewRefl {
    kind: String,
    #[serde(flatten)]
    v: crate::reflectors::Settings,
}

async fn refl_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<NewRefl>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let what = format!("{} {}", q.kind, q.v.name.clone().unwrap_or_default());
    if let Some(port) = q.v.port.or_else(|| crate::reflectors::KINDS.iter().find(|k| k.kind == q.kind).map(|k| k.port)) {
        let ours = d.cur.read().expect("config").cfg.systems.iter().any(|s| s.listen.rsplit(':').next() == Some(&port.to_string()));
        if !ours && !udp_free(port) {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use by another program on this host")));
        }
    }
    let r = d.edit(move |doc| crate::reflectors::add(doc, &q.kind, &q.v).map(|_| ())).await;
    d.audit.record(&p.name, &client(&ci), "add reflector", &what, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn refl_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(v): Json<crate::reflectors::Settings>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if let Some(port) = v.port {
        let ours = d.cur.read().expect("config").cfg.systems.iter().any(|s| s.listen.rsplit(':').next() == Some(&port.to_string()));
        if !ours && !udp_free(port) {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use by another program on this host")));
        }
    }
    let n = name.clone();
    let r = d.edit(move |doc| crate::reflectors::change(doc, &n, &v)).await;
    d.audit.record(&p.name, &client(&ci), "change reflector", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// Removes a system of the given family check, with its bridge memberships.
async fn remove_kind(d: St, p: Principal, ci: SocketAddr, name: String, what: &'static str, ok: fn(&olu_config::Mode) -> bool) -> R {
    let fits = d.cur.read().expect("config").cfg.systems.iter().find(|s| s.name == name).map(|s| ok(&s.mode));
    match fits {
        None => return Err(err(StatusCode::NOT_FOUND, format!("no system {name}"))),
        Some(false) => return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("{name} is not {what}"))),
        Some(true) => {}
    }
    let n = name.clone();
    let r = d.edit(move |doc| crate::reflectors::remove_system(doc, &n).map(|_| ())).await;
    d.audit.record(&p.name, &client(&ci), &format!("remove {what}"), &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn refl_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    use olu_config::Mode;
    remove_kind(d, p, ci, name, "a built-in reflector", |m| matches!(m, Mode::M17Reflector { .. } | Mode::YsfReflector { .. } | Mode::NxdnReflector { .. } | Mode::P25Reflector { .. } | Mode::DstarReflector { .. })).await
}

/// AllStar (IAX2) systems: node, port, outbound links, nodes allowed in, state and calls.
async fn allstar_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let list: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .filter_map(|s| match &s.mode {
            olu_config::Mode::Iax2 { node, calls, accepts, hub, .. } => {
                let ss = st.systems.get(&s.name);
                // Settings and live state; never the password itself.
                let hub = hub.as_ref().map(|h| {
                    json!({
                        "register": h.register,
                        "verify_ip": h.verify_ip,
                        "password_set": h.password.is_set(),
                        "password_file": h.password.passphrase_file,
                        "allow": h.allow,
                        "deny": h.deny,
                        "links": h.links,
                        "registration": crate::aslreg::state(&s.name),
                        "nodes": ss.map(|x| x.hub.get("nodes").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null),
                        "bridge_keyed": ss.map(|x| x.hub.get("bridge_keyed").cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null),
                    })
                });
                Some(json!({
                    "name": s.name,
                    "enabled": s.enabled,
                    "node": node,
                    "nodes": s.mode.iax2_nodes(),
                    "listen": s.listen,
                    "port": s.listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()),
                    "links": calls.iter().filter(|c| !c.to.is_empty()).map(|c| json!({ "node": c.exten, "to": c.to })).collect::<Vec<_>>(),
                    "allow": accepts.iter().find(|a| &a.exten == node).map(|a| a.from.clone()).unwrap_or_default(),
                    "state": ss.map(|x| x.state.clone()),
                    "clients": ss.map(|x| x.clients.clone()).unwrap_or(Value::Null),
                    "bridges": bridges_with(&c.cfg, &s.name),
                    "hub": hub,
                }))
            }
            _ => None,
        })
        .collect();
    Ok(Json(json!({ "systems": list })))
}

#[derive(Deserialize)]
struct NewAllstar {
    name: String,
    #[serde(flatten)]
    a: crate::reflectors::Allstar,
}

async fn allstar_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<NewAllstar>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let name = q.name.trim().to_string();
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "a name of letters, digits, - and _"));
    }
    let port = q.a.port.unwrap_or(4569);
    if !udp_free(port) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host; give another")));
    }
    let mut q = q;
    let secret = new_hub_password(&d, &name, &mut q.a)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::reflectors::put_allstar(doc, &n, &q.a, true)).await;
    d.audit.record(&p.name, &client(&ci), "add AllStar node", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

#[derive(Deserialize)]
struct HubLink {
    /// A node number, or `NODE@host:port` for a node the network's lookup does not know.
    node: String,
    /// Also keep it linked (a permanent link, saved in the configuration).
    #[serde(default)]
    keep: bool,
}

/// A hub password typed on the page: to be kept in a file in the data folder (or beside the
/// configuration), and the hub pointed at that file.
fn new_hub_password(d: &St, name: &str, a: &mut crate::reflectors::Allstar) -> std::result::Result<Option<NewSecret>, ApiError> {
    let Some(hub) = a.hub.as_mut() else { return Ok(None) };
    let Some(pw) = hub.password.take().filter(|p| !p.is_empty()) else { return Ok(None) };
    let secret = new_secret(d, "allstar", name, pw)?;
    hub.password_file = Some(secret.path());
    Ok(Some(secret))
}

/// A secret typed on a page, for a file (mode 0600) in the data folder (or beside the
/// configuration). `Daemon::edit_with` writes it, with the change that names it.
fn new_secret(d: &St, kind: &str, name: &str, secret: String) -> std::result::Result<NewSecret, ApiError> {
    if secret.len() > 128 || secret.chars().any(char::is_control) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "the password must be one line of at most 128 characters"));
    }
    let dir = d.cur.read().expect("config").cfg.global.data_dir.clone().map(std::path::PathBuf::from).or_else(|| d.path.as_ref().and_then(|p| p.parent().map(|p| p.to_path_buf())));
    let Some(dir) = dir else {
        return Err(err(StatusCode::CONFLICT, "no folder to keep the password in: set global.data_dir"));
    };
    Ok(NewSecret::new(&dir, kind, name, secret))
}

fn hub_link_ok(l: &str) -> bool {
    let num = |n: &str| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit());
    match l.split_once('@') {
        Some((n, at)) => num(n) && at.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.contains(char::is_whitespace) && p.parse::<u16>().is_ok()),
        None => num(l),
    }
}

/// Link a running hub to a node now (until unlinked or restarted).
async fn hub_link(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<HubLink>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let node = q.node.trim().to_string();
    if !hub_link_ok(&node) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a node number (or NODE@host:port for a private node)"));
    }
    let Some(ctl) = crate::hub::control(&name) else {
        return Err(err(StatusCode::NOT_FOUND, format!("{name} is not a running AllStar hub")));
    };
    let ok = ctl.send(crate::hub::HubCmd::Link(node.clone())).is_ok();
    d.audit.record(&p.name, &client(&ci), "link AllStar node", &format!("{name} {node}"), ok, if ok { "ok" } else { "the hub stopped" });
    if !ok {
        return Err(err(StatusCode::CONFLICT, format!("{name} stopped")));
    }
    if q.keep {
        // Saved as a permanent link; the running hub takes it without a restart.
        let (n, l) = (name.clone(), node.clone());
        let r = d.edit(move |doc| crate::reflectors::set_hub_link(doc, &n, &l, true)).await;
        d.audit.record(&p.name, &client(&ci), "keep AllStar node linked", &format!("{name} {node}"), r.is_ok(), audit_result(&r));
        r.map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    }
    Ok(Json(json!({ "linking": node, "kept": q.keep })))
}

async fn hub_unlink(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((name, node)): Path<(String, String)>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    if node.is_empty() || node.len() > 9 || !node.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a node number"));
    }
    let Some(ctl) = crate::hub::control(&name) else {
        return Err(err(StatusCode::NOT_FOUND, format!("{name} is not a running AllStar hub")));
    };
    let ok = ctl.send(crate::hub::HubCmd::Unlink(node.clone())).is_ok();
    d.audit.record(&p.name, &client(&ci), "unlink AllStar node", &format!("{name} {node}"), ok, if ok { "ok" } else { "the hub stopped" });
    if !ok {
        return Err(err(StatusCode::CONFLICT, format!("{name} stopped")));
    }
    // A disconnect is meant: it is not kept linked either.
    if kept(&d, &name, &node) {
        let (n, l) = (name.clone(), node.clone());
        let r = d.edit(move |doc| crate::reflectors::set_hub_link(doc, &n, &l, false)).await;
        d.audit.record(&p.name, &client(&ci), "stop keeping AllStar node linked", &format!("{name} {node}"), r.is_ok(), audit_result(&r));
        r.map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    }
    Ok(Json(json!({ "unlinked": node })))
}

fn kept(d: &St, name: &str, node: &str) -> bool {
    crate::reflectors::hub_links(&d.cur.read().expect("config").cfg, name).iter().any(|l| l.split('@').next() == Some(node))
}

/// IPSC systems: settings, state and members; never the key.
async fn ipsc_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let list: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .filter_map(|s| {
            let (role, master, peer_id, slots, max_peers, allowed) = match &s.mode {
                olu_config::Mode::IpscPeer { master, peer_id, slots, .. } => ("peer", Some(master.clone()), *peer_id, slots.clone(), None, vec![]),
                olu_config::Mode::IpscMaster { peer_id, slots, max_peers, allowed_peers, .. } => ("master", None, *peer_id, slots.clone(), Some(*max_peers), allowed_peers.clone()),
                _ => return None,
            };
            let ss = st.systems.get(&s.name);
            Some(json!({
                "name": s.name,
                "enabled": s.enabled,
                "role": role,
                "listen": s.listen,
                "port": s.listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()),
                "master": master,
                "peer_id": peer_id,
                "slots": slots,
                "max_peers": max_peers,
                "allowed_peers": allowed,
                "key_set": s.secret.is_set(),
                "state": ss.map(|x| x.state.clone()),
                "members": ss.map(|x| x.peers.clone()).unwrap_or_default(),
                "rx_packets": ss.map(|x| x.rx_packets),
                "tx_packets": ss.map(|x| x.tx_packets),
                "talkgroups": bridges_with(&c.cfg, &s.name),
            }))
        })
        .collect();
    Ok(Json(json!({ "systems": list })))
}

#[derive(Deserialize)]
struct NewIpsc {
    name: String,
    #[serde(flatten)]
    o: crate::ipsc::Ipsc,
}

/// The key typed on the page, to be kept in a file.
fn new_ipsc_key(d: &St, name: &str, o: &mut crate::ipsc::Ipsc) -> std::result::Result<Option<NewSecret>, ApiError> {
    o.check().map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let Some(k) = o.key.take().filter(|k| !k.is_empty()) else { return Ok(None) };
    if o.no_key {
        return Ok(None);
    }
    let secret = new_secret(d, "ipsc", name, k)?;
    o.key_file = Some(secret.path());
    Ok(Some(secret))
}

async fn ipsc_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(mut q): Json<NewIpsc>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let name = q.name.trim().to_string();
    if !crate::rename::name_ok(&name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "a name of letters, digits, - and _"));
    }
    if d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("there is already a system called {name}")));
    }
    let port = q.o.port.unwrap_or(if q.o.role == "master" { 50000 } else { 50001 });
    if !udp_free(port) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host; give another")));
    }
    let secret = new_ipsc_key(&d, &name, &mut q.o)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::ipsc::put(doc, &n, &q.o, true)).await;
    d.audit.record(&p.name, &client(&ci), "add IPSC", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn ipsc_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(mut o): Json<crate::ipsc::Ipsc>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if let Some(port) = o.port {
        let mine = d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name && s.listen.rsplit(':').next() == Some(&port.to_string()));
        if !mine && !udp_free(port) {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host")));
        }
    }
    let secret = new_ipsc_key(&d, &name, &mut o)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::ipsc::put(doc, &n, &o, false)).await;
    d.audit.record(&p.name, &client(&ci), "change IPSC", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn ipsc_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    remove_kind(d, p, ci, name, "an IPSC", |m| matches!(m, olu_config::Mode::IpscPeer { .. } | olu_config::Mode::IpscMaster { .. })).await
}

/// OpenBridge systems: settings and state; never the passphrase.
async fn obp_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let list: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .filter_map(|s| match &s.mode {
            olu_config::Mode::Openbridge { network_id, target, both_slots } => {
                let ss = st.systems.get(&s.name);
                Some(json!({
                    "name": s.name,
                    "enabled": s.enabled,
                    "listen": s.listen,
                    "port": s.listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()),
                    "target": target,
                    "network_id": network_id,
                    "both_slots": both_slots,
                    "passphrase_set": s.secret.is_set(),
                    "state": ss.map(|x| x.state.clone()),
                    "rx_packets": ss.map(|x| x.rx_packets),
                    "tx_packets": ss.map(|x| x.tx_packets),
                    "talkgroups": bridges_with(&c.cfg, &s.name),
                    "tg_ts1": s.acl.as_ref().and_then(|a| a.tg_ts1.clone()).unwrap_or_default(),
                    "tg_ts2": s.acl.as_ref().and_then(|a| a.tg_ts2.clone()).unwrap_or_default(),
                    "refused": ss.map(|x| x.dropped_filtered),
                }))
            }
            _ => None,
        })
        .collect();
    Ok(Json(json!({ "systems": list })))
}

#[derive(Deserialize)]
struct NewObp {
    name: String,
    #[serde(flatten)]
    o: crate::openbridge::Openbridge,
}

/// The passphrase typed on the page, to be kept in a file.
fn new_obp_secret(d: &St, name: &str, o: &mut crate::openbridge::Openbridge) -> std::result::Result<Option<NewSecret>, ApiError> {
    let Some(pw) = o.passphrase.take().filter(|p| !p.is_empty()) else { return Ok(None) };
    let secret = new_secret(d, "openbridge", name, pw)?;
    o.passphrase_file = Some(secret.path());
    Ok(Some(secret))
}

async fn obp_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(mut q): Json<NewObp>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let name = q.name.trim().to_string();
    if !crate::rename::name_ok(&name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "a name of letters, digits, - and _"));
    }
    if d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("there is already a system called {name}")));
    }
    let port = q.o.port.unwrap_or(62040);
    if !udp_free(port) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host; give another")));
    }
    let secret = new_obp_secret(&d, &name, &mut q.o)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::openbridge::put(doc, &n, &q.o, true)).await;
    d.audit.record(&p.name, &client(&ci), "add OpenBridge", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn obp_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(mut o): Json<crate::openbridge::Openbridge>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if let Some(port) = o.port {
        let mine = d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name && s.listen.rsplit(':').next() == Some(&port.to_string()));
        if !mine && !udp_free(port) {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host")));
        }
    }
    let secret = new_obp_secret(&d, &name, &mut o)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::openbridge::put(doc, &n, &o, false)).await;
    d.audit.record(&p.name, &client(&ci), "change OpenBridge", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn obp_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    remove_kind(d, p, ci, name, "an OpenBridge", |m| matches!(m, olu_config::Mode::Openbridge { .. })).await
}

#[derive(Deserialize)]
struct NewName {
    name: String,
}

/// Rename a system, and every bridge member and talkgroup rule that names it. The system
/// restarts under its new name (its links drop and reconnect).
async fn rename_system(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<NewName>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let new = q.name.trim().to_string();
    let (o, n) = (name.clone(), new.clone());
    let r = d.edit(move |doc| crate::rename::rename_system(doc, &o, &n).map(|_| ())).await;
    d.audit.record(&p.name, &client(&ci), "rename system", &format!("{name} to {new}"), r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// Stop keeping a node linked; it stays linked until disconnected.
async fn hub_unkeep(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((name, node)): Path<(String, String)>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    if node.is_empty() || node.len() > 9 || !node.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a node number"));
    }
    if !kept(&d, &name, &node) {
        return Ok(Json(json!({ "kept": false })));
    }
    let (n, l) = (name.clone(), node.clone());
    let r = d.edit(move |doc| crate::reflectors::set_hub_link(doc, &n, &l, false)).await;
    d.audit.record(&p.name, &client(&ci), "stop keeping AllStar node linked", &format!("{name} {node}"), r.is_ok(), audit_result(&r));
    r.map(|_| Json(json!({ "kept": false }))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn allstar_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(mut a): Json<crate::reflectors::Allstar>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if let Some(port) = a.port {
        let mine = d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name && s.listen.rsplit(':').next() == Some(&port.to_string()));
        if !mine && !udp_free(port) {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, format!("UDP port {port} is in use on this host")));
        }
    }
    let secret = new_hub_password(&d, &name, &mut a)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::reflectors::put_allstar(doc, &n, &a, false)).await;
    d.audit.record(&p.name, &client(&ci), "change AllStar node", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn allstar_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    remove_kind(d, p, ci, name, "an AllStar system", |m| matches!(m, olu_config::Mode::Iax2 { .. })).await
}

/// The EchoLink system with its settings and live state; never the password.
async fn echolink_get(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let Some(s) = c.cfg.echolink_system() else {
        return Ok(Json(json!({ "system": null })));
    };
    let olu_config::Mode::Echolink { callsign, sysop_name, location, email, max_stations, allow, deny, links, welcome, servers, rtcp_timeout } = &s.mode else {
        return Ok(Json(json!({ "system": null })));
    };
    let status = st.systems.get(&s.name).map(|x| x.echolink.clone()).filter(|v| !v.is_null());
    Ok(Json(json!({
        "system": {
            "name": s.name,
            "enabled": s.enabled,
            "callsign": callsign,
            "sysop_name": sysop_name,
            "location": location,
            "email": email,
            "max_stations": max_stations,
            "allow": allow,
            "deny": deny,
            "links": links,
            "welcome": welcome,
            "servers": servers,
            "rtcp_timeout": rtcp_timeout,
            "password_set": s.secret.is_set(),
            "state": st.systems.get(&s.name).map(|x| x.state.clone()),
            "bridge": bridges_with(&c.cfg, &s.name).into_iter().next(),
        },
        "status": status,
    })))
}

#[derive(Deserialize)]
struct NewEcholink {
    name: String,
    #[serde(flatten)]
    e: crate::reflectors::Echolink,
}

/// A password typed on the page, to be kept in a file the system is pointed at.
fn new_echolink_password(d: &St, name: &str, e: &mut crate::reflectors::Echolink) -> std::result::Result<Option<NewSecret>, ApiError> {
    let Some(pw) = e.password.take().filter(|p| !p.is_empty()) else { return Ok(None) };
    let secret = new_secret(d, "echolink", name, pw)?;
    e.password_file = Some(secret.path());
    Ok(Some(secret))
}

/// Kept links must be nodes or conferences (`-L`, `-R`, `*NAME*`): a personal station cannot be kept,
/// and a bare node number is only resolved to a callsign through the directory.
fn el_links_ok(links: &[String]) -> std::result::Result<(), ApiError> {
    match links.iter().find(|l| !crate::echolink::pinnable(l.trim())) {
        Some(l) => Err(err(StatusCode::BAD_REQUEST, format!("\"{l}\" cannot be kept linked: give a node or conference callsign (-L, -R, *NAME*)"))),
        None => Ok(()),
    }
}

fn name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn echolink_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<NewEcholink>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let name = q.name.trim().to_string();
    if !name_ok(&name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "a name of letters, digits, - and _"));
    }
    let mut e = q.e;
    el_links_ok(&e.links)?;
    let secret = new_echolink_password(&d, &name, &mut e)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::reflectors::put_echolink(doc, &n, &e, true)).await;
    d.audit.record(&p.name, &client(&ci), "add EchoLink node", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn echolink_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(mut e): Json<crate::reflectors::Echolink>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if !name_ok(&name) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "a name of letters, digits, - and _"));
    }
    el_links_ok(&e.links)?;
    let secret = new_echolink_password(&d, &name, &mut e)?;
    let n = name.clone();
    let r = d.edit_with(secret, move |doc| crate::reflectors::put_echolink(doc, &n, &e, false)).await;
    d.audit.record(&p.name, &client(&ci), "change EchoLink node", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn echolink_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    remove_kind(d, p, ci, name, "the EchoLink system", |m| m.is_echolink()).await
}

#[derive(Deserialize)]
struct ElConnect {
    /// A node number, or a callsign.
    target: String,
    /// Also keep it linked (a node or conference only).
    #[serde(default)]
    keep: bool,
}

/// A node number or a callsign (a station, node or `*CONFERENCE*`).
fn el_target_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 16 && (t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit()) || t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'*' | b'/')))
}

fn el_control(name: &str) -> std::result::Result<tokio::sync::mpsc::UnboundedSender<crate::echolink::ElCmd>, ApiError> {
    crate::echolink::control(name).ok_or_else(|| err(StatusCode::NOT_FOUND, format!("{name} is not a running EchoLink node")))
}

fn el_kept(d: &St, name: &str, target: &str) -> bool {
    d.cur.read().expect("config").cfg.systems.iter().any(|s| s.name == name && matches!(&s.mode, olu_config::Mode::Echolink { links, .. } if links.iter().any(|l| l.eq_ignore_ascii_case(target))))
}

async fn echolink_connect(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<ElConnect>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let target = q.target.trim().to_string();
    if !el_target_ok(&target) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a node number or a callsign"));
    }
    if q.keep && !crate::echolink::pinnable(&target) {
        return Err(err(StatusCode::BAD_REQUEST, "only a node (-L or -R) or a conference (*NAME*) can be kept linked"));
    }
    let ctl = el_control(&name)?;
    let ok = ctl.send(crate::echolink::ElCmd::Connect(target.clone())).is_ok();
    d.audit.record(&p.name, &client(&ci), "connect EchoLink station", &format!("{name} {target}"), ok, if ok { "ok" } else { "the node stopped" });
    if !ok {
        return Err(err(StatusCode::CONFLICT, format!("{name} stopped")));
    }
    if q.keep {
        let (n, l) = (name.clone(), target.clone());
        let r = d.edit(move |doc| crate::reflectors::set_echolink_link(doc, &n, &l, true)).await;
        d.audit.record(&p.name, &client(&ci), "keep EchoLink station linked", &format!("{name} {target}"), r.is_ok(), audit_result(&r));
        r.map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    }
    Ok(Json(json!({ "connecting": target, "kept": q.keep })))
}

#[derive(serde::Deserialize)]
struct ElSearch {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

/// Search the node's station directory. Addresses are never part of the answer.
async fn echolink_directory(State(d): State<St>, h: HeaderMap, Path(name): Path<String>, Query(q): Query<ElSearch>) -> R {
    need(&d, &h, Role::Admin, false)?;
    let dir = crate::echolink::directory(&name).ok_or_else(|| err(StatusCode::NOT_FOUND, format!("{name} is not a running EchoLink node")))?;
    let limit = q.limit.unwrap_or(30).min(100);
    let dir = dir.read().unwrap_or_else(|e| e.into_inner());
    if dir.is_empty() {
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, "the station directory has no list yet"));
    }
    let (found, total) = dir.search(&q.q, limit);
    let results: Vec<_> = found
        .iter()
        .map(|e| {
            let (online, busy) = e.presence();
            json!({ "callsign": e.callsign, "node": e.node, "description": e.status, "kind": e.kind(), "online": online, "busy": busy })
        })
        .collect();
    Ok(Json(json!({ "results": results, "total": total })))
}

async fn echolink_disconnect(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((name, callsign)): Path<(String, String)>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if !el_target_ok(&callsign) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a callsign"));
    }
    let ctl = el_control(&name)?;
    let ok = ctl.send(crate::echolink::ElCmd::Disconnect(callsign.clone())).is_ok();
    d.audit.record(&p.name, &client(&ci), "disconnect EchoLink station", &format!("{name} {callsign}"), ok, if ok { "ok" } else { "the node stopped" });
    if !ok {
        return Err(err(StatusCode::CONFLICT, format!("{name} stopped")));
    }
    // A disconnect is meant: it is not kept linked either.
    if el_kept(&d, &name, &callsign) {
        let (n, l) = (name.clone(), callsign.clone());
        let r = d.edit(move |doc| crate::reflectors::set_echolink_link(doc, &n, &l, false)).await;
        d.audit.record(&p.name, &client(&ci), "stop keeping EchoLink station linked", &format!("{name} {callsign}"), r.is_ok(), audit_result(&r));
        r.map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    }
    Ok(Json(json!({ "disconnected": callsign })))
}

async fn echolink_unkeep(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((name, target)): Path<(String, String)>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if !el_target_ok(&target) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "give a callsign"));
    }
    if !el_kept(&d, &name, &target) {
        return Ok(Json(json!({ "kept": false })));
    }
    let (n, l) = (name.clone(), target.clone());
    let r = d.edit(move |doc| crate::reflectors::set_echolink_link(doc, &n, &l, false)).await;
    d.audit.record(&p.name, &client(&ci), "stop keeping EchoLink station linked", &format!("{name} {target}"), r.is_ok(), audit_result(&r));
    r.map(|_| Json(json!({ "kept": false }))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// Talkgroups: each DMR bridge with the DMR systems carrying it and the other modes joined to
/// it, plus what can be added.
async fn tg_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let c = d.cur.read().expect("config");
    let cfg = &c.cfg;
    let tgs: Vec<Value> = cfg
        .bridges
        .iter()
        .map(|b| {
            let x = cfg.cross_bridges.iter().find(|x| cfg.cross_conference(x).is_some_and(|(n, _)| n == b.name));
            let tg = x.and_then(|x| cfg.cross_conference(x)).map(|(_, tg)| tg).or_else(|| b.rules.first().map(|r| r.tgid)).unwrap_or(0);
            json!({
                "name": b.name,
                "tg": tg,
                "dmr": b.rules.iter().map(|r| json!({ "system": r.system, "ts": r.ts, "tgid": r.tgid, "active": r.active, "timer": format!("{:?}", r.timer_type).to_uppercase(), "timeout_secs": r.timeout_secs })).collect::<Vec<_>>(),
                "cross_bridge": x.map(|x| x.name.clone()),
                "others": x.map(|x| x.members.iter().filter(|m| !m.starts_with("bridge:")).cloned().collect::<Vec<_>>()).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(json!({ "talkgroups": tgs, "dmr_systems": crate::talkgroups::dmr_systems(cfg), "choices": crate::talkgroups::choices(cfg) })))
}

#[derive(Deserialize)]
struct NewTg {
    name: String,
    #[serde(flatten)]
    tg: crate::talkgroups::Talkgroup,
}

async fn tg_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<NewTg>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let name = q.name.trim().to_string();
    let n = name.clone();
    let r = d.edit(move |doc| crate::talkgroups::put(doc, &n, &q.tg, true)).await;
    d.audit.record(&p.name, &client(&ci), "add talkgroup", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

#[derive(Deserialize)]
struct ChangeTg {
    /// A new name for it.
    #[serde(default)]
    rename_to: Option<String>,
    #[serde(flatten)]
    tg: crate::talkgroups::Talkgroup,
}

async fn tg_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<ChangeTg>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let n = name.clone();
    let new = q.rename_to.clone();
    let r = d
        .edit(move |doc| {
            let n = match &q.rename_to {
                Some(new) => crate::rename::rename_bridge(doc, "bridge", &n, new)?,
                None => n,
            };
            crate::talkgroups::put(doc, &n, &q.tg, false)
        })
        .await;
    let r = renamed(&d, "bridge", &name, new.as_deref(), r);
    d.audit.record(&p.name, &client(&ci), "change talkgroup", &rename_note(&name, new.as_deref()), r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// After a bridge was renamed: the announcements read into a talkgroup follow it. They are kept
/// outside the configuration, so a failure there is a warning.
fn renamed(d: &Daemon, kind: &str, old: &str, new: Option<&str>, r: std::result::Result<crate::control::Report, String>) -> std::result::Result<crate::control::Report, String> {
    let mut rep = r?;
    if let Some(new) = new.map(str::trim).filter(|n| kind == "bridge" && *n != old) {
        if let Err(e) = ann_store(d).rename_bridge(old, new) {
            rep.warnings.push(format!("announcements for {old} could not be saved under its new name: {e}"));
        }
    }
    Ok(rep)
}

/// "OLD", or "OLD to NEW" for a rename.
fn rename_note(old: &str, new: Option<&str>) -> String {
    match new.map(str::trim) {
        Some(n) if n != old => format!("{old} to {n}"),
        _ => old.to_string(),
    }
}

async fn tg_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let n = name.clone();
    let r = d.edit(move |doc| crate::talkgroups::remove(doc, &n)).await;
    d.audit.record(&p.name, &client(&ci), "remove talkgroup", &name, r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// D-STAR reflector links (dstar-client systems), their state, and the cross bridges they are in.
async fn dstar_links(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    // Copied before taking the config and status locks.
    let hosts = crate::dstarlinks::snapshot();
    let c = d.cur.read().expect("config");
    let st = d.status.read().expect("status lock");
    let links: Vec<Value> = c
        .cfg
        .systems
        .iter()
        .filter_map(|s| match &s.mode {
            olu_config::Mode::DstarClient { protocol, reflector, callsign, own_module, module, reflector_callsign, echo_module } => {
                let proto = match protocol {
                    olu_config::DstarProtocol::Dextra => "dextra",
                    olu_config::DstarProtocol::Dplus => "dplus",
                    olu_config::DstarProtocol::Dcs => "dcs",
                };
                let member = format!("{}:{}", s.name, module);
                let dstar_bridges: Vec<_> = c.cfg.dstar_bridges.iter()
                    .filter(|b| b.members.contains(&member))
                    .map(|b| b.name.as_str())
                    .collect();
                let bridges: Vec<&str> = c.cfg.cross_bridges.iter().filter(|b| b.members.iter().any(|m| *m == member || *m == s.name)).map(|b| b.name.as_str()).collect();
                Some(json!({
                    "name": s.name,
                    "enabled": s.enabled,
                    "protocol": proto,
                    "reflector": reflector,
                    "reflector_name": crate::dstarlinks::name_in(&hosts, reflector, proto).or_else(|| reflector_callsign.clone()),
                    "module": module.to_string(),
                    "own_module": own_module.to_string(),
                    "dstar_bridges": dstar_bridges,
                    "echo_playback": *echo_module == Some(*module),
                    "callsign": callsign,
                    "listen": s.listen,
                    "state": st.systems.get(&s.name).map(|l| l.state.clone()).unwrap_or_else(|| if s.enabled { "not running".into() } else { "disconnected".into() }),
                    "cross_bridges": bridges,
                }))
            }
            _ => None,
        })
        .collect();
    let xb: Vec<&str> = c.cfg.cross_bridges.iter().map(|b| b.name.as_str()).collect();
    Ok(Json(json!({ "links": links, "cross_bridges": xb })))
}

#[derive(Deserialize)]
struct SearchQ {
    q: String,
}

/// Reflectors from the public host lists whose names match.
async fn dstar_search(State(d): State<St>, h: HeaderMap, Query(q): Query<SearchQ>) -> R {
    need(&d, &h, Role::Admin, false)?;
    let query = q.q.trim().to_string();
    if !(2..=10).contains(&query.chars().count()) {
        return Err(err(StatusCode::BAD_REQUEST, "type part of a reflector name, e.g. XRF020, REF001 or DCS001"));
    }
    let hits = tokio::task::spawn_blocking(move || crate::dstarlinks::search(&query))
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("the reflector lists could not be fetched ({e}); give the address instead")))?;
    Ok(Json(json!({ "reflectors": hits })))
}

/// Can this host listen on UDP `port` now?
fn udp_free(port: u16) -> bool {
    std::net::UdpSocket::bind(("0.0.0.0", port)).is_ok()
}

async fn dstar_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(l): Json<crate::dstarlinks::NewLink>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let what = format!("{} {}", l.reflector.trim(), l.module.trim());
    // Where to: an address given, or the name looked up in the lists.
    let resolved: std::result::Result<(String, String), String> = match (&l.address, &l.protocol) {
        (Some(a), Some(pr)) if !a.trim().is_empty() => {
            let a = a.trim().to_string();
            let a = if a.contains(':') { a } else { format!("{a}:{}", crate::dstarlinks::default_port(pr).unwrap_or(30001)) };
            Ok((pr.clone(), a))
        }
        _ => {
            let name = l.reflector.trim().to_ascii_uppercase();
            let n2 = name.clone();
            let hits = tokio::task::spawn_blocking(move || crate::dstarlinks::search(&n2)).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            match hits {
                Ok(h) => h.into_iter().find(|h| h.name == name).map(|h| (h.protocol.to_string(), h.address)).ok_or_else(|| format!("{name} is not in the reflector lists; give its address and protocol")),
                Err(e) => Err(format!("the reflector lists could not be fetched ({e}); give the address and protocol")),
            }
        }
    };
    let r = match resolved {
        Err(e) => Err(e),
        Ok((proto, addr)) => {
            let made = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let m2 = made.clone();
            d.edit(move |doc| {
                let n = crate::dstarlinks::add(doc, &l, &proto, &addr, udp_free)?;
                *m2.lock().expect("lock") = n;
                Ok(())
            })
            .await
            .map(|rep| (rep, made.lock().expect("lock").clone()))
        }
    };
    d.audit.record(&p.name, &client(&ci), "link D-STAR", &what, r.is_ok(), r.as_ref().err().map(String::as_str).unwrap_or(""));
    r.map(|(rep, name)| Json(json!({ "name": name, "report": rep }))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

#[derive(Deserialize)]
struct ModuleReq {
    module: String,
}

async fn dstar_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<ModuleReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let (n, m) = (name.clone(), q.module.clone());
    let r = d.edit(move |doc| crate::dstarlinks::change_module(doc, &n, &m)).await;
    d.audit.record(&p.name, &client(&ci), "change D-STAR module", &format!("{name} -> {}", q.module), r.is_ok(), audit_result(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn dstar_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let n = name.clone();
    let gone = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let g2 = gone.clone();
    let r = d
        .edit(move |doc| {
            *g2.lock().expect("lock") = crate::dstarlinks::remove(doc, &n)?;
            Ok(())
        })
        .await;
    d.audit.record(&p.name, &client(&ci), "remove D-STAR link", &name, r.is_ok(), audit_result(&r));
    let gone = gone.lock().expect("lock").clone();
    r.map(|rep| Json(json!({ "report": rep, "bridges_removed": gone }))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

fn ann_store(d: &Daemon) -> Arc<crate::announce::Store> {
    d.status.read().expect("status lock").announce.clone()
}

/// The DMR bridges announcements may go into.
fn dmr_bridges(d: &Daemon) -> Vec<String> {
    d.cur.read().expect("config").cfg.bridges.iter().map(|b| b.name.clone()).collect()
}

/// Announcements, with their next times, and what they can be read into.
async fn ann_list(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Readonly, false)?;
    let st = ann_store(&d);
    let sp = st.speaker();
    Ok(Json(json!({
        "available": st.available(),
        "system": sp.as_ref().map(|s| s.system.clone()),
        "tone": sp.as_ref().is_some_and(|s| s.tone),
        "timezone": crate::announce::local::zone(),
        "now_ms": crate::status::now_ms() as u64,
        "bridges": dmr_bridges(&d),
        "max_text": crate::announce::MAX_TEXT,
        "min_every_mins": crate::announce::MIN_EVERY,
        "items": st.list(),
    })))
}

fn ann_save(d: &Daemon, mut a: crate::announce::Announcement, id: Option<String>) -> R {
    a.id = id.unwrap_or_default();
    a.check(&dmr_bridges(d)).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let a = ann_store(d).put(a).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let next = ann_store(d).list().into_iter().find(|x| x.id == a.id);
    Ok(Json(json!(next.unwrap_or(a))))
}

async fn ann_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(a): Json<crate::announce::Announcement>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let name = a.name.clone();
    let r = ann_save(&d, a, None);
    d.audit.record(&p.name, &client(&ci), "add announcement", &name, r.is_ok(), "");
    r
}

async fn ann_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(id): Path<String>, Json(a): Json<crate::announce::Announcement>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let name = a.name.clone();
    let r = ann_save(&d, a, Some(id));
    d.audit.record(&p.name, &client(&ci), "change announcement", &name, r.is_ok(), "");
    r
}

async fn ann_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(id): Path<String>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let r = ann_store(&d).delete(&id);
    d.audit.record(&p.name, &client(&ci), "delete announcement", r.as_ref().map(|a| a.name.as_str()).unwrap_or(&id), r.is_ok(), "");
    r.map(|a| Json(json!(a))).map_err(|e| err(StatusCode::NOT_FOUND, e))
}

async fn ann_play(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(id): Path<String>) -> R {
    let p = need(&d, &h, Role::Operator, true)?;
    let r = ann_store(&d).play(&id);
    d.audit.record(&p.name, &client(&ci), "play announcement", r.as_ref().map(|a| a.name.as_str()).unwrap_or(&id), r.is_ok(), "");
    r.map(|a| Json(json!({ "queued": a.id }))).map_err(|e| err(StatusCode::CONFLICT, e))
}

#[derive(Deserialize)]
struct PreviewReq {
    text: String,
}

/// The announcement's audio as it will be read (8 kHz, before AMBE+2), as a WAV file.
async fn ann_preview(State(d): State<St>, h: HeaderMap, Json(q): Json<PreviewReq>) -> R<Response> {
    need(&d, &h, Role::Operator, true)?;
    let n = q.text.trim().chars().count();
    if n == 0 || n > crate::announce::MAX_TEXT {
        return Err(err(StatusCode::BAD_REQUEST, format!("text must be 1-{} characters", crate::announce::MAX_TEXT)));
    }
    let sp = ann_store(&d).speaker().ok_or_else(|| err(StatusCode::CONFLICT, "no announce system is running"))?;
    // Text to speech is heavy: one preview at a time.
    static BUSY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _permit = BUSY.try_acquire().map_err(|_| err(StatusCode::TOO_MANY_REQUESTS, "another preview is being made"))?;
    let pcm = crate::announce::audio(&sp, &q.text).await.map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(([(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "no-store")], crate::announce::wav(&pcm)).into_response())
}

/// The Weather editor needs the names of PBX trunks.
async fn weather_trunks(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Admin, false)?;
    let c = d.cur.read().expect("config");
    let mut choices = Vec::new();
    for system in &c.cfg.systems {
        if let olu_config::Mode::Iax2 { trunks, .. } = &system.mode {
            choices.extend(trunks.iter().map(|t| json!({ "system": system.name, "trunk": t.name })));
        }
    }
    Ok(Json(json!(choices)))
}

#[derive(Deserialize)]
struct LookupQ {
    q: String,
    /// The weather system whose alerts service and place search to use (the first one if
    /// absent; the defaults if there is none).
    system: Option<String>,
}

/// Places for "City, ST" or a ZIP code, with their NWS county and forecast zones.
async fn weather_lookup(State(d): State<St>, h: HeaderMap, Query(q): Query<LookupQ>) -> R {
    need(&d, &h, Role::Admin, false)?;
    let query = q.q.trim().to_string();
    if !(2..=100).contains(&query.chars().count()) {
        return Err(err(StatusCode::BAD_REQUEST, "search for a city and state (\"Raleigh, NC\") or a ZIP code"));
    }
    let (api, geocoder) = {
        let c = d.cur.read().expect("config");
        c.cfg
            .systems
            .iter()
            .filter(|s| q.system.as_deref().is_none_or(|n| n == s.name))
            .find_map(|s| match &s.mode {
                olu_config::Mode::Weather { api, geocoder, .. } => Some((api.clone(), geocoder.clone())),
                _ => None,
            })
            .unwrap_or_else(|| (olu_config::WEATHER_API.into(), olu_config::WEATHER_GEOCODER.into()))
    };
    let places = tokio::task::spawn_blocking(move || crate::weather::lookup(&api, &geocoder, &query))
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "places": places })))
}

#[derive(Deserialize)]
struct WxPut {
    areas: Vec<WxArea>,
}

#[derive(Deserialize)]
struct WxArea {
    name: String,
    zones: Vec<String>,
    tg: u32,
    ts: u8,
    /// For a talkgroup no bridge carries yet: the systems (and slots) of the new bridge made
    /// for it, besides the weather system.
    #[serde(default)]
    also: Vec<WxAlso>,
    /// Numbers on a PBX called with each new alert.
    #[serde(default)]
    calls: Vec<olu_config::WeatherCall>,
}

#[derive(Deserialize)]
struct WxAlso {
    system: String,
    ts: u8,
}

fn wx_rule(system: &str, ts: u8, tg: u32) -> toml_edit::Table {
    let mut r = toml_edit::Table::new();
    r["system"] = toml_edit::value(system);
    r["ts"] = toml_edit::value(i64::from(ts));
    r["tgid"] = toml_edit::value(i64::from(tg));
    r["active"] = toml_edit::value(true);
    r["timeout_secs"] = toml_edit::value(0);
    r["timer_type"] = toml_edit::value("NONE");
    r
}

/// Replaces a weather system's areas, and keeps the DMR bridges in step in the same change: an
/// area's talkgroup joins the bridge that already carries it, or a new bridge (with `also`);
/// the weather system leaves the bridges of talkgroups no area uses any more (a bridge left
/// with no members is removed).
async fn weather_put(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<WxPut>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let n = name.clone();
    let r = d
        .edit(move |doc| {
            let t = find_table(doc, "system", &n).ok_or_else(|| format!("no system {n}"))?;
            if t.get("mode").and_then(|m| m.as_str()) != Some("weather") {
                return Err(format!("{n} is not a weather system"));
            }
            let mut areas = toml_edit::ArrayOfTables::new();
            for a in &q.areas {
                let mut at = toml_edit::Table::new();
                at["name"] = toml_edit::value(a.name.trim());
                let mut z = toml_edit::Array::new();
                for zone in &a.zones {
                    z.push(zone.trim().to_ascii_uppercase());
                }
                at["zones"] = toml_edit::value(z);
                at["tg"] = toml_edit::value(i64::from(a.tg));
                at["ts"] = toml_edit::value(i64::from(a.ts));
                if !a.calls.is_empty() {
                    let mut calls = toml_edit::ArrayOfTables::new();
                    for c in &a.calls {
                        let mut ct = toml_edit::Table::new();
                        ct["system"] = toml_edit::value(c.system.trim());
                        ct["trunk"] = toml_edit::value(c.trunk.trim());
                        ct["exten"] = toml_edit::value(c.exten.trim());
                        ct["kind"] = toml_edit::value(match c.kind {
                            olu_config::WeatherCallKind::Page => "page",
                            olu_config::WeatherCallKind::Phone => "phone",
                        });
                        if let Some(r) = c.ring_secs {
                            ct["ring_secs"] = toml_edit::value(i64::from(r));
                        }
                        if let Some(p) = c.plays {
                            ct["plays"] = toml_edit::value(i64::from(p));
                        }
                        calls.push(ct);
                    }
                    at.insert("call", toml_edit::Item::ArrayOfTables(calls));
                }
                areas.push(at);
            }
            t.remove("area");
            t.insert("area", toml_edit::Item::ArrayOfTables(areas));
            let keep: Vec<(u32, u8)> = q.areas.iter().map(|a| (a.tg, a.ts)).collect();
            let rule_of = |r: &toml_edit::Table| (r.get("system").and_then(|v| v.as_str()).unwrap_or_default().to_string(), r.get("tgid").and_then(|v| v.as_integer()).unwrap_or(0) as u32, r.get("ts").and_then(|v| v.as_integer()).unwrap_or(0) as u8);
            if doc.get("bridge").is_none() {
                doc.insert("bridge", toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
            }
            let bridges = doc["bridge"].as_array_of_tables_mut().ok_or("bridge is not a list of tables")?;
            // Leave the talkgroups no area uses.
            let mut emptied = vec![];
            for (i, b) in bridges.iter_mut().enumerate() {
                if let Some(rules) = b.get_mut("rule").and_then(|r| r.as_array_of_tables_mut()) {
                    let before = rules.len();
                    rules.retain(|r| {
                        let (s, tg, ts) = rule_of(r);
                        s != n || keep.contains(&(tg, ts))
                    });
                    if before != rules.len() && rules.is_empty() {
                        emptied.push(i);
                    }
                }
            }
            for i in emptied.into_iter().rev() {
                bridges.remove(i);
            }
            // Join each area's talkgroup.
            for a in &q.areas {
                let mut joined = false;
                let mut carrier = None;
                for (i, b) in bridges.iter().enumerate() {
                    for r in b.get("rule").and_then(|r| r.as_array_of_tables()).into_iter().flat_map(|r| r.iter()) {
                        let (s, tg, ts) = rule_of(r);
                        if s == n && tg == a.tg && ts == a.ts {
                            joined = true;
                        }
                        if tg == a.tg && carrier.is_none() {
                            carrier = Some(i);
                        }
                    }
                }
                if joined {
                    continue;
                }
                match carrier {
                    Some(i) => {
                        let b = bridges.get_mut(i).expect("found above");
                        b["rule"].as_array_of_tables_mut().ok_or("bridge rules are not a list of tables")?.push(wx_rule(&n, a.ts, a.tg));
                    }
                    None => {
                        let names: Vec<String> = bridges.iter().filter_map(|b| b.get("name").and_then(|v| v.as_str()).map(str::to_string)).collect();
                        let base = format!("{} WX", a.name.trim());
                        let mut bname = base.clone();
                        let mut k = 2;
                        while names.contains(&bname) {
                            bname = format!("{base} {k}");
                            k += 1;
                        }
                        let mut rules = toml_edit::ArrayOfTables::new();
                        rules.push(wx_rule(&n, a.ts, a.tg));
                        for x in &a.also {
                            rules.push(wx_rule(&x.system, x.ts, a.tg));
                        }
                        let mut b = toml_edit::Table::new();
                        b["name"] = toml_edit::value(bname);
                        b.insert("rule", toml_edit::Item::ArrayOfTables(rules));
                        bridges.push(b);
                    }
                }
            }
            Ok(())
        })
        .await;
    d.audit.record(&p.name, &client(&ci), "put weather areas", &name, r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

#[derive(Deserialize)]
struct TestCall {
    /// Which area of the weather system, and which of its calls.
    area: usize,
    call: usize,
}

/// Call one of a weather area's numbers now with a short spoken test, and say how it went.
async fn weather_test_call(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<TestCall>) -> Result<Response, ApiError> {
    let p = need(&d, &h, Role::Admin, true)?;
    let (tts, rate, area, call) = {
        let c = d.cur.read().expect("config");
        let Some(olu_config::Mode::Weather { tts, tts_sample_rate, areas, .. }) = c.cfg.systems.iter().find(|s| s.name == name).map(|s| &s.mode) else {
            return Err(err(StatusCode::NOT_FOUND, format!("no weather system {name}")));
        };
        let area = areas.get(q.area).ok_or_else(|| err(StatusCode::NOT_FOUND, format!("{name} has no area {}", q.area)))?;
        let call = area.calls.get(q.call).cloned().ok_or_else(|| err(StatusCode::NOT_FOUND, format!("area {} has no call {}", area.name, q.call)))?;
        (tts.clone(), *tts_sample_rate, area.name.clone(), call)
    };
    // These tasks finish and audit the result even if the requesting client disconnects.
    static TEST_CALLS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let slot = TEST_CALLS.try_acquire().map_err(|_| err(StatusCode::TOO_MANY_REQUESTS, "too many test calls in progress"))?;
    let (result, waiting) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _slot = slot;
        let text = format!("This is a test of the weather alert calls from {name}. No action is needed.");
        let outcome = async {
            let pcm = crate::weather::speak(&tts, rate, &text).await.map_err(|e| e.to_string())?;
            let (done, wait) = tokio::sync::oneshot::channel();
            let ring = Duration::from_secs(call.ring_secs().into());
            let req = crate::pages::PageRequest { trunk: call.trunk.clone(), exten: call.exten.clone(), kind: call.kind, ring, plays: 1, pcm: Arc::new(pcm), label: format!("{area} (test)"), done: Some(done) };
            crate::pages::of(&d.status).send(&call.system, req)?;
            tokio::time::timeout(ring + Duration::from_secs(60), wait)
                .await.map_err(|_| "the call did not end in time")?
                .map_err(|_| "the PBX system stopped".to_string())
        }.await.unwrap_or_else(crate::pages::PageResult::Failed);
        let ok = outcome == crate::pages::PageResult::Answered;
        let outcome = outcome.as_str();
        d.audit.record(&p.name, &client(&ci), "weather test call", &name, ok, &format!("{} {}: {outcome}", call.system, call.exten));
        let _ = result.send(outcome);
    });

    // Send JSON whitespace while the call is in progress so HTTP clients and proxies can
    // keep the request open beyond their usual time to first byte.
    let pulse = tokio::time::interval(Duration::from_secs(5));
    let stream = futures_util::stream::unfold(Some((waiting, pulse)), |state| async move {
        let (mut waiting, mut pulse) = state?;
        let (chunk, next) = tokio::select! {
            outcome = &mut waiting => {
                let outcome = outcome.unwrap_or_else(|_| "failed: the test call stopped".into());
                (Bytes::from(json!({ "result": outcome }).to_string()), None)
            }
            _ = pulse.tick() => (Bytes::from_static(b"\n"), Some((waiting, pulse))),
        };
        Some((Ok::<_, std::convert::Infallible>(chunk), next))
    });
    Ok(([
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "no-store"),
        (HeaderName::from_static("x-accel-buffering"), "no"),
    ], Body::from_stream(stream)).into_response())
}

#[derive(Deserialize)]
struct KeyReq {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct KeyValue {
    value: String,
}

/// Keys the project needs, with fixed names and descriptions.
/// These are listed on the Keys page so the admin only enters values,
/// never invents names. Custom keys can still be added via POST /keys.
const KNOWN_KEYS: &[(&str, &str)] = &[
    ("OLU_APRSFI_KEY", "aprs.fi API key for station lookups"),
];

const KEYS_MAX_BYTES: usize = 1024 * 1024;

fn key_entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    Some((name.trim(), value.trim_end_matches(['\r', '\n'])))
}

fn key_store_error(e: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %e, "key store operation failed");
    err(StatusCode::INTERNAL_SERVER_ERROR, "key store unavailable")
}

fn with_key_store<T>(d: &Daemon, f: impl FnOnce(&std::path::Path, String) -> R<T>) -> R<T> {
    use std::io::Read;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let path = d.api_at_start.keys_file.as_deref().map(std::path::Path::new)
        .ok_or_else(|| err(StatusCode::SERVICE_UNAVAILABLE, "set api.keys_file to enable the Keys page"))?;
    crate::control::blocking_io(|| {
        let _guard = LOCK.lock().expect("key store lock");
        let data = match std::fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.len() > KEYS_MAX_BYTES as u64 {
                    return Err(key_store_error("expected a regular file of at most 1 MiB"));
                }
                let mut text = String::new();
                std::fs::File::open(path).map_err(key_store_error)?
                    .take(KEYS_MAX_BYTES as u64 + 1)
                    .read_to_string(&mut text).map_err(key_store_error)?;
                if text.len() > KEYS_MAX_BYTES {
                    return Err(key_store_error("key store exceeds 1 MiB"));
                }
                text
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(key_store_error(e)),
        };
        f(path, data)
    })
}

fn save_keys(path: &std::path::Path, text: &str) -> R<()> {
    if text.len() > KEYS_MAX_BYTES {
        return Err(err(StatusCode::CONFLICT, "key store is full"));
    }
    crate::control::write_atomic(path, text.as_bytes(), true).map_err(key_store_error)
}

fn validate_key_value(value: &str) -> R<()> {
    if value.len() > 512 || value.chars().any(char::is_control) {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "key value: one line of at most 512 bytes"));
    }
    Ok(())
}

/// Change a single entry while keeping comments, other lines and the file's line endings.
fn edit_key(d: &Daemon, name: &str, value: Option<&str>) -> R<()> {
    with_key_store(d, |path, data| {
        let mut updated = String::with_capacity(data.len());
        let mut found = false;
        for line in data.split_inclusive('\n') {
            match key_entry(line) {
                Some((key, _)) if key.eq_ignore_ascii_case(name) => {
                    if found {
                        return Err(err(StatusCode::CONFLICT, "duplicate key names in key store"));
                    }
                    found = true;
                    if let Some(value) = value {
                        let content = line.trim_end_matches(['\r', '\n']);
                        updated.push_str(&format!("{key}={value}{}", &line[content.len()..]));
                    }
                }
                _ => updated.push_str(line),
            }
        }
        if !found {
            return Err(err(StatusCode::NOT_FOUND, format!("no key {name}")));
        }
        save_keys(path, &updated)
    })
}

async fn keys_list(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>) -> R {
    let p = need(&d, &h, Role::Admin, false)?;
    let mut keys: Vec<Value> = with_key_store(&d, |_, data| {
        Ok(data.lines().filter_map(key_entry).map(|(name, value)| {
            json!({ "name": name, "source": "file", "description": null, "set": !value.is_empty(), "masked": mask_key(value) })
        }).collect::<Vec<_>>())
    })?;
    // Add known keys that aren't already in the store, so the page lists them too.
    let known_names: Vec<String> = keys.iter().filter_map(|k| k.get("name").and_then(|v| v.as_str()).map(|s| s.to_lowercase())).collect();
    for (name, desc) in KNOWN_KEYS {
        if !known_names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            keys.push(json!({ "name": name, "source": "known", "description": desc, "set": false, "masked": null }));
        }
    }
    d.audit.record(&p.name, &client(&ci), "list keys", "", true, "");
    Ok(Json(json!({ "keys": keys })))
}

/// Mask a key value: dots except the last 4 characters. Empty → null.
fn mask_key(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let len = value.chars().count();
    let show = len.min(4);
    let dots = len.saturating_sub(show);
    Some("•".repeat(dots) + &value.chars().rev().take(show).collect::<String>().chars().rev().collect::<String>())
}

async fn keys_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<KeyReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    if q.name.is_empty() || q.name.len() > 64 || !q.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "key name: letters, digits, _ and -"));
    }
    validate_key_value(&q.value)?;
    with_key_store(&d, |path, mut data| {
        if data.lines().filter_map(key_entry).any(|(name, _)| name.eq_ignore_ascii_case(&q.name)) {
            return Err(err(StatusCode::CONFLICT, format!("key {} already exists", q.name)));
        }
        if !data.is_empty() && !data.ends_with('\n') {
            data.push('\n');
        }
        data.push_str(&format!("{}={}\n", q.name, q.value));
        save_keys(path, &data)
    })?;
    d.audit.record(&p.name, &client(&ci), "add key", &q.name, true, "");
    Ok(Json(json!({ "ok": true, "name": q.name })))
}

async fn keys_update(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<KeyValue>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    validate_key_value(&q.value)?;
    // If the key exists, edit it in place; otherwise append it.
    let exists = with_key_store(&d, |_, data| {
        Ok(data.lines().filter_map(key_entry).any(|(n, _)| n.eq_ignore_ascii_case(&name)))
    })?;
    if exists {
        edit_key(&d, &name, Some(&q.value))?;
    } else {
        with_key_store(&d, |path, mut data| {
            if !data.is_empty() && !data.ends_with('\n') {
                data.push('\n');
            }
            data.push_str(&format!("{name}={0}\n", q.value));
            save_keys(path, &data)
        })?;
    }
    d.audit.record(&p.name, &client(&ci), "update key", &name, true, "");
    Ok(Json(json!({ "ok": true, "name": name })))
}

async fn keys_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    edit_key(&d, &name, None)?;
    d.audit.record(&p.name, &client(&ci), "delete key", &name, true, "");
    Ok(Json(json!({ "ok": true, "name": name })))
}

async fn item_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path((kind, name)): Path<(String, String)>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    kind_ok(&kind)?;
    let (k, n) = (kind.clone(), name.clone());
    let r = d
        .edit(move |doc| {
            let arr = doc.get_mut(&k).and_then(|i| i.as_array_of_tables_mut()).ok_or_else(|| format!("no {k} {n}"))?;
            let before = arr.len();
            arr.retain(|t| t.get("name").and_then(|v| v.as_str()) != Some(n.as_str()));
            if arr.len() == before {
                return Err(format!("no {k} {n}"));
            }
            if arr.is_empty() {
                doc.remove(&k);
            }
            Ok(())
        })
        .await;
    d.audit.record(&p.name, &client(&ci), &format!("delete {kind}"), &name, r.is_ok(), &change_detail(&r));
    r.map(|rep| Json(json!(rep))).map_err(|e| err(StatusCode::UNPROCESSABLE_ENTITY, e))
}

async fn users(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Admin, false)?;
    Ok(Json(json!(d.auth.users())))
}

#[derive(Deserialize)]
struct UserReq {
    name: String,
    role: Role,
    password: String,
}

async fn user_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<UserReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let d2 = d.clone();
    let (n, role) = (q.name.clone(), q.role);
    let r = tokio::task::spawn_blocking(move || d2.auth.add_user(&q.name, q.role, &q.password).map_err(|e| e.to_string())).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    d.audit.record(&p.name, &client(&ci), "add user", &n, r.is_ok(), &r.as_ref().map(|_| format!("{role:?}").to_lowercase()).unwrap_or_else(|e| e.clone()));
    r.map(|_| Json(json!({ "ok": true }))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

#[derive(Deserialize)]
struct UserPatch {
    #[serde(default)]
    role: Option<Role>,
    #[serde(default)]
    password: Option<String>,
}

async fn user_update(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>, Json(q): Json<UserPatch>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let d2 = d.clone();
    let n = name.clone();
    let what = format!("{}{}", q.role.map(|r| format!("role {r:?} ").to_lowercase()).unwrap_or_default(), if q.password.is_some() { "password" } else { "" });
    let r = tokio::task::spawn_blocking(move || d2.auth.update_user(&n, q.role, q.password.as_deref()).map_err(|e| e.to_string())).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    d.audit.record(&p.name, &client(&ci), "update user", &name, r.is_ok(), &r.as_ref().map(|_| what.trim().to_string()).unwrap_or_else(|e| e.clone()));
    r.map(|_| Json(json!({ "ok": true }))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

async fn user_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let r = d.auth.delete_user(&name).map_err(|e| e.to_string());
    d.audit.record(&p.name, &client(&ci), "delete user", &name, r.is_ok(), audit_result(&r));
    r.map(|_| Json(json!({ "ok": true }))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

async fn tokens(State(d): State<St>, h: HeaderMap) -> R {
    need(&d, &h, Role::Admin, false)?;
    Ok(Json(json!(d.auth.tokens())))
}

#[derive(Deserialize)]
struct TokenReq {
    name: String,
    role: Role,
}

async fn token_add(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Json(q): Json<TokenReq>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let r = d.auth.add_token(&q.name, q.role).map_err(|e| e.to_string());
    d.audit.record(&p.name, &client(&ci), "add token", &q.name, r.is_ok(), &r.as_ref().map(|_| format!("{:?}", q.role).to_lowercase()).unwrap_or_else(|e| e.clone()));
    r.map(|t| Json(json!({ "name": q.name, "token": t, "note": "shown once: store it now" }))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

async fn token_delete(State(d): State<St>, h: HeaderMap, ConnectInfo(ci): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> R {
    let p = need(&d, &h, Role::Admin, true)?;
    let r = d.auth.delete_token(&name).map_err(|e| e.to_string());
    d.audit.record(&p.name, &client(&ci), "delete token", &name, r.is_ok(), audit_result(&r));
    r.map(|_| Json(json!({ "ok": true }))).map_err(|e| err(StatusCode::BAD_REQUEST, e))
}

#[derive(Deserialize)]
struct AuditQ {
    #[serde(default)]
    limit: Option<usize>,
}

async fn audit(State(d): State<St>, h: HeaderMap, Query(q): Query<AuditQ>) -> R {
    need(&d, &h, Role::Admin, false)?;
    Ok(Json(json!(d.audit.recent(q.limit.unwrap_or(200)))))
}

async fn metrics(State(d): State<St>, h: HeaderMap) -> R<Response> {
    if !d.cur.read().expect("config").cfg.api.metrics_public {
        need(&d, &h, Role::Readonly, false)?;
    }
    let host = d.host.sample(d.started.elapsed().as_secs());
    let codecs: Vec<(String, Option<olu_codec::dvsi::DeviceStatus>)> = d.cur.read().expect("config").registry.providers().map(|p| (p.name().to_string(), p.device_status())).collect();
    let body = crate::metrics::render(&d.status.read().expect("status lock"), &host, &codecs);
    Ok(([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body).into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn guests_see_no_address_inside_text() {
        let mut v = serde_json::json!({
            "A": { "state": "target 192.0.2.7:54013", "listen": "0.0.0.0:62031", "rx_packets": 5 },
            "B": { "state": "linked to xlx.example.org:30001, module C" },
            "C": { "state": "no answer (192.0.2.8)", "clients": [{ "peer": "192.0.2.9:4569", "remote": "512294", "note": "via [2001:db8::1]:4569" }] },
            "F": { "state": "lost 192.0.2.11: timed out at 192.0.2.12." },
            "D": "192.0.2.10",
            "E": "2001:db8::2",
        });
        super::redact(&mut v);
        assert_eq!(v["A"], serde_json::json!({ "state": "target (address hidden)", "listen": "", "rx_packets": 5 }));
        assert_eq!(v["B"]["state"], "linked to (address hidden), module C");
        assert_eq!(v["C"]["state"], "no answer ((address hidden))");
        assert_eq!(v["C"]["clients"][0], serde_json::json!({ "peer": "", "remote": "512294", "note": "via (address hidden)" }));
        assert_eq!(v["F"]["state"], "lost (address hidden): timed out at (address hidden).");
        assert_eq!((v["D"].as_str(), v["E"].as_str()), (Some(""), Some("")));
        // Ordinary text is left as it is.
        for t in ["TG 440: 1 gateways", "logged in, 0 station(s)", "T2285,T42242", "until 12:30", "REF:A", "nasouth.echolink.org", "KC0ABC  B", "v1.2.3"] {
            let mut v = serde_json::json!(t);
            super::redact(&mut v);
            assert_eq!(v, t);
        }
    }

    #[tokio::test]
    async fn cookie_logout_enforces_csrf_on_the_router() {
        use super::*;
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!("olu-router-logout-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("users.toml");
        let cfg = olu_config::Config::from_toml(&format!("version = 1\n[api]\nusers_file = {:?}\n", path.to_str().unwrap())).unwrap();
        let daemon = Daemon::new(cfg, String::new(), None, Default::default()).unwrap();
        daemon.auth.add_user("user", Role::Admin, "a test password").unwrap();
        let (token, _) = daemon.auth.login("user", "a test password", std::net::Ipv4Addr::LOCALHOST.into()).unwrap();
        let app = router(daemon.clone(), false);
        let request = || Request::post("/api/v1/auth/logout").header(header::COOKIE, format!("{COOKIE}={token}"));
        let no_csrf = app.clone().oneshot(request().body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let no_cookie = app.clone().oneshot(Request::post("/api/v1/auth/logout").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(no_cookie.status(), StatusCode::FORBIDDEN);
        assert!(!no_cookie.headers().contains_key(header::SET_COOKIE));
        assert!(daemon.auth.active_principal(&token).is_some());
        let with_csrf = app.oneshot(request().header("x-olu-csrf", "1").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(with_csrf.status(), StatusCode::OK);
        assert!(daemon.auth.active_principal(&token).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn keys_patch_accepts_value_only_on_the_router() {
        use super::*;
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!("olu-router-keys-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let keys = dir.join("keys.env");
        std::fs::write(&keys, "# dedicated file\r\nEXAMPLE=before\r\nOTHER=kept\r\n").unwrap();
        let users = dir.join("users.toml");
        let text = format!("version = 1\n[api]\nusers_file = {:?}\nkeys_file = {:?}\n", users.to_str().unwrap(), keys.to_str().unwrap());
        let cfg = olu_config::Config::from_toml(&text).unwrap();
        let daemon = Daemon::new(cfg, text, None, Default::default()).unwrap();
        let readonly = daemon.auth.add_token("read", Role::Readonly).unwrap();
        let admin = daemon.auth.add_token("admin", Role::Admin).unwrap();
        let app = router(daemon, false);
        let request = |token: &str| {
            let mut req = Request::patch("/api/v1/keys/EXAMPLE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"value":"after"}"#)).unwrap();
            req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
            req
        };
        let denied = app.clone().oneshot(request(&readonly)).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let updated = app.oneshot(request(&admin)).await.unwrap();
        assert_eq!(updated.status(), StatusCode::OK);
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "# dedicated file\r\nEXAMPLE=after\r\nOTHER=kept\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(keys).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn openapi_documents_every_path() {
        let v: serde_json::Value = serde_json::from_str(include_str!("openapi.json")).expect("valid JSON");
        let paths = v["paths"].as_object().expect("paths");
        for p in super::PATHS {
            assert!(paths.contains_key(*p), "{p} missing from openapi.json");
        }
        for p in paths.keys() {
            assert!(super::PATHS.contains(&p.as_str()), "{p} documented but not served");
        }
    }
}
