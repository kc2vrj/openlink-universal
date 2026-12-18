//! The console against a running olud: every page renders, and its controls change the
//! daemon through the API (enable/disable, bridge edits, config apply, route tests, users,
//! tokens), with the same role checks the API enforces.

use olu_tui::app::{fetches, App, EditJob, Role, Tab, Update, TABS};
use olu_tui::client::Client;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use std::path::Path;

fn config(dir: &Path, port: u16) -> String {
    format!(
        r#"version = 1
# A comment that edits keep.
[api]
listen = "127.0.0.1:{port}"
users_file = "{users}"
audit_file = "{audit}"
# The test presses keys with no pause between them, far faster than a person.
max_requests_per_second = 0

[[system]]
name = "REF"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-OLU"
modules = "ABC"

[[system]]
name = "REF2"
mode = "m17-reflector"
listen = "127.0.0.1:0"
callsign = "M17-TWO"
modules = "ABC"

[[system]]
name = "MASTER"
mode = "master"
listen = "127.0.0.1:0"
passphrase = "s3cret-pass"

[[m17_bridge]]
name = "LINK"
members = ["REF:A", "REF2:B"]

[[bridge]]
name = "TG91"
[[bridge.rule]]
system = "MASTER"
ts = 1
tgid = 91
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "MASTER"
ts = 2
tgid = 91
active = true
timeout_secs = 0
timer_type = "NONE"
"#,
        users = dir.join("users.toml").display(),
        audit = dir.join("audit.log").display()
    )
}

fn key(app: &mut App, c: KeyCode) {
    app.key(KeyEvent::new(c, KeyModifiers::NONE));
}

fn typ(app: &mut App, s: &str) {
    for c in s.chars() {
        key(app, KeyCode::Char(c));
    }
}

/// Fetches what the current page needs (as the poller does) and renders it.
fn screen(app: &mut App) -> String {
    for (k, path) in fetches(app.tab(), app.role) {
        let r = app.client.get(path);
        app.update(Update::Data(k, r));
    }
    let mut t = Terminal::new(TestBackend::new(170, 48)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let b = t.backend().buffer();
    let mut s = String::new();
    for y in 0..b.area.height {
        for x in 0..b.area.width {
            s.push_str(b[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

fn login(base: &str, user: &str, pw: &str) -> App {
    let mut c = Client::new(base, None).unwrap();
    c.login(user, pw).unwrap();
    let me = c.get("/api/v1/auth/me").unwrap();
    App::new(c, me["user"].as_str().unwrap(), Role::parse(me["role"].as_str().unwrap()))
}

#[test]
fn console_pages_and_controls() {
    let dir = std::env::temp_dir().join(format!("olu-tui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let path = dir.join("olu.toml");
    std::fs::write(&path, config(&dir, port)).unwrap();
    let auth = olud::auth::Auth::load(&dir.join("users.toml"), 12).unwrap();
    auth.add_user("root", olud::auth::Role::Admin, "admin password 1").unwrap();
    auth.add_user("viewer", olud::auth::Role::Readonly, "readonly password").unwrap();
    drop(auth);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let h = rt.block_on(olud::run(&path)).unwrap();
    let base = format!("http://127.0.0.1:{port}");

    // Wrong password and no credentials are refused.
    let mut c = Client::new(&base, None).unwrap();
    assert_eq!(c.login("root", "nope nope nope").unwrap_err().status, 401);
    assert_eq!(c.get("/api/v1/systems").unwrap_err().status, 401);

    let mut app = login(&base, "root", "admin password 1");
    assert_eq!(app.role, Role::Admin);
    assert_eq!(app.visible_tabs().len(), 9);

    // Every page renders without a fetch error.
    for t in TABS {
        app.set_tab(t);
        let s = screen(&mut app);
        assert!(!s.contains("Not connected"), "{t:?}\n{s}");
        assert!(s.contains("root · admin"), "{s}");
    }
    app.set_tab(Tab::Dashboard);
    let s = screen(&mut app);
    assert!(s.contains("Systems up") && s.contains("3 / 3") && s.contains("No warnings."), "{s}");

    // Systems: all three, then disable REF2 (a bridge member: allowed, flagged).
    key(&mut app, KeyCode::Char('2'));
    let s = screen(&mut app);
    for n in ["REF ", "REF2", "MASTER", "m17-reflector", "master"] {
        assert!(s.contains(n), "{n}\n{s}");
    }
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("Packets") && s.contains("Listen"), "{s}");
    key(&mut app, KeyCode::Esc);
    // Rows are in configuration order: REF, REF2, MASTER.
    key(&mut app, KeyCode::Char('e'));
    let s = screen(&mut app);
    assert!(s.contains("Disable REF2?"), "{s}");
    key(&mut app, KeyCode::Char('y'));
    let s = screen(&mut app);
    assert!(s.contains("system REF2 changed") && s.contains("Applied."), "{s}");
    key(&mut app, KeyCode::Esc);
    let s = screen(&mut app);
    assert!(s.contains("disabled"), "{s}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("enabled = false") && text.contains("# A comment that edits keep."), "{text}");

    // Routing: the bridges, the disabled-member warning, a route test.
    key(&mut app, KeyCode::Char('3'));
    let s = screen(&mut app);
    assert!(s.contains("LINK") && s.contains("TG91") && s.contains("REF2:B") && s.contains("disabled system"), "{s}");
    key(&mut app, KeyCode::Char('t'));
    // From system: cycle to MASTER (REF, REF2, MASTER); talkgroup 91.
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Tab);
    typ(&mut app, "91");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("Route test") && s.contains("MASTER TS1 TG 91 (dmr) reaches:") && s.contains("TS2 TG 91"), "{s}");
    key(&mut app, KeyCode::Esc);

    // Edit the M17 bridge as TOML: the edit is checked, confirmed and applied.
    // Bridges are listed DMR first: TG91, then LINK.
    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char('e'));
    let job = app.edit.take().expect("an edit");
    let EditJob::Item { ref kind, ref name, ref text, new } = job else { panic!("{job:?}") };
    assert_eq!((kind.as_str(), name.as_str(), new), ("m17_bridge", "LINK", false));
    assert!(text.starts_with("name = \"LINK\"") && text.contains("REF2:B"), "{text}");
    let edited = text.replace("\"REF2:B\"", "\"REF2:B\", \"REF:C\"");
    app.edited(job.clone(), Ok(edited));
    let s = screen(&mut app);
    assert!(s.contains("Save M17 bridge LINK?"), "{s}");
    key(&mut app, KeyCode::Char('y'));
    let s = screen(&mut app);
    assert!(s.contains("m17_bridge LINK changed"), "{s}");
    key(&mut app, KeyCode::Esc);
    assert!(std::fs::read_to_string(&path).unwrap().contains("REF:C"));
    // A bad edit is refused by olud and changes nothing.
    key(&mut app, KeyCode::Char('e'));
    let job = app.edit.take().unwrap();
    let bad = job.text().replace("\"REF:C\"", "\"NOPE:A\"");
    app.edited(job, Ok(bad));
    key(&mut app, KeyCode::Char('y'));
    let s = screen(&mut app);
    assert!(s.contains("Failed") && s.contains("NOPE") && s.contains("Nothing changed"), "{s}");
    key(&mut app, KeyCode::Esc);

    // A new bridge from the template, then delete it.
    key(&mut app, KeyCode::Char('n'));
    key(&mut app, KeyCode::Tab);
    typ(&mut app, "NEWB");
    key(&mut app, KeyCode::Enter);
    let job = app.edit.take().expect("new bridge edit");
    assert!(job.text().contains("members = [\"REF:A\", \"REF2:A\"]"), "{}", job.text());
    let t = job.text().replace("REF2:A", "REF2:C");
    app.edited(job, Ok(t));
    key(&mut app, KeyCode::Char('y'));
    let s = screen(&mut app);
    assert!(s.contains("m17_bridge NEWB added"), "{s}");
    key(&mut app, KeyCode::Esc);
    let s = screen(&mut app);
    assert!(s.contains("NEWB"), "{s}");
    // Bridges are listed by kind: DMR first, then M17 (LINK, NEWB).
    key(&mut app, KeyCode::End);
    key(&mut app, KeyCode::Char('d'));
    let s = screen(&mut app);
    assert!(s.contains("Delete M17 bridge NEWB?"), "{s}");
    key(&mut app, KeyCode::Char('y'));
    key(&mut app, KeyCode::Esc);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("NEWB"));

    // Config: an edit that is not valid, then one that is (re-enabling REF2).
    app.set_tab(Tab::Config);
    let s = screen(&mut app);
    assert!(s.contains("A comment that edits keep.") && s.contains("Running"), "{s}");
    key(&mut app, KeyCode::Char('e'));
    let job = app.edit.take().unwrap();
    app.edited(job.clone(), Ok(job.text().replace("mode = \"master\"", "mode = \"nonsense\"")));
    let s = screen(&mut app);
    assert!(s.contains("Not valid"), "{s}");
    key(&mut app, KeyCode::Esc);
    let s = screen(&mut app);
    assert!(s.contains("unapplied edits") && s.contains("nonsense"), "{s}");
    key(&mut app, KeyCode::Char('D'));
    key(&mut app, KeyCode::Char('e'));
    let job = app.edit.take().unwrap();
    assert!(!job.text().contains("nonsense"));
    app.edited(job.clone(), Ok(job.text().replace("enabled = false\n", "")));
    let s = screen(&mut app);
    assert!(s.contains("Valid. Apply it?") && s.contains("system REF2 changed"), "{s}");
    key(&mut app, KeyCode::Char('y'));
    key(&mut app, KeyCode::Esc);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("enabled = false"));
    // Backups: listed, viewable.
    key(&mut app, KeyCode::Char('b'));
    let s = screen(&mut app);
    assert!(s.contains("olu-") && s.contains("Backups"), "{s}");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("[[system]]"), "{s}");
    key(&mut app, KeyCode::Esc);

    // Users: add an operator, a token (shown once), then remove both.
    app.set_tab(Tab::Users);
    key(&mut app, KeyCode::Char('a'));
    typ(&mut app, "op");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Tab);
    typ(&mut app, "operator password");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("op ") && s.contains("operator"), "{s}");
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Char('a'));
    typ(&mut app, "grafana");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("shown once") && s.contains("olt_"), "{s}");
    let at = s.find("olt_").unwrap();
    let token: String = s[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    key(&mut app, KeyCode::Esc);
    let mut tc = Client::new(&base, None).unwrap();
    tc.set_token(Some(token));
    assert_eq!(tc.get("/api/v1/auth/me").unwrap()["user"], "token:grafana");
    key(&mut app, KeyCode::Char('d'));
    key(&mut app, KeyCode::Char('y'));
    assert_eq!(tc.get("/api/v1/systems").unwrap_err().status, 401);

    // The operator can enable/disable but sees no Config or Audit page.
    let mut op = login(&base, "op", "operator password");
    assert_eq!(op.role, Role::Operator);
    assert_eq!(op.visible_tabs().len(), 7);
    op.set_tab(Tab::Config);
    assert_eq!(op.tab(), Tab::Dashboard);

    // Readonly: no changes; asking for one says why and sends nothing.
    let mut ro = login(&base, "viewer", "readonly password");
    ro.set_tab(Tab::Systems);
    screen(&mut ro);
    key(&mut ro, KeyCode::Char('e'));
    let s = screen(&mut ro);
    assert!(s.contains("Needs the operator role"), "{s}");
    ro.set_tab(Tab::Users);
    let s = screen(&mut ro);
    assert!(s.contains("Press P to change your password"), "{s}");

    // Audit: the changes, by name; no secrets.
    app.set_tab(Tab::Audit);
    let s = screen(&mut app);
    for a in ["disable system", "put m17_bridge", "delete m17_bridge", "apply config", "add user", "add token", "delete token"] {
        assert!(s.contains(a), "{a}\n{s}");
    }
    assert!(!s.contains("operator password") && !s.contains("s3cret"), "{s}");

    // Logs page shows the daemon's lines.
    app.set_tab(Tab::Logs);
    let v = app.client.get("/api/v1/logs?since=0").unwrap();
    app.update(Update::Logs(v.as_array().unwrap().clone()));
    let s = screen(&mut app);
    assert!(s.contains("INFO") && s.contains("following"), "{s}");

    rt.block_on(h.stop());
    let _ = std::fs::remove_dir_all(&dir);
}
