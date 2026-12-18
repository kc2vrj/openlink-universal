//! olu-tui: the OpenLink Universal terminal console.

use clap::Parser;
use olu_tui::app::{App, EditJob, Role, Update};
use olu_tui::client::Client;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Terminal console for olud: status, live calls, systems, routing, codecs, host, logs,
/// configuration, users and the audit log, over the management API.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// olud's API address.
    #[arg(long, env = "OLU_URL", default_value = "http://127.0.0.1:8080")]
    url: String,
    /// Log in as this user (the password is read from OLU_PASSWORD or asked for).
    #[arg(short, long, env = "OLU_USER")]
    user: Option<String>,
    /// Use an API token instead of logging in (from OLU_TOKEN; a token on the command line
    /// is visible to other users of this machine).
    #[arg(long, env = "OLU_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Trust the certificate(s) in this PEM file (for an HTTPS olud with a private certificate).
    #[arg(long)]
    ca: Option<std::path::PathBuf>,
}

fn main() {
    if let Err(e) = run(Args::parse()) {
        eprintln!("olu-tui: {e}");
        std::process::exit(1);
    }
}

fn run(a: Args) -> Result<(), String> {
    let ca = match &a.ca {
        Some(p) => Some(std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    let mut client = Client::new(&a.url, ca.as_deref())?;
    let mut session = false;
    if let Some(u) = &a.user {
        let pw = match std::env::var("OLU_PASSWORD") {
            Ok(p) => p,
            Err(_) => rpassword::prompt_password(format!("Password for {u} at {}: ", client.base())).map_err(|e| e.to_string())?,
        };
        client.login(u, &pw).map_err(|e| e.to_string())?;
        session = true;
    } else if let Some(t) = &a.token {
        client.set_token(Some(t.clone()));
    }
    let me = client.get("/api/v1/auth/me").map_err(|e| match e.status {
        401 => "log in with --user NAME (or OLU_USER), or give an API token in OLU_TOKEN".to_string(),
        _ => e.to_string(),
    })?;
    let user = me["user"].as_str().unwrap_or("anonymous").to_string();
    let role = Role::parse(me["role"].as_str().unwrap_or("readonly"));

    let mut app = App::new(client.clone(), &user, role);
    let tab = Arc::new(AtomicUsize::new(app.tab().index()));
    let (wake_tx, wake_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let _poller = olu_tui::poll::spawn(client.clone(), role, tab.clone(), wake_rx, tx);

    let mut term = ratatui::init();
    let r = event_loop(&mut term, &mut app, &tab, &wake_tx, &rx);
    ratatui::restore();
    if session {
        let _ = client.call("POST", "/api/v1/auth/logout", None);
    }
    r
}

fn event_loop(term: &mut ratatui::DefaultTerminal, app: &mut App, tab: &AtomicUsize, wake: &mpsc::Sender<()>, rx: &mpsc::Receiver<Update>) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    loop {
        while let Ok(u) = rx.try_recv() {
            app.update(u);
        }
        term.draw(|f| app.draw(f)).map_err(io)?;
        if event::poll(Duration::from_millis(150)).map_err(io)? {
            if let Event::Key(k) = event::read().map_err(io)? {
                if k.kind == KeyEventKind::Press {
                    app.key(k);
                }
            }
        }
        if let Some(job) = app.edit.take() {
            ratatui::restore();
            let res = edit(&job);
            *term = ratatui::init();
            term.clear().map_err(io)?;
            app.edited(job, res);
        }
        tab.store(app.tab().index(), Ordering::Relaxed);
        if app.take_wake() {
            let _ = wake.send(());
        }
        if app.quit {
            return Ok(());
        }
    }
}

/// Runs `$VISUAL`/`$EDITOR` (vi if unset) on a private temporary copy of the text.
fn edit(job: &EditJob) -> Result<String, String> {
    let dir = std::env::temp_dir();
    let mut n = 0;
    let (path, mut file) = loop {
        let p = dir.join(format!("olu-tui-{}-{n}.toml", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        match o.open(&p) {
            Ok(f) => break (p, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    let r = (|| {
        file.write_all(job.text().as_bytes()).map_err(|e| e.to_string())?;
        drop(file);
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
        // The editor setting may carry arguments ("code --wait"): let the shell split it.
        let status = std::process::Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(&path).status().map_err(|e| format!("cannot run {editor}: {e}"))?;
        if !status.success() {
            return Err(format!("{editor} exited with {status}; nothing was changed"));
        }
        std::fs::read_to_string(&path).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&path);
    r
}
