//! The console: state, drawing and keys. Everything it shows and changes goes through the
//! management API, so it has the same permissions, checks and audit trail as the web UI.

use crate::client::{seg, ApiError, Client};
use crate::fmt::{bytes, clock, duration, is_up};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Sparkline, Table, TableState, Tabs, Wrap};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Role {
    Readonly,
    Operator,
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Role {
        match s {
            "admin" => Role::Admin,
            "operator" => Role::Operator,
            _ => Role::Readonly,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Role::Readonly => "readonly",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Dashboard,
    Systems,
    Routing,
    Codecs,
    Host,
    Logs,
    Config,
    Users,
    Audit,
}

pub const TABS: [Tab; 9] = [Tab::Dashboard, Tab::Systems, Tab::Routing, Tab::Codecs, Tab::Host, Tab::Logs, Tab::Config, Tab::Users, Tab::Audit];

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Systems => "Systems",
            Tab::Routing => "Routing",
            Tab::Codecs => "Codecs",
            Tab::Host => "Host",
            Tab::Logs => "Logs",
            Tab::Config => "Config",
            Tab::Users => "Users",
            Tab::Audit => "Audit",
        }
    }

    fn needs(self) -> Role {
        match self {
            Tab::Config | Tab::Audit => Role::Admin,
            _ => Role::Readonly,
        }
    }

    pub fn index(self) -> usize {
        TABS.iter().position(|t| *t == self).unwrap_or(0)
    }
}

/// What to fetch for a tab, as (key, path). Logs are fetched separately (incrementally).
pub fn fetches(tab: Tab, role: Role) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![("systems", "/api/v1/systems"), ("active", "/api/v1/calls/active"), ("warnings", "/api/v1/warnings")];
    match tab {
        Tab::Dashboard => v.extend([("lastheard", "/api/v1/lastheard"), ("host", "/api/v1/host"), ("topology", "/api/v1/topology")]),
        Tab::Systems | Tab::Routing => v.push(("topology", "/api/v1/topology")),
        Tab::Codecs => v.push(("codecs", "/api/v1/codecs")),
        Tab::Host => v.push(("host", "/api/v1/host")),
        Tab::Logs => {}
        Tab::Config => v.extend([("config", "/api/v1/config"), ("backups", "/api/v1/config/backups")]),
        Tab::Users if role == Role::Admin => v.extend([("users", "/api/v1/users"), ("tokens", "/api/v1/tokens")]),
        Tab::Users => {}
        Tab::Audit => v.push(("audit", "/api/v1/audit?limit=500")),
    }
    v
}

/// Results from the poller.
pub enum Update {
    Data(&'static str, Result<Value, ApiError>),
    Logs(Vec<Value>),
}

/// Something to edit in `$EDITOR` (the terminal is handed over while it runs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditJob {
    Config(String),
    Item { kind: String, name: String, text: String, new: bool },
}

impl EditJob {
    pub fn text(&self) -> &str {
        match self {
            EditJob::Config(t) => t,
            EditJob::Item { text, .. } => text,
        }
    }
}

#[derive(Debug, Clone)]
enum Action {
    SetEnabled(String, bool),
    Reload,
    ApplyConfig(String),
    PutItem(String, String, Value),
    DeleteItem(String, String),
    Rollback(String),
    DeleteUser(String),
    RevokeToken(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormKind {
    RouteTest,
    NewBridge,
    AddUser,
    SetPassword,
    SetRole,
    NewToken,
    OwnPassword,
}

struct Field {
    label: &'static str,
    value: String,
    secret: bool,
    choices: Vec<String>,
}

impl Field {
    fn text(label: &'static str, value: &str) -> Field {
        Field { label, value: value.into(), secret: false, choices: vec![] }
    }
    fn secret(label: &'static str) -> Field {
        Field { label, value: String::new(), secret: true, choices: vec![] }
    }
    fn choice(label: &'static str, choices: &[&str], value: &str) -> Field {
        Field { label, value: value.into(), secret: false, choices: choices.iter().map(|s| s.to_string()).collect() }
    }
}

enum Modal {
    Text { title: String, lines: Vec<Line<'static>>, scroll: u16 },
    Confirm { title: String, lines: Vec<Line<'static>>, action: Action },
    Form { title: String, kind: FormKind, fields: Vec<Field>, focus: usize, target: String },
    Help,
}

const BRIDGE_KINDS: [&str; 8] = ["bridge", "m17_bridge", "dstar_bridge", "ysf_bridge", "nxdn_bridge", "p25_bridge", "analog_bridge", "cross_bridge"];

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "bridge" => "DMR",
        "m17_bridge" => "M17",
        "dstar_bridge" => "D-STAR",
        "ysf_bridge" => "YSF",
        "nxdn_bridge" => "NXDN",
        "p25_bridge" => "P25",
        "analog_bridge" => "analog",
        "cross_bridge" => "cross-mode",
        _ => "?",
    }
}

const LOG_CAP: usize = 2000;
const LEVELS: [&str; 3] = ["INFO", "WARN", "ERROR"];

pub struct App {
    pub client: Client,
    pub user: String,
    pub role: Role,
    tab: Tab,
    data: HashMap<&'static str, Value>,
    errors: HashMap<&'static str, String>,
    logs: Vec<Value>,
    log_level: usize,
    log_follow: bool,
    sel: [usize; 9],
    users_focus: usize,
    backups_view: bool,
    config_scroll: u16,
    draft: Option<String>,
    modal: Option<Modal>,
    status: Option<(String, bool, Instant)>,
    /// Set when the user asked to edit something; the caller runs the editor and calls `edited`.
    pub edit: Option<EditJob>,
    pub quit: bool,
    wake: bool,
    cpu_hist: Vec<u64>,
    prev_host: Option<(Instant, Value)>,
    rates: HashMap<String, (f64, f64)>,
    pub expired: bool,
}

impl App {
    pub fn new(client: Client, user: &str, role: Role) -> App {
        App {
            client,
            user: user.into(),
            role,
            tab: Tab::Dashboard,
            data: HashMap::new(),
            errors: HashMap::new(),
            logs: vec![],
            log_level: 0,
            log_follow: true,
            sel: [0; 9],
            users_focus: 0,
            backups_view: false,
            config_scroll: 0,
            draft: None,
            modal: None,
            status: None,
            edit: None,
            quit: false,
            wake: false,
            cpu_hist: vec![],
            prev_host: None,
            rates: HashMap::new(),
            expired: false,
        }
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// True once after something changed that should be fetched again at once.
    pub fn take_wake(&mut self) -> bool {
        std::mem::take(&mut self.wake)
    }

    pub fn visible_tabs(&self) -> Vec<Tab> {
        TABS.iter().copied().filter(|t| self.role >= t.needs()).collect()
    }

    pub fn set_tab(&mut self, t: Tab) {
        if self.role >= t.needs() && self.tab != t {
            self.tab = t;
            self.wake = true;
        }
    }

    pub fn has_modal(&self) -> bool {
        self.modal.is_some()
    }

    /// Takes a poller result.
    pub fn update(&mut self, u: Update) {
        match u {
            Update::Data(key, Ok(v)) => {
                self.errors.remove(key);
                if key == "host" {
                    self.host_sample(&v);
                }
                self.data.insert(key, v);
            }
            Update::Data(key, Err(e)) => {
                if e.status == 401 {
                    self.expired = true;
                }
                self.errors.insert(key, e.to_string());
            }
            Update::Logs(lines) => {
                self.logs.extend(lines);
                if self.logs.len() > LOG_CAP {
                    let cut = self.logs.len() - LOG_CAP;
                    self.logs.drain(..cut);
                }
            }
        }
    }

    fn host_sample(&mut self, v: &Value) {
        if let Some(c) = v["cpu_percent"].as_f64() {
            self.cpu_hist.push(c.round() as u64);
            if self.cpu_hist.len() > 120 {
                self.cpu_hist.remove(0);
            }
        }
        let now = Instant::now();
        if let Some((t, prev)) = &self.prev_host {
            let dt = now.duration_since(*t).as_secs_f64();
            if dt > 0.2 {
                for i in v["interfaces"].as_array().into_iter().flatten() {
                    let name = i["name"].as_str().unwrap_or_default();
                    if let Some(p) = prev["interfaces"].as_array().and_then(|a| a.iter().find(|p| p["name"] == i["name"])) {
                        let d = |k: &str| (i[k].as_u64().unwrap_or(0).saturating_sub(p[k].as_u64().unwrap_or(0))) as f64 / dt;
                        self.rates.insert(name.to_string(), (d("rx_bytes"), d("tx_bytes")));
                    }
                }
            }
        }
        self.prev_host = Some((now, v.clone()));
    }

    fn say(&mut self, msg: impl Into<String>, error: bool) {
        self.status = Some((msg.into(), error, Instant::now()));
    }

    fn sel(&self) -> usize {
        self.sel[self.tab.index()]
    }

    // ---------------------------------------------------------------- data views

    fn arr(&self, key: &str) -> Vec<Value> {
        self.data.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }

    /// Every configured system (with its live status), then live-only ones (transcoders).
    fn system_rows(&self) -> Vec<(String, Value, Value)> {
        let live = self.data.get("systems").and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let mut rows: Vec<(String, Value, Value)> = vec![];
        let topo = self.data.get("topology").map(|t| t["systems"].as_array().cloned().unwrap_or_default()).unwrap_or_default();
        for t in &topo {
            let name = t["name"].as_str().unwrap_or_default().to_string();
            let l = live.get(&name).cloned().unwrap_or(Value::Null);
            rows.push((name, t.clone(), l));
        }
        for (name, l) in &live {
            if !rows.iter().any(|r| &r.0 == name) {
                rows.push((name.clone(), json!({ "name": name, "enabled": true, "mode": l["mode"], "state": l["state"] }), l.clone()));
            }
        }
        rows
    }

    fn bridges(&self) -> Vec<Value> {
        self.data.get("topology").and_then(|t| t["bridges"].as_array().cloned()).unwrap_or_default()
    }

    fn shown_logs(&self) -> Vec<&Value> {
        let min = self.log_level;
        self.logs.iter().filter(|l| LEVELS.iter().position(|x| Some(*x) == l["level"].as_str()).unwrap_or(0) >= min).collect()
    }

    fn audit_rows(&self) -> Vec<Value> {
        let mut a = self.arr("audit");
        a.sort_by(|x, y| y["time_unix_ms"].as_u64().cmp(&x["time_unix_ms"].as_u64()));
        a
    }

    fn list_len(&self) -> usize {
        match self.tab {
            Tab::Systems => self.system_rows().len(),
            Tab::Routing => self.bridges().len(),
            Tab::Logs => self.shown_logs().len(),
            Tab::Config if self.backups_view => self.arr("backups").len(),
            Tab::Users => self.arr(if self.users_focus == 0 { "users" } else { "tokens" }).len(),
            Tab::Audit => self.audit_rows().len(),
            Tab::Dashboard => self.arr("lastheard").len(),
            _ => 0,
        }
    }

    fn move_sel(&mut self, delta: i64) {
        if self.tab == Tab::Config && !self.backups_view {
            self.config_scroll = (self.config_scroll as i64 + delta).max(0) as u16;
            return;
        }
        let n = self.list_len();
        if self.tab == Tab::Logs {
            self.log_follow = false;
        }
        let i = &mut self.sel[self.tab.index()];
        if n == 0 {
            *i = 0;
            return;
        }
        let cur = if self.tab == Tab::Logs && *i >= n { n as i64 - 1 } else { *i as i64 };
        *i = (cur + delta).clamp(0, n as i64 - 1) as usize;
    }

    // ---------------------------------------------------------------- keys

    pub fn key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.modal.is_some() {
            self.modal_key(k);
            return;
        }
        let tabs = self.visible_tabs();
        let pos = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') | KeyCode::F(1) => self.modal = Some(Modal::Help),
            KeyCode::Tab => self.set_tab(tabs[(pos + 1) % tabs.len()]),
            KeyCode::BackTab => self.set_tab(tabs[(pos + tabs.len() - 1) % tabs.len()]),
            KeyCode::Char(c @ '1'..='9') => {
                if let Some(t) = tabs.get(c as usize - '1' as usize) {
                    self.set_tab(*t);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-15),
            KeyCode::PageDown => self.move_sel(15),
            KeyCode::Home | KeyCode::Char('g') => self.move_sel(-1_000_000),
            KeyCode::End | KeyCode::Char('G') => {
                self.move_sel(1_000_000);
                if self.tab == Tab::Logs {
                    self.log_follow = true;
                }
            }
            KeyCode::Char('r') => {
                self.wake = true;
                self.say("Refreshing", false);
            }
            KeyCode::Char('P') => self.form(FormKind::OwnPassword, String::new()),
            _ => self.tab_key(k),
        }
    }

    fn need(&mut self, r: Role) -> bool {
        if self.role >= r {
            true
        } else {
            self.say(format!("Needs the {} role", r.name()), true);
            false
        }
    }

    fn tab_key(&mut self, k: KeyEvent) {
        match (self.tab, k.code) {
            (Tab::Systems, KeyCode::Enter) => self.system_detail(),
            (Tab::Systems, KeyCode::Char('e')) if self.need(Role::Operator) => {
                let rows = self.system_rows();
                let Some((name, t, _)) = rows.get(self.sel()) else { return };
                if name.starts_with("xc:") {
                    return self.say("A transcoder belongs to its cross bridge: edit the bridge in Routing", true);
                }
                let enable = !t["enabled"].as_bool().unwrap_or(true);
                let verb = if enable { "Enable" } else { "Disable" };
                self.modal = Some(Modal::Confirm {
                    title: format!("{verb} {name}?"),
                    lines: vec![Line::from("This saves the configuration (a backup is kept) and restarts every system briefly.")],
                    action: Action::SetEnabled(name.clone(), enable),
                });
            }
            (Tab::Systems | Tab::Config, KeyCode::Char('R')) if self.need(Role::Operator) => {
                self.modal = Some(Modal::Confirm {
                    title: "Reload the configuration file?".into(),
                    lines: vec![Line::from("Reads the file from disk, checks it and applies it (every system restarts briefly).")],
                    action: Action::Reload,
                });
            }
            (Tab::Routing, KeyCode::Char('t')) => self.form(FormKind::RouteTest, String::new()),
            (Tab::Routing, KeyCode::Enter | KeyCode::Char('e')) if self.need(Role::Admin) => {
                let Some(b) = self.bridges().get(self.sel()).cloned() else { return };
                let (kind, name) = (b["kind"].as_str().unwrap_or_default().to_string(), b["name"].as_str().unwrap_or_default().to_string());
                match self.client.get(&format!("/api/v1/config/items/{}/{}", seg(&kind), seg(&name))) {
                    Ok(v) => match item_to_toml(&v) {
                        Ok(text) => self.edit = Some(EditJob::Item { kind, name, text, new: false }),
                        Err(e) => self.say(e, true),
                    },
                    Err(e) => self.say(e.to_string(), true),
                }
            }
            (Tab::Routing, KeyCode::Char('n')) if self.need(Role::Admin) => self.form(FormKind::NewBridge, String::new()),
            (Tab::Routing, KeyCode::Char('d')) if self.need(Role::Admin) => {
                let Some(b) = self.bridges().get(self.sel()).cloned() else { return };
                let (kind, name) = (b["kind"].as_str().unwrap_or_default().to_string(), b["name"].as_str().unwrap_or_default().to_string());
                self.modal = Some(Modal::Confirm {
                    title: format!("Delete {} bridge {name}?", kind_label(&kind)),
                    lines: vec![Line::from("This saves the configuration (a backup is kept) and restarts every system briefly.")],
                    action: Action::DeleteItem(kind, name),
                });
            }
            (Tab::Logs, KeyCode::Char('l')) => {
                self.log_level = (self.log_level + 1) % LEVELS.len();
                self.log_follow = true;
                self.say(format!("Showing {} and above", LEVELS[self.log_level]), false);
            }
            (Tab::Logs, KeyCode::Char('f')) => {
                self.log_follow = true;
            }
            (Tab::Config, KeyCode::Char('b')) => {
                self.backups_view = !self.backups_view;
            }
            (Tab::Config, KeyCode::Char('e')) if !self.backups_view => {
                let text = self.draft.clone().or_else(|| self.data.get("config").and_then(|c| c["text"].as_str().map(str::to_string)));
                match text {
                    Some(t) => self.edit = Some(EditJob::Config(t)),
                    None => self.say("The configuration has not loaded yet", true),
                }
            }
            (Tab::Config, KeyCode::Char('c')) if !self.backups_view => {
                let text = self.draft.clone().or_else(|| self.data.get("config").and_then(|c| c["text"].as_str().map(str::to_string)));
                if let Some(t) = text {
                    self.check_config(&t, false);
                }
            }
            (Tab::Config, KeyCode::Char('a')) if !self.backups_view => match self.draft.clone() {
                Some(t) => self.check_config(&t, true),
                None => self.say("No edits to apply: press e to edit", true),
            },
            (Tab::Config, KeyCode::Char('D')) if !self.backups_view => {
                if self.draft.take().is_some() {
                    self.say("Edits discarded", false);
                }
            }
            (Tab::Config, KeyCode::Enter) if self.backups_view => {
                let Some(b) = self.arr("backups").get(self.sel()).cloned() else { return };
                let name = b["name"].as_str().unwrap_or_default().to_string();
                match self.client.get(&format!("/api/v1/config/backups/{}", seg(&name))) {
                    Ok(v) => self.text(&name, v["text"].as_str().unwrap_or_default().lines().map(|l| Line::from(l.to_string())).collect()),
                    Err(e) => self.say(e.to_string(), true),
                }
            }
            (Tab::Config, KeyCode::Char('x')) if self.backups_view => {
                let Some(b) = self.arr("backups").get(self.sel()).cloned() else { return };
                let name = b["name"].as_str().unwrap_or_default().to_string();
                self.modal = Some(Modal::Confirm {
                    title: format!("Restore {name}?"),
                    lines: vec![Line::from("The current file is backed up first; the restored one is checked and applied.")],
                    action: Action::Rollback(name),
                });
            }
            (Tab::Users, KeyCode::Left | KeyCode::Right | KeyCode::Char('h') | KeyCode::Char('l')) if self.role == Role::Admin => {
                self.users_focus ^= 1;
            }
            (Tab::Users, KeyCode::Char('a')) if self.need(Role::Admin) => {
                self.form(if self.users_focus == 0 { FormKind::AddUser } else { FormKind::NewToken }, String::new());
            }
            (Tab::Users, KeyCode::Char('p')) if self.users_focus == 0 && self.need(Role::Admin) => {
                if let Some(u) = self.arr("users").get(self.sel()).and_then(|u| u["name"].as_str().map(str::to_string)) {
                    self.form(FormKind::SetPassword, u);
                }
            }
            (Tab::Users, KeyCode::Char('o')) if self.users_focus == 0 && self.need(Role::Admin) => {
                if let Some(u) = self.arr("users").get(self.sel()).and_then(|u| u["name"].as_str().map(str::to_string)) {
                    self.form(FormKind::SetRole, u);
                }
            }
            (Tab::Users, KeyCode::Char('d')) if self.need(Role::Admin) => {
                let key = if self.users_focus == 0 { "users" } else { "tokens" };
                let Some(n) = self.arr(key).get(self.sel()).and_then(|u| u["name"].as_str().map(str::to_string)) else { return };
                self.modal = Some(if self.users_focus == 0 {
                    Modal::Confirm { title: format!("Delete user {n}?"), lines: vec![Line::from("Their sessions end at once.")], action: Action::DeleteUser(n) }
                } else {
                    Modal::Confirm { title: format!("Revoke token {n}?"), lines: vec![Line::from("Anything using it stops working at once.")], action: Action::RevokeToken(n) }
                });
            }
            _ => {}
        }
    }

    fn system_detail(&mut self) {
        let rows = self.system_rows();
        let Some((name, t, l)) = rows.get(self.sel()).cloned() else { return };
        let mut lines = vec![
            kv("Mode", t["mode"].as_str().or(l["mode"].as_str()).unwrap_or("-")),
            kv("State", l["state"].as_str().or(t["state"].as_str()).unwrap_or("-")),
            kv("Enabled", if t["enabled"].as_bool().unwrap_or(true) { "yes" } else { "no" }),
            kv("Listen", l["listen"].as_str().or(t["listen"].as_str()).unwrap_or("-")),
            kv("Packets", &format!("rx {}  tx {}  malformed {}  queue drops {}", l["rx_packets"], l["tx_packets"], l["dropped_malformed"], l["dropped_queue_full"])),
            kv("Blocked", &format!("denied {}  over the packet rate {}  call rules {}", l["dropped_denied"].as_u64().unwrap_or(0), l["dropped_rate_limited"].as_u64().unwrap_or(0), l["dropped_filtered"].as_u64().unwrap_or(0))),
        ];
        let peers = l["peers"].as_array().cloned().unwrap_or_default();
        if !peers.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from("Peers").bold());
            for p in peers {
                lines.push(Line::from(format!("  {}  {}  {}  {}  pings {}", p["peer_id"], p["callsign"].as_str().unwrap_or(""), p["address"].as_str().unwrap_or(""), p["state"].as_str().unwrap_or(""), p["pings_received"])));
            }
        }
        if !l["clients"].is_null() && l["clients"] != json!([]) && l["clients"] != json!({}) {
            lines.push(Line::from(""));
            lines.push(Line::from(if name.starts_with("xc:") { "Load" } else { "Clients" }).bold());
            for s in serde_json::to_string_pretty(&l["clients"]).unwrap_or_default().lines() {
                lines.push(Line::from(format!("  {s}")));
            }
        }
        self.text(&name, lines);
    }

    fn text(&mut self, title: &str, lines: Vec<Line<'static>>) {
        self.modal = Some(Modal::Text { title: title.into(), lines, scroll: 0 });
    }

    fn form(&mut self, kind: FormKind, target: String) {
        let systems: Vec<String> = self.system_rows().into_iter().map(|r| r.0).filter(|n| !n.starts_with("xc:")).collect();
        let first = systems.first().cloned().unwrap_or_default();
        let (title, fields) = match kind {
            FormKind::RouteTest => (
                "Route test (nothing is sent)".to_string(),
                vec![
                    Field { label: "From system", value: first, secret: false, choices: systems },
                    Field::text("DMR talkgroup", ""),
                    Field::choice("DMR slot", &["1", "2"], "1"),
                    Field::text("Module / room", ""),
                ],
            ),
            FormKind::NewBridge => ("New bridge".to_string(), vec![Field::choice("Kind", &BRIDGE_KINDS, "m17_bridge"), Field::text("Name", "")]),
            FormKind::AddUser => ("Add user".to_string(), vec![Field::text("Name", ""), Field::choice("Role", &["readonly", "operator", "admin"], "readonly"), Field::secret("Password (10+ characters)")]),
            FormKind::SetPassword => (format!("New password for {target}"), vec![Field::secret("Password (10+ characters)")]),
            FormKind::SetRole => {
                let cur = self.arr("users").iter().find(|u| u["name"] == target.as_str()).and_then(|u| u["role"].as_str().map(str::to_string)).unwrap_or_else(|| "readonly".into());
                (format!("Role for {target}"), vec![Field::choice("Role", &["readonly", "operator", "admin"], &cur)])
            }
            FormKind::NewToken => ("New API token".to_string(), vec![Field::text("Name", ""), Field::choice("Role", &["readonly", "operator", "admin"], "readonly")]),
            FormKind::OwnPassword => (format!("Change your password ({})", self.user), vec![Field::secret("Current password"), Field::secret("New password (10+ characters)")]),
        };
        self.modal = Some(Modal::Form { title, kind, fields, focus: 0, target });
    }

    fn modal_key(&mut self, k: KeyEvent) {
        let Some(m) = self.modal.as_mut() else { return };
        match m {
            Modal::Help => self.modal = None,
            Modal::Text { scroll, .. } => match k.code {
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *scroll += 1,
                KeyCode::PageUp => *scroll = scroll.saturating_sub(15),
                KeyCode::PageDown | KeyCode::Char(' ') => *scroll += 15,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.modal = None,
                _ => {}
            },
            Modal::Confirm { .. } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    if let Some(Modal::Confirm { action, .. }) = self.modal.take() {
                        self.run(action);
                    }
                }
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => self.modal = None,
                _ => {}
            },
            Modal::Form { fields, focus, .. } => {
                let f = &mut fields[*focus];
                match k.code {
                    KeyCode::Esc => self.modal = None,
                    KeyCode::Tab | KeyCode::Down => *focus = (*focus + 1) % fields.len(),
                    KeyCode::BackTab | KeyCode::Up => *focus = (*focus + fields.len() - 1) % fields.len(),
                    KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if !f.choices.is_empty() => {
                        let i = f.choices.iter().position(|c| *c == f.value).unwrap_or(0) as i64;
                        let d = if k.code == KeyCode::Left { -1 } else { 1 };
                        let n = f.choices.len() as i64;
                        f.value = f.choices[((i + d).rem_euclid(n)) as usize].clone();
                    }
                    KeyCode::Backspace if f.choices.is_empty() => {
                        f.value.pop();
                    }
                    KeyCode::Char(c) if f.choices.is_empty() && !k.modifiers.contains(KeyModifiers::CONTROL) => f.value.push(c),
                    KeyCode::Enter => {
                        if let Some(Modal::Form { kind, fields, target, .. }) = self.modal.take() {
                            let vals: Vec<String> = fields.into_iter().map(|f| f.value).collect();
                            self.submit(kind, &vals, &target);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn submit(&mut self, kind: FormKind, v: &[String], target: &str) {
        let r = match kind {
            FormKind::RouteTest => {
                let tg = v[1].trim();
                let tg: Option<u32> = if tg.is_empty() {
                    None
                } else {
                    match tg.parse() {
                        Ok(n) => Some(n),
                        Err(_) => return self.say("The talkgroup must be a number", true),
                    }
                };
                let room = v[3].trim();
                let body = json!({ "system": v[0], "tg": tg, "slot": v[2].parse::<u8>().unwrap_or(1), "room": if room.is_empty() { None } else { Some(room) } });
                match self.client.call("POST", "/api/v1/routes/test", Some(&body)) {
                    Ok(r) => {
                        let lines = route_lines(&r);
                        self.text("Route test", lines);
                        return;
                    }
                    Err(e) => Err(e),
                }
            }
            FormKind::NewBridge => {
                let name = v[1].trim();
                if name.is_empty() {
                    return self.say("A bridge needs a name", true);
                }
                if self.bridges().iter().any(|b| b["kind"] == v[0].as_str() && b["name"] == name) {
                    return self.say(format!("{} bridge {name} already exists", kind_label(&v[0])), true);
                }
                let systems: Vec<String> = self.system_rows().into_iter().map(|r| r.0).filter(|n| !n.starts_with("xc:")).collect();
                self.edit = Some(EditJob::Item { kind: v[0].clone(), name: name.into(), text: template(&v[0], name, &systems), new: true });
                return;
            }
            FormKind::AddUser => self.client.call("POST", "/api/v1/users", Some(&json!({ "name": v[0].trim(), "role": v[1], "password": v[2] }))).map(|_| format!("Added user {}", v[0].trim())),
            FormKind::SetPassword => self.client.call("PATCH", &format!("/api/v1/users/{}", seg(target)), Some(&json!({ "password": v[0] }))).map(|_| format!("Password changed for {target}")),
            FormKind::SetRole => self.client.call("PATCH", &format!("/api/v1/users/{}", seg(target)), Some(&json!({ "role": v[0] }))).map(|_| format!("{target} is now {}", v[0])),
            FormKind::NewToken => match self.client.call("POST", "/api/v1/tokens", Some(&json!({ "name": v[0].trim(), "role": v[1] }))) {
                Ok(t) => {
                    self.wake = true;
                    let tok = t["token"].as_str().unwrap_or_default().to_string();
                    self.text(
                        "New API token: shown once",
                        vec![
                            Line::from(format!("Token {} ({})", v[0].trim(), v[1])),
                            Line::from(""),
                            Line::from(tok).bold(),
                            Line::from(""),
                            Line::from("Store it now: olud keeps only its hash. Send it as"),
                            Line::from("  Authorization: Bearer <token>"),
                        ],
                    );
                    return;
                }
                Err(e) => Err(e),
            },
            FormKind::OwnPassword => match self.client.call("POST", "/api/v1/auth/password", Some(&json!({ "old": v[0], "new": v[1] }))) {
                Ok(_) => {
                    self.say("Password changed. Your sessions were ended: log in again next time.", false);
                    return;
                }
                Err(e) => Err(e),
            },
        };
        self.wake = true;
        match r {
            Ok(m) => self.say(m, false),
            Err(e) => self.say(e.to_string(), true),
        }
    }

    /// Checks a configuration; with `then_apply`, asks to apply it when it is valid.
    fn check_config(&mut self, text: &str, then_apply: bool) {
        match self.client.call("POST", "/api/v1/config/check", Some(&json!({ "text": text }))) {
            Ok(r) => {
                let mut lines = report_lines(&r);
                if then_apply {
                    lines.push(Line::from(""));
                    lines.push(Line::from("Applying saves the file (a backup is kept) and restarts every system briefly."));
                    self.modal = Some(Modal::Confirm { title: "Valid. Apply it?".into(), lines, action: Action::ApplyConfig(text.to_string()) });
                } else {
                    self.text("Valid", lines);
                }
            }
            Err(e) => self.text("Not valid", vec![Line::from(e.message).red(), Line::from(""), Line::from("Press e to edit again.")]),
        }
    }

    fn run(&mut self, a: Action) {
        self.wake = true;
        let (title, r) = match &a {
            Action::SetEnabled(name, on) => (format!("{} {name}", if *on { "Enabled" } else { "Disabled" }), self.client.call("PUT", &format!("/api/v1/systems/{}/enabled", seg(name)), Some(&json!({ "enabled": on })))),
            Action::Reload => ("Reloaded".into(), self.client.call("POST", "/api/v1/config/reload", None)),
            Action::ApplyConfig(text) => ("Applied".into(), self.client.call("PUT", "/api/v1/config", Some(&json!({ "text": text })))),
            Action::PutItem(kind, name, body) => (format!("Saved {} bridge {name}", kind_label(kind)), self.client.call("PUT", &format!("/api/v1/config/items/{}/{}", seg(kind), seg(name)), Some(body))),
            Action::DeleteItem(kind, name) => (format!("Deleted {} bridge {name}", kind_label(kind)), self.client.call("DELETE", &format!("/api/v1/config/items/{}/{}", seg(kind), seg(name)), None)),
            Action::Rollback(name) => (format!("Restored {name}"), self.client.call("POST", "/api/v1/config/rollback", Some(&json!({ "name": name })))),
            Action::DeleteUser(n) => (format!("Deleted user {n}"), self.client.call("DELETE", &format!("/api/v1/users/{}", seg(n)), None)),
            Action::RevokeToken(n) => (format!("Revoked token {n}"), self.client.call("DELETE", &format!("/api/v1/tokens/{}", seg(n)), None)),
        };
        match r {
            Ok(rep) if rep.get("applied").is_some() => {
                if matches!(a, Action::ApplyConfig(_)) {
                    self.draft = None;
                }
                self.text(&title, report_lines(&rep));
            }
            Ok(_) => self.say(title, false),
            Err(e) => {
                let mut lines = vec![Line::from(e.to_string()).red()];
                if matches!(a, Action::ApplyConfig(_) | Action::PutItem(..)) {
                    lines.push(Line::from(""));
                    lines.push(Line::from("Nothing changed: the running configuration and the file are as they were."));
                }
                self.text("Failed", lines);
            }
        }
    }

    /// The editor finished: `text` is what was saved (None if the editor failed).
    pub fn edited(&mut self, job: EditJob, text: Result<String, String>) {
        let text = match text {
            Ok(t) => t,
            Err(e) => return self.say(format!("Editor: {e}"), true),
        };
        if text == job.text() {
            return self.say("No changes", false);
        }
        match job {
            EditJob::Config(_) => {
                self.draft = Some(text.clone());
                self.config_scroll = 0;
                self.check_config(&text, true);
            }
            EditJob::Item { kind, name, new, .. } => {
                let v = match toml_to_item(&text) {
                    Ok(v) => v,
                    Err(e) => return self.text("Not valid TOML", vec![Line::from(e).red(), Line::from(""), Line::from("Nothing was changed.")]),
                };
                let to = v["name"].as_str().unwrap_or(&name).to_string();
                if to != name {
                    return self.say("To rename a bridge, create a new one and delete the old one", true);
                }
                let mut body = v;
                if let Some(o) = body.as_object_mut() {
                    o.remove("name");
                }
                self.modal = Some(Modal::Confirm {
                    title: format!("{} {} bridge {name}?", if new { "Create" } else { "Save" }, kind_label(&kind)),
                    lines: vec![Line::from("This checks and saves the configuration (a backup is kept) and restarts every system briefly.")],
                    action: Action::PutItem(kind, name, body),
                });
            }
        }
    }

    // ---------------------------------------------------------------- drawing

    pub fn draw(&self, f: &mut Frame) {
        let [head, body, foot] = Layout::vertical([Constraint::Length(2), Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
        self.draw_head(f, head);
        if let Some(e) = self.errors.get("systems") {
            let msg = if self.expired { "Your session has ended: quit and log in again.".to_string() } else { e.clone() };
            f.render_widget(Paragraph::new(msg).red().block(Block::bordered().title("Not connected")).wrap(Wrap { trim: true }), body);
        } else {
            match self.tab {
                Tab::Dashboard => self.draw_dashboard(f, body),
                Tab::Systems => self.draw_systems(f, body),
                Tab::Routing => self.draw_routing(f, body),
                Tab::Codecs => self.draw_codecs(f, body),
                Tab::Host => self.draw_host(f, body),
                Tab::Logs => self.draw_logs(f, body),
                Tab::Config => self.draw_config(f, body),
                Tab::Users => self.draw_users(f, body),
                Tab::Audit => self.draw_audit(f, body),
            }
        }
        self.draw_foot(f, foot);
        if let Some(m) = &self.modal {
            self.draw_modal(f, m);
        }
    }

    fn draw_head(&self, f: &mut Frame, a: Rect) {
        let who = format!(" {} · {} · {} ", self.user, self.role.name(), self.client.base());
        let [l, r] = Layout::horizontal([Constraint::Min(10), Constraint::Length(who.chars().count() as u16 + 2)]).areas(a);
        let tabs = self.visible_tabs();
        let titles: Vec<Line> = tabs.iter().enumerate().map(|(i, t)| Line::from(vec![Span::from(format!("{}", i + 1)).dim(), Span::from(format!(" {}", t.title()))])).collect();
        let sel = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        f.render_widget(
            Tabs::new(titles).select(sel).highlight_style(Style::new().bold().reversed()).divider(" ").block(Block::new().borders(Borders::BOTTOM).title(Line::from(" OpenLink Universal ").bold())),
            l,
        );
        let ok = !self.errors.contains_key("systems");
        f.render_widget(Paragraph::new(Line::from(vec![Span::from("●").fg(if ok { Color::Green } else { Color::Red }), Span::from(who).dim()])).right_aligned().block(Block::new().borders(Borders::BOTTOM)), r);
    }

    fn hints(&self) -> &'static str {
        let op = self.role >= Role::Operator;
        let admin = self.role == Role::Admin;
        match self.tab {
            Tab::Systems if op => "↑↓ select · Enter details · e enable/disable · R reload file",
            Tab::Systems => "↑↓ select · Enter details",
            Tab::Routing if admin => "↑↓ select · Enter/e edit · n new · d delete · t route test",
            Tab::Routing => "↑↓ select · t route test",
            Tab::Logs => "↑↓ scroll · End/f follow · l level",
            Tab::Config if self.backups_view => "↑↓ select · Enter view · x restore · b back to the file",
            Tab::Config => "e edit · c check · a apply edits · D discard edits · R reload file · b backups · ↑↓ scroll",
            Tab::Users if admin => "←→ users/tokens · a add · d delete · p password · o role · P your password",
            Tab::Users => "P change your password",
            _ => "",
        }
    }

    fn draw_foot(&self, f: &mut Frame, a: Rect) {
        let line = match &self.status {
            Some((m, err, t)) if t.elapsed() < Duration::from_secs(8) => Line::from(m.clone()).fg(if *err { Color::Red } else { Color::Green }),
            _ => {
                let h = self.hints();
                Line::from(vec![Span::from(h), Span::from(if h.is_empty() { "" } else { " · " }), Span::from("Tab/1-9 pages · r refresh · ? help · q quit").dim()])
            }
        };
        f.render_widget(Paragraph::new(line), a);
    }

    fn draw_dashboard(&self, f: &mut Frame, a: Rect) {
        let [tiles, mid, low] = Layout::vertical([Constraint::Length(4), Constraint::Length(9), Constraint::Min(4)]).areas(a);
        let topo = self.data.get("topology").and_then(|t| t["systems"].as_array().cloned()).unwrap_or_default();
        let enabled: Vec<&Value> = topo.iter().filter(|s| s["enabled"].as_bool().unwrap_or(true)).collect();
        let up = enabled.iter().filter(|s| s["up"].as_bool().unwrap_or(false)).count();
        let active = self.arr("active");
        let now = crate::fmt::now_ms();
        let hour = self.arr("lastheard").iter().filter(|h| now.saturating_sub(h["time_unix_ms"].as_u64().unwrap_or(0)) < 3_600_000).count();
        let host = self.data.get("host").cloned().unwrap_or(Value::Null);
        let t = [
            ("Systems up", format!("{up} / {}", enabled.len()), if up == enabled.len() { "all up".to_string() } else { format!("{} not up", enabled.len() - up) }),
            ("On air", active.len().to_string(), String::new()),
            ("Calls, last hour", hour.to_string(), String::new()),
            ("CPU", host["cpu_percent"].as_f64().map_or("–".into(), |c| format!("{c:.1} %")), format!("{} cores", host["cpus"])),
            ("Memory", host["rss_bytes"].as_u64().map_or("–".into(), bytes), "resident".into()),
            ("Uptime", host["uptime_secs"].as_u64().map_or("–".into(), |s| duration(s * 1000)), String::new()),
        ];
        let cols = Layout::horizontal([Constraint::Ratio(1, 6); 6]).split(tiles);
        for (i, (label, val, sub)) in t.iter().enumerate() {
            let color = if i == 0 && up < enabled.len() { Color::Red } else if i == 1 && !active.is_empty() { Color::Green } else { Color::Reset };
            f.render_widget(Paragraph::new(vec![Line::from(val.clone()).bold().fg(color), Line::from(sub.clone()).dim()]).block(Block::bordered().title(*label)), cols[i]);
        }
        let [onair, warn] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(mid);
        f.render_widget(heard_table(&active, "On air", "Nobody is transmitting."), onair);
        let w = self.arr("warnings");
        let items: Vec<ListItem> = if w.is_empty() {
            vec![ListItem::new(Line::from("No warnings.").dim())]
        } else {
            w.iter().map(|x| ListItem::new(Line::from(vec![Span::from(format!("{:8} ", x["kind"].as_str().unwrap_or(""))).yellow(), Span::from(x["message"].as_str().unwrap_or("").to_string())]))).collect()
        };
        f.render_widget(List::new(items).block(Block::bordered().title("Warnings")), warn);
        // olud lists last heard newest first.
        f.render_widget(heard_table(&self.arr("lastheard"), "Last heard", "No calls heard since olud started."), low);
    }

    fn draw_systems(&self, f: &mut Frame, a: Rect) {
        let rows = self.system_rows();
        let body: Vec<Row> = rows
            .iter()
            .map(|(name, t, l)| {
                let enabled = t["enabled"].as_bool().unwrap_or(true);
                let state = l["state"].as_str().or(t["state"].as_str()).unwrap_or("-").to_string();
                let st = if !enabled {
                    Cell::from("disabled").dim()
                } else if is_up(&state) {
                    Cell::from(state).green()
                } else {
                    Cell::from(state).red()
                };
                let peers = l["peers"].as_array().map(|p| p.len()).unwrap_or(0);
                Row::new(vec![
                    Cell::from(name.clone()).bold(),
                    Cell::from(t["mode"].as_str().or(l["mode"].as_str()).unwrap_or("-").to_string()),
                    st,
                    Cell::from(if peers > 0 { peers.to_string() } else { String::new() }),
                    Cell::from(num(&l["rx_packets"])),
                    Cell::from(num(&l["tx_packets"])),
                    Cell::from(num(&serde_json::json!(l["dropped_denied"].as_u64().unwrap_or(0) + l["dropped_rate_limited"].as_u64().unwrap_or(0) + l["dropped_filtered"].as_u64().unwrap_or(0)))),
                    Cell::from(num(&l["dropped_malformed"])),
                    Cell::from(num(&l["dropped_queue_full"])),
                    Cell::from(l["listen"].as_str().unwrap_or("").to_string()).dim(),
                ])
            })
            .collect();
        let widths = [Constraint::Length(16), Constraint::Length(18), Constraint::Min(14), Constraint::Length(6), Constraint::Length(9), Constraint::Length(9), Constraint::Length(9), Constraint::Length(10), Constraint::Length(12), Constraint::Length(22)];
        let table = Table::new(body, widths)
            .header(Row::new(["System", "Mode", "State", "Peers", "Rx", "Tx", "Blocked", "Malformed", "Queue drops", "Listen"]).bold().underlined())
            .row_highlight_style(Style::new().reversed())
            .block(Block::bordered().title(format!("Systems ({})", rows.len())));
        f.render_stateful_widget(table, a, &mut TableState::default().with_selected(Some(self.sel())));
    }

    fn draw_routing(&self, f: &mut Frame, a: Rect) {
        let [left, right] = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(a);
        let bridges = self.bridges();
        let rows: Vec<Row> = bridges
            .iter()
            .map(|b| {
                let kind = b["kind"].as_str().unwrap_or_default();
                let k = Cell::from(kind_label(kind)).fg(if kind == "cross_bridge" { Color::Yellow } else { Color::Cyan });
                Row::new(vec![Cell::from(b["name"].as_str().unwrap_or_default().to_string()).bold(), k, Cell::from(b["members"].as_array().map_or(0, |m| m.len()).to_string())])
            })
            .collect();
        let table = Table::new(rows, [Constraint::Min(12), Constraint::Length(11), Constraint::Length(8)])
            .header(Row::new(["Bridge", "Kind", "Members"]).bold().underlined())
            .row_highlight_style(Style::new().reversed())
            .block(Block::bordered().title(format!("Bridges ({})", bridges.len())));
        f.render_stateful_widget(table, left, &mut TableState::default().with_selected(Some(self.sel())));

        let [members, warn] = Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(right);
        let systems = self.system_rows();
        let mut lines: Vec<Line> = vec![];
        let title = match bridges.get(self.sel()) {
            Some(b) => {
                for m in b["members"].as_array().into_iter().flatten() {
                    let m = m.as_str().unwrap_or_default();
                    let sys = m.trim_start_matches("xc:").split(':').next().unwrap_or_default();
                    let (mark, color) = match systems.iter().find(|r| r.0 == sys) {
                        Some((_, t, _)) if !t["enabled"].as_bool().unwrap_or(true) => ("disabled", Color::DarkGray),
                        Some((_, t, l)) => {
                            let st = l["state"].as_str().or(t["state"].as_str()).unwrap_or("");
                            if is_up(st) {
                                ("up", Color::Green)
                            } else {
                                ("not up", Color::Red)
                            }
                        }
                        None => ("unknown system", Color::Red),
                    };
                    lines.push(Line::from(vec![Span::from(format!("  {m:<28}")), Span::from(mark).fg(color)]));
                }
                let kind = b["kind"].as_str().unwrap_or_default();
                format!("{} · {} bridge", b["name"].as_str().unwrap_or_default(), kind_label(kind))
            }
            None => {
                lines.push(Line::from("No bridges.").dim());
                "Members".into()
            }
        };
        f.render_widget(Paragraph::new(lines).block(Block::bordered().title(title)), members);
        let w: Vec<ListItem> = self.arr("warnings").iter().filter(|x| matches!(x["kind"].as_str(), Some("loop" | "member" | "codec"))).map(|x| ListItem::new(Line::from(x["message"].as_str().unwrap_or("").to_string()).yellow())).collect();
        let w = if w.is_empty() { vec![ListItem::new(Line::from("No loops, missing members or missing codecs.").dim())] } else { w };
        f.render_widget(List::new(w).block(Block::bordered().title("Routing warnings")), warn);
    }

    fn draw_codecs(&self, f: &mut Frame, a: Rect) {
        let c = self.data.get("codecs").cloned().unwrap_or(Value::Null);
        let provs = c["providers"].as_array().cloned().unwrap_or_default();
        let xcs = c["transcoders"].as_array().cloned().unwrap_or_default();
        let [top, bot] = Layout::vertical([Constraint::Length(provs.len() as u16 + 3), Constraint::Min(4)]).areas(a);
        let rows: Vec<Row> = provs
            .iter()
            .map(|p| {
                let profiles: Vec<String> = p["capabilities"].as_array().into_iter().flatten().map(|c| c["profile"].as_str().unwrap_or("").to_string()).collect();
                let device = match &p["device"] {
                    Value::Null => "software".to_string(),
                    d => format!("{} {} · {} · frames {} · errors {}{}", d["product"].as_str().unwrap_or(""), d["version"].as_str().unwrap_or(""), if d["open"].as_bool().unwrap_or(false) { "open" } else { "closed" }, d["frames"], d["errors"], d["last_error"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" · {s}")).unwrap_or_default()),
                };
                Row::new(vec![Cell::from(p["name"].as_str().unwrap_or("").to_string()).bold(), Cell::from(profiles.join(" ")).green(), Cell::from(p["channels"].as_u64().map_or("host".into(), |c| c.to_string())), Cell::from(device)])
            })
            .collect();
        f.render_widget(
            Table::new(rows, [Constraint::Length(10), Constraint::Min(30), Constraint::Length(9), Constraint::Min(20)]).header(Row::new(["Provider", "Profiles", "Channels", "Device"]).bold().underlined()).block(Block::bordered().title("Codec providers")),
            top,
        );
        let keys: Vec<String> = xcs.first().and_then(|x| x["load"].as_object()).map(|o| o.keys().cloned().collect()).unwrap_or_default();
        let mut header = vec!["Bridge".to_string(), "State".to_string()];
        header.extend(keys.iter().map(|k| k.replace('_', " ")));
        let rows: Vec<Row> = xcs
            .iter()
            .map(|x| {
                let mut cells = vec![Cell::from(x["bridge"].as_str().unwrap_or("").to_string()).bold(), Cell::from(x["state"].as_str().unwrap_or("").to_string())];
                cells.extend(keys.iter().map(|k| Cell::from(num(&x["load"][k]))));
                Row::new(cells)
            })
            .collect();
        let mut widths = vec![Constraint::Length(14), Constraint::Length(10)];
        widths.extend(keys.iter().map(|k| Constraint::Length(k.len().max(6) as u16 + 1)));
        let t = if xcs.is_empty() { Table::new(vec![Row::new(["No cross-mode bridges."]).dim()], [Constraint::Min(10)]) } else { Table::new(rows, widths).header(Row::new(header).bold().underlined()) };
        f.render_widget(t.block(Block::bordered().title("Transcoders (cross-mode bridges)")), bot);
    }

    fn draw_host(&self, f: &mut Frame, a: Rect) {
        let h = self.data.get("host").cloned().unwrap_or(Value::Null);
        let [info, spark, ifs] = Layout::vertical([Constraint::Length(9), Constraint::Length(5), Constraint::Min(4)]).areas(a);
        let opt = |v: &Value, f: &dyn Fn(&Value) -> String| if v.is_null() { "–".to_string() } else { f(v) };
        let mem = match (h["mem_total_bytes"].as_u64(), h["mem_available_bytes"].as_u64()) {
            (Some(t), Some(av)) => format!("{} used of {}", bytes(t.saturating_sub(av)), bytes(t)),
            _ => "–".into(),
        };
        let lines = vec![
            kv("olud CPU", &opt(&h["cpu_percent"], &|v| format!("{:.1} % ({} cores)", v.as_f64().unwrap_or(0.0), h["cpus"]))),
            kv("olud memory", &opt(&h["rss_bytes"], &|v| format!("{} resident", bytes(v.as_u64().unwrap_or(0))))),
            kv("Threads / files", &format!("{} / {}", opt(&h["threads"], &|v| v.to_string()), opt(&h["open_fds"], &|v| v.to_string()))),
            kv("Uptime", &opt(&h["uptime_secs"], &|v| duration(v.as_u64().unwrap_or(0) * 1000))),
            kv("Load average", &opt(&h["load_avg"], &|v| v.as_array().map(|a| a.iter().map(|x| format!("{:.2}", x.as_f64().unwrap_or(0.0))).collect::<Vec<_>>().join("  ")).unwrap_or_default())),
            kv("Host memory", &mem),
        ];
        f.render_widget(Paragraph::new(lines).block(Block::bordered().title("Host")), info);
        let w = spark.width.saturating_sub(2) as usize;
        let data: Vec<u64> = self.cpu_hist.iter().rev().take(w).rev().copied().collect();
        f.render_widget(Sparkline::default().data(&data).max(100).style(Style::new().fg(Color::Cyan)).block(Block::bordered().title("olud CPU %, recent")), spark);
        let rows: Vec<Row> = h["interfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                let name = i["name"].as_str().unwrap_or("").to_string();
                let (rx, tx) = self.rates.get(&name).copied().map_or(("–".to_string(), "–".to_string()), |(r, t)| (format!("{}/s", bytes(r as u64)), format!("{}/s", bytes(t as u64))));
                Row::new(vec![Cell::from(name).bold(), Cell::from(rx), Cell::from(tx), Cell::from(bytes(i["rx_bytes"].as_u64().unwrap_or(0))), Cell::from(bytes(i["tx_bytes"].as_u64().unwrap_or(0))), Cell::from(format!("{} / {}", i["rx_dropped"], i["tx_dropped"]))])
            })
            .collect();
        f.render_widget(
            Table::new(rows, [Constraint::Min(14), Constraint::Length(12), Constraint::Length(12), Constraint::Length(12), Constraint::Length(12), Constraint::Length(14)]).header(Row::new(["Interface", "Rx rate", "Tx rate", "Rx total", "Tx total", "Drops rx / tx"]).bold().underlined()).block(Block::bordered().title("Network")),
            ifs,
        );
    }

    fn draw_logs(&self, f: &mut Frame, a: Rect) {
        let logs = self.shown_logs();
        let items: Vec<ListItem> = logs
            .iter()
            .map(|l| {
                let lvl = l["level"].as_str().unwrap_or("");
                let c = match lvl {
                    "ERROR" => Color::Red,
                    "WARN" => Color::Yellow,
                    _ => Color::Reset,
                };
                ListItem::new(Line::from(vec![Span::from(clock(l["time_unix_ms"].as_u64().unwrap_or(0))).dim(), Span::from(format!(" {lvl:5} ")).fg(c), Span::from(format!("{} ", l["target"].as_str().unwrap_or(""))).dim(), Span::from(l["message"].as_str().unwrap_or("").to_string())]))
            })
            .collect();
        let sel = if self.log_follow { logs.len().saturating_sub(1) } else { self.sel().min(logs.len().saturating_sub(1)) };
        let title = format!("Logs · {} and above · {}", LEVELS[self.log_level], if self.log_follow { "following" } else { "paused (End to follow)" });
        let mut st = ListState::default().with_selected(if logs.is_empty() { None } else { Some(sel) });
        f.render_stateful_widget(List::new(items).highlight_style(Style::new().bold()).block(Block::bordered().title(title)), a, &mut st);
    }

    fn draw_config(&self, f: &mut Frame, a: Rect) {
        let c = self.data.get("config").cloned().unwrap_or(Value::Null);
        if self.backups_view {
            let rows: Vec<Row> = self.arr("backups").iter().map(|b| Row::new(vec![Cell::from(b["name"].as_str().unwrap_or("").to_string()), Cell::from(clock_full(b["modified_unix"].as_u64().unwrap_or(0) * 1000)), Cell::from(bytes(b["bytes"].as_u64().unwrap_or(0)))])).collect();
            let t = Table::new(rows, [Constraint::Min(30), Constraint::Length(20), Constraint::Length(10)]).header(Row::new(["Backup", "Saved", "Size"]).bold().underlined()).row_highlight_style(Style::new().reversed()).block(Block::bordered().title("Backups"));
            f.render_stateful_widget(t, a, &mut TableState::default().with_selected(Some(self.sel())));
            return;
        }
        let [info, text] = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).areas(a);
        let mut spans = vec![Span::from(format!("File: {} · applied {}", c["path"].as_str().unwrap_or("(none: started without a file)"), clock_full(c["applied_unix_ms"].as_u64().unwrap_or(0))))];
        if self.draft.is_some() {
            spans.push(Span::from(" · unapplied edits (a apply, D discard)").yellow().bold());
        }
        let rr: Vec<String> = c["restart_required"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
        if !rr.is_empty() {
            spans.push(Span::from(format!(" · restart olud for: {}", rr.join(", "))).red());
        }
        f.render_widget(Paragraph::new(Line::from(spans)).wrap(Wrap { trim: true }).block(Block::bordered().title("Configuration")), info);
        let body = self.draft.clone().or_else(|| c["text"].as_str().map(str::to_string)).unwrap_or_default();
        let lines: Vec<Line> = body
            .lines()
            .enumerate()
            .map(|(i, l)| {
                let t = l.trim_start();
                let s = if t.starts_with('#') {
                    Span::from(l.to_string()).dim()
                } else if t.starts_with('[') {
                    Span::from(l.to_string()).cyan().bold()
                } else {
                    Span::from(l.to_string())
                };
                Line::from(vec![Span::from(format!("{:4} ", i + 1)).dim(), s])
            })
            .collect();
        let max = (lines.len() as u16).saturating_sub(text.height.saturating_sub(2));
        f.render_widget(Paragraph::new(lines).scroll((self.config_scroll.min(max), 0)).block(Block::bordered().title(if self.draft.is_some() { "Edited (not applied)" } else { "Running" })), text);
    }

    fn draw_users(&self, f: &mut Frame, a: Rect) {
        if self.role != Role::Admin {
            f.render_widget(Paragraph::new(vec![Line::from(format!("Logged in as {} ({}).", self.user, self.role.name())), Line::from(""), Line::from("Press P to change your password.")]).block(Block::bordered().title("Your account")), a);
            return;
        }
        let [l, r] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(a);
        for (i, (key, title, area)) in [("users", "Users", l), ("tokens", "API tokens", r)].into_iter().enumerate() {
            let rows: Vec<Row> = self.arr(key).iter().map(|u| Row::new(vec![Cell::from(u["name"].as_str().unwrap_or("").to_string()).bold(), Cell::from(u["role"].as_str().unwrap_or("").to_string()), Cell::from(clock_full(u["created_unix"].as_u64().unwrap_or(0) * 1000)).dim()])).collect();
            let focused = self.users_focus == i;
            let block = Block::bordered().title(title).border_style(if focused { Style::new().cyan() } else { Style::new() });
            let t = Table::new(rows, [Constraint::Min(12), Constraint::Length(9), Constraint::Length(20)]).header(Row::new(["Name", "Role", "Created"]).bold().underlined()).row_highlight_style(if focused { Style::new().reversed() } else { Style::new() }).block(block);
            f.render_stateful_widget(t, area, &mut TableState::default().with_selected(if focused { Some(self.sel()) } else { None }));
        }
    }

    fn draw_audit(&self, f: &mut Frame, a: Rect) {
        let rows: Vec<Row> = self
            .audit_rows()
            .iter()
            .map(|e| {
                let ok = e["ok"].as_bool().unwrap_or(false);
                Row::new(vec![
                    Cell::from(clock_full(e["time_unix_ms"].as_u64().unwrap_or(0))).dim(),
                    Cell::from(e["user"].as_str().unwrap_or("").to_string()),
                    Cell::from(e["client"].as_str().unwrap_or("").to_string()).dim(),
                    Cell::from(e["action"].as_str().unwrap_or("").to_string()),
                    Cell::from(e["target"].as_str().unwrap_or("").to_string()),
                    if ok { Cell::from("ok").green() } else { Cell::from("failed").red() },
                    Cell::from(e["detail"].as_str().unwrap_or("").to_string()),
                ])
            })
            .collect();
        let t = Table::new(rows, [Constraint::Length(19), Constraint::Length(10), Constraint::Length(15), Constraint::Length(18), Constraint::Length(16), Constraint::Length(6), Constraint::Min(20)])
            .header(Row::new(["Time", "User", "Client", "Action", "Target", "Result", "Detail"]).bold().underlined())
            .row_highlight_style(Style::new().reversed())
            .block(Block::bordered().title("Audit log (newest first)"));
        f.render_stateful_widget(t, a, &mut TableState::default().with_selected(Some(self.sel())));
    }

    fn draw_modal(&self, f: &mut Frame, m: &Modal) {
        let area = f.area();
        match m {
            Modal::Help => {
                let r = centered(area, 72, 22);
                f.render_widget(Clear, r);
                let lines = vec![
                    Line::from("Pages: Tab / Shift-Tab, or 1-9.  Lists: ↑↓ j k, PgUp PgDn, Home End."),
                    Line::from("r refreshes now (pages also refresh every 2 s).  P changes your password."),
                    Line::from(""),
                    Line::from(format!("This page: {}", if self.hints().is_empty() { "nothing to change here" } else { self.hints() })),
                    Line::from(""),
                    Line::from("Edits open in $VISUAL or $EDITOR (vi if neither is set) as TOML."),
                    Line::from("Every change is checked by olud before it is saved; a backup of the"),
                    Line::from("file is kept, and applying restarts every system briefly. Changes are"),
                    Line::from("written to the audit log under your name."),
                    Line::from(""),
                    Line::from(format!("You are {} ({}).", self.user, self.role.name())),
                    Line::from("readonly: view · operator: also enable/disable systems, reload"),
                    Line::from("admin: also configuration, bridges, users, tokens, audit log"),
                    Line::from(""),
                    Line::from("Any key closes this.").dim(),
                ];
                f.render_widget(Paragraph::new(lines).block(Block::bordered().title("Help")), r);
            }
            Modal::Text { title, lines, scroll } => {
                let h = (lines.len() as u16 + 3).clamp(6, area.height.saturating_sub(4));
                let r = centered(area, 90, h);
                f.render_widget(Clear, r);
                f.render_widget(Paragraph::new(lines.clone()).wrap(Wrap { trim: false }).scroll((*scroll, 0)).block(Block::bordered().title(title.clone()).title_bottom(Line::from(" Enter/Esc close · ↑↓ scroll ").dim())), r);
            }
            Modal::Confirm { title, lines, .. } => {
                let h = (lines.len() as u16 + 4).clamp(6, area.height.saturating_sub(4));
                let r = centered(area, 80, h);
                f.render_widget(Clear, r);
                f.render_widget(Paragraph::new(lines.clone()).wrap(Wrap { trim: false }).block(Block::bordered().title(Line::from(title.clone()).bold()).title_bottom(Line::from(" y yes · n no ").yellow())), r);
            }
            Modal::Form { title, fields, focus, .. } => {
                let r = centered(area, 64, fields.len() as u16 * 2 + 4);
                f.render_widget(Clear, r);
                let mut lines = vec![];
                for (i, fl) in fields.iter().enumerate() {
                    let shown = if fl.secret { "•".repeat(fl.value.chars().count()) } else { fl.value.clone() };
                    let val = if fl.choices.is_empty() {
                        format!("{shown}{}", if i == *focus { "▏" } else { "" })
                    } else {
                        format!("‹ {shown} ›")
                    };
                    let style = if i == *focus { Style::new().reversed() } else { Style::new() };
                    lines.push(Line::from(vec![Span::from(format!("{:>26}  ", fl.label)).dim(), Span::styled(val, style)]));
                    lines.push(Line::from(""));
                }
                f.render_widget(Paragraph::new(lines).block(Block::bordered().title(Line::from(title.clone()).bold()).title_bottom(Line::from(" Tab next · ←→ choose · Enter OK · Esc cancel ").dim())), r);
            }
        }
    }
}

fn kv(k: &str, v: &str) -> Line<'static> {
    Line::from(vec![Span::from(format!("{k:>16}  ")).dim(), Span::from(v.to_string())])
}

fn num(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn clock_full(ms: u64) -> String {
    if ms == 0 {
        return "–".into();
    }
    crate::fmt::date_time(ms)
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn heard_table<'a>(calls: &[Value], title: &'a str, empty: &'a str) -> Table<'a> {
    if calls.is_empty() {
        return Table::new(vec![Row::new([empty]).dim()], [Constraint::Min(10)]).block(Block::bordered().title(title));
    }
    let rows: Vec<Row> = calls
        .iter()
        .map(|c| {
            let from = c["src_callsign"].as_str().map(str::to_string).unwrap_or_else(|| num(&c["src"]));
            let to = c["dst_callsign"].as_str().map(str::to_string).unwrap_or_else(|| num(&c["dst"]));
            let wh = match (c["module"].as_str(), c["slot"].as_u64()) {
                (Some(m), _) => format!("module {m}"),
                (None, Some(s)) if s > 0 => format!("TS{s}"),
                _ => String::new(),
            };
            let len = c["duration_ms"].as_u64().map_or_else(|| "on air".to_string(), |d| format!("{:.1} s", d as f64 / 1000.0));
            Row::new(vec![
                Cell::from(clock(c["time_unix_ms"].as_u64().unwrap_or(0))).dim(),
                Cell::from(c["protocol"].as_str().unwrap_or("").to_string()),
                Cell::from(c["system"].as_str().unwrap_or("").to_string()),
                Cell::from(from).bold(),
                Cell::from(to),
                Cell::from(wh),
                if c["duration_ms"].is_null() { Cell::from(len).green() } else { Cell::from(len) },
            ])
        })
        .collect();
    Table::new(rows, [Constraint::Length(8), Constraint::Length(6), Constraint::Length(14), Constraint::Length(10), Constraint::Length(10), Constraint::Length(9), Constraint::Length(8)])
        .header(Row::new(["Time", "Mode", "System", "From", "To", "Where", "Length"]).bold().underlined())
        .block(Block::bordered().title(title))
}

fn report_lines(r: &Value) -> Vec<Line<'static>> {
    let list = |k: &str| -> Vec<String> { r[k].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect() };
    let mut lines = vec![];
    let changes = list("changes");
    if changes.is_empty() {
        lines.push(Line::from("No changes to systems or bridges."));
    } else {
        lines.push(Line::from("Changes").bold());
        lines.extend(changes.into_iter().map(|c| Line::from(format!("  {c}"))));
    }
    let w = list("warnings");
    if !w.is_empty() {
        lines.push(Line::from("Warnings").bold().yellow());
        lines.extend(w.into_iter().map(|c| Line::from(format!("  {c}")).yellow()));
    }
    let rr = list("restart_required");
    if !rr.is_empty() {
        lines.push(Line::from(format!("Saved, but olud must be restarted for: {}", rr.join(", "))).red());
    }
    if let Some(b) = r["backup"].as_str() {
        lines.push(Line::from(format!("Backup: {b}")).dim());
    }
    if r["applied"].as_bool() == Some(true) {
        lines.push(Line::from("Applied.").green());
    }
    lines
}

fn route_lines(r: &Value) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!("{} ({}) reaches:", r["source"].as_str().unwrap_or(""), r["family"].as_str().unwrap_or(""))).bold()];
    let d = r["destinations"].as_array().cloned().unwrap_or_default();
    if d.is_empty() {
        lines.push(Line::from("  nothing").yellow());
    }
    for x in d {
        let how = x["how"].as_str().unwrap_or("");
        let c = if how == "transcoded" { Color::Yellow } else { Color::Cyan };
        lines.push(Line::from(vec![
            Span::from(format!("  {:<16}", x["system"].as_str().unwrap_or(""))).bold(),
            Span::from(format!("{:<14}", x["target"].as_str().unwrap_or(""))),
            Span::from(format!("{:<16}", x["bridge"].as_str().unwrap_or(""))).dim(),
            Span::from(how.to_string()).fg(c),
        ]));
    }
    let notes: Vec<String> = r["notes"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
    if !notes.is_empty() {
        lines.push(Line::from(""));
        lines.extend(notes.into_iter().map(|n| Line::from(format!("• {n}")).dim()));
    }
    lines
}

/// A bridge (as the API returns it) → TOML for editing, with its name first.
pub fn item_to_toml(v: &Value) -> Result<String, String> {
    let mut v = v.clone();
    let name = v.as_object_mut().and_then(|o| o.remove("name")).and_then(|n| n.as_str().map(str::to_string)).unwrap_or_default();
    let t = toml::Value::try_from(&v).map_err(|e| e.to_string())?;
    let body = toml::to_string(&t).map_err(|e| e.to_string())?;
    Ok(format!("name = {}\n{body}", toml::Value::String(name)))
}

/// Edited TOML → the JSON body for `config/items`.
pub fn toml_to_item(text: &str) -> Result<Value, String> {
    let t: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    serde_json::to_value(t).map_err(|e| e.to_string())
}

/// A starting point for a new bridge.
pub fn template(kind: &str, name: &str, systems: &[String]) -> String {
    let a = systems.first().map_or("SYSTEM", |s| s.as_str());
    let b = systems.get(1).map_or("OTHER", |s| s.as_str());
    let head = format!("# New {} bridge. Save and quit to check and apply it; quit without saving to cancel.\nname = {}\n", kind_label(kind), toml::Value::String(name.into()));
    let body = match kind {
        "bridge" => format!(
            "# One [[rule]] per system, slot and talkgroup. timer_type: NONE, ON or OFF.\n[[rule]]\nsystem = \"{a}\"\nts = 1\ntgid = 91\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n\n[[rule]]\nsystem = \"{b}\"\nts = 1\ntgid = 91\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n"
        ),
        "m17_bridge" | "dstar_bridge" => format!("# Members are \"SYSTEM:MODULE\".\nmembers = [\"{a}:A\", \"{b}:A\"]\n"),
        "cross_bridge" => format!("# \"SYSTEM:MODULE\" for M17 and D-STAR, \"SYSTEM:TS:TG\" for DMR, a system name for\n# YSF, NXDN, P25, USRP and IAX2 (\"SYSTEM:NODE\" picks one node).\nmembers = [\"{a}\", \"{b}\"]\n"),
        _ => format!("# Members are system names.\nmembers = [\"{a}\", \"{b}\"]\n"),
    };
    head + &body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_round_trip_through_toml() {
        let v = json!({ "name": "TG91", "rule": [{ "system": "A", "ts": 1, "tgid": 91, "active": true, "timeout_secs": 0, "timer_type": "NONE" }] });
        let t = item_to_toml(&v).unwrap();
        assert!(t.starts_with("name = \"TG91\"\n"), "{t}");
        assert!(t.contains("[[rule]]"), "{t}");
        assert_eq!(toml_to_item(&t).unwrap(), v);
        for k in BRIDGE_KINDS {
            let v = toml_to_item(&template(k, "X", &["A".into(), "B".into()])).unwrap();
            assert_eq!(v["name"], "X");
        }
        assert!(toml_to_item("members = [").is_err());
    }

    #[test]
    fn last_heard_keeps_olud_order_newest_first() {
        let mut app = App::new(Client::new("http://127.0.0.1:1", None).unwrap(), "u", Role::Readonly);
        let call = |cs: &str, t: u64| json!({ "time_unix_ms": t, "protocol": "dstar", "system": "S", "src_callsign": cs, "dst_callsign": "CQCQCQ", "src": 0, "dst": 0, "slot": 0, "module": "A", "duration_ms": 1000 });
        app.update(Update::Data("lastheard", Ok(json!([call("NEWEST", 2_000_000), call("OLDEST", 1_000_000)]))));
        app.update(Update::Data("systems", Ok(json!({}))));
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let b = t.backend().buffer();
        let text: String = (0..b.area.height).flat_map(|y| (0..b.area.width).map(move |x| (x, y))).map(|p| b[p].symbol().to_string()).collect();
        assert!(text.find("NEWEST").unwrap() < text.find("OLDEST").unwrap());
    }
}
