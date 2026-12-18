use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "olud", version, about = "OpenLink Universal daemon")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon.
    Run {
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Validate a configuration file (including secrets) and exit.
    Check {
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Convert HBLink3 hblink.cfg (+ optional rules.py) to OLU TOML on stdout.
    ImportHblink {
        cfg: PathBuf,
        rules: Option<PathBuf>,
        /// Write each passphrase to a file here (mode 0600) and refer to it with
        /// passphrase_file, instead of copying passphrases into the output.
        #[arg(long)]
        secrets_dir: Option<PathBuf>,
    },
    /// Ask a running olud whether it is healthy (for container health checks): exits 0 if its
    /// API answers /api/v1/health with 200, else 1.
    Health {
        #[arg(long, default_value = "http://127.0.0.1:8080/api/v1/health")]
        url: String,
    },
    /// Manage API users in the configuration's api.users_file.
    User {
        #[arg(short, long, global = true)]
        config: Option<PathBuf>,
        #[command(subcommand)]
        action: UserCmd,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    /// Add a user (asks for the password, or reads it from OLU_PASSWORD).
    Add {
        name: String,
        #[arg(long, default_value = "readonly")]
        role: String,
    },
    /// Set a user's password (asks, or OLU_PASSWORD).
    Passwd { name: String },
    /// Change a user's role.
    Role { name: String, role: String },
    /// Delete a user.
    Del { name: String },
    /// List users and API tokens.
    List,
    /// Create an API token (printed once).
    Token {
        name: String,
        #[arg(long, default_value = "readonly")]
        role: String,
    },
    /// Revoke an API token.
    Revoke { name: String },
}

fn password(prompt_twice: bool) -> Result<String> {
    if let Ok(p) = std::env::var("OLU_PASSWORD") {
        return Ok(p);
    }
    let a = rpassword::prompt_password("password: ")?;
    if prompt_twice && rpassword::prompt_password("again: ")? != a {
        anyhow::bail!("the passwords differ");
    }
    Ok(a)
}

fn user_cmd(config: &std::path::Path, action: UserCmd) -> Result<()> {
    use olud::auth::{Auth, Role};
    let cfg = olu_config::Config::load(config)?;
    let file = cfg.api.users_file.clone().ok_or_else(|| anyhow::anyhow!("{}: set api.users_file first", config.display()))?;
    let auth = Auth::load(std::path::Path::new(&file), cfg.api.session_hours)?;
    match action {
        UserCmd::Add { name, role } => {
            let r = Role::parse(&role)?;
            auth.add_user(&name, r, &password(true)?)?;
            println!("added {name} ({role}) to {file}");
        }
        UserCmd::Passwd { name } => {
            auth.update_user(&name, None, Some(&password(true)?))?;
            println!("password changed for {name}");
        }
        UserCmd::Role { name, role } => {
            auth.update_user(&name, Some(Role::parse(&role)?), None)?;
            println!("{name} is now {role}");
        }
        UserCmd::Del { name } => {
            auth.delete_user(&name)?;
            println!("deleted {name}");
        }
        UserCmd::List => {
            for u in auth.users() {
                println!("user  {:<20} {:?}", u.name, u.role);
            }
            for t in auth.tokens() {
                println!("token {:<20} {:?}", t.name, t.role);
            }
        }
        UserCmd::Token { name, role } => {
            let t = auth.add_token(&name, Role::parse(&role)?)?;
            println!("{t}");
            eprintln!("token {name} created: it is shown only now");
        }
        UserCmd::Revoke { name } => {
            auth.delete_token(&name)?;
            println!("revoked {name}");
        }
    }
    println!("a running olud picks up user changes made here after a restart; changes made through the API apply at once");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::Layer;
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())))
        .with(olud::logs::RingLayer.with_filter(tracing_subscriber::filter::LevelFilter::INFO))
        .init();
    match Cli::parse().cmd {
        Cmd::Run { config } => {
            let h = olud::run(&config).await?;
            olud::sdnotify::ready(h.status.clone());
            wait_for_stop_signal(&h).await?;
            olud::sdnotify::notify("STOPPING=1");
            tracing::info!("shutting down");
            h.stop().await;
        }
        Cmd::User { config, action } => user_cmd(&config.ok_or_else(|| anyhow::anyhow!("--config FILE is required"))?, action)?,
        Cmd::Health { url } => {
            let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(5)).build();
            match agent.get(&url).call() {
                Ok(r) if r.status() == 200 => println!("healthy"),
                Ok(r) => anyhow::bail!("{url}: status {}", r.status()),
                Err(e) => anyhow::bail!("{e}"),
            }
        }
        Cmd::Check { config } => {
            let cfg = olu_config::Config::load(&config)?;
            for s in cfg.systems.iter().filter(|s| s.enabled && s.mode.is_dmr() && !s.mode.is_builtin()) {
                olud::dmr_secret_ok(s)?;
            }
            let reg = olud::codec_registry(&cfg);
            for p in reg.providers() {
                let caps: Vec<String> = p.capabilities().iter().map(|c| format!("{}{}", c.profile.name(), match (c.encode, c.decode) { (true, true) => "", (true, false) => " (encode only)", _ => " (decode only)" })).collect();
                println!("codec provider {}: {}", p.name(), caps.join(", "));
            }
            for d in &cfg.codecs.dvsi {
                match olud::dvsi_provider(d).probe() {
                    Ok(st) => println!("dvsi device {}: {} {}", d.name, st.product, st.version),
                    Err(e) => anyhow::bail!("dvsi device {}: {e}", d.name),
                }
            }
            for b in &cfg.cross_bridges {
                olud::cross_bridge_ready(&cfg, &reg, b).map_err(|e| anyhow::anyhow!("cross_bridge {}: unavailable: {e}", b.name))?;
            }
            println!("{}: OK ({} systems, {} bridges)", config.display(), cfg.systems.len(), cfg.bridges.len());
        }
        Cmd::ImportHblink { cfg, rules, secrets_dir } => {
            let c = std::fs::read_to_string(&cfg).with_context(|| format!("reading {}", cfg.display()))?;
            let r = rules.as_ref().map(|p| std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))).transpose()?;
            let mut m = olu_migrate::migrate(&c, r.as_deref())?;
            if let Some(dir) = &secrets_dir {
                let n = olu_migrate::externalise_secrets(&mut m, dir)?;
                eprintln!("note: {n} passphrases written to {} (mode 0600); the configuration refers to them with passphrase_file", dir.display());
            }
            for n in m.notes.iter().filter(|n| secrets_dir.is_none() || !n.starts_with("Passphrases were copied inline")) {
                eprintln!("note: {n}");
            }
            print!("{}", m.config.to_toml());
        }
    }
    Ok(())
}

/// Ctrl-C, or SIGTERM (what systemd and `kill` send). Either way, systems say goodbye to their
/// peers before the process exits. SIGHUP re-reads and applies the configuration file.
async fn wait_for_stop_signal(h: &olud::Handle) -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        let mut hup = signal(SignalKind::hangup())?;
        loop {
            tokio::select! {
                r = tokio::signal::ctrl_c() => return Ok(r?),
                _ = term.recv() => return Ok(()),
                _ = hup.recv() => {
                    let r = h.daemon.reload().await;
                    let detail = match &r { Ok(rep) => rep.changes.join("; "), Err(e) => e.clone() };
                    h.daemon.audit.record("signal", "local", "reload config (SIGHUP)", "", r.is_ok(), &detail);
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = h;
        tokio::signal::ctrl_c().await?;
        Ok(())
    }
}
