use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "olud", version, about = "OpenLink Universal daemon")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon. By default use /etc/olu/olu.toml, then /var/lib/olu/olu.toml.
    Run {
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Validate a configuration file (including secrets) and exit. Uses the same default as run.
    Check {
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// First-run setup: write a configuration file interactively (or with --non-interactive),
    /// create the admin user, generate secret files, then run `olud check`.
    Init {
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Do not prompt: read all answers from environment variables (OLU_INIT_*).
        #[arg(long)]
        non_interactive: bool,
    },
    /// Print every UDP/TCP port the configuration listens on, plus ready-to-paste ufw and
    /// firewalld commands.
    Ports {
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
                println!("token {:<20} {}", t.name, if t.mcp { "MCP only".into() } else { format!("{:?}", t.role) });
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

struct Setup {
    non_interactive: bool,
}

impl Setup {
    fn prompt(prompt: &str) -> Result<String> {
        use std::io::Write;
        print!("{prompt} ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            anyhow::bail!("input ended before setup was complete");
        }
        Ok(line.trim().to_owned())
    }

    fn value(&self, key: &str, prompt: &str, default: Option<&str>) -> Result<String> {
        let key = format!("OLU_INIT_{key}");
        let value = match std::env::var(&key) {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) if self.non_interactive => default
                .map(str::to_owned)
                .with_context(|| format!("{key} is required for --non-interactive"))?,
            Err(std::env::VarError::NotPresent) => Self::prompt(prompt)?,
            Err(e) => return Err(e).with_context(|| key),
        };
        Ok(if value.is_empty() { default.map_or(value, str::to_owned) } else { value })
    }

    fn enabled(&self, key: &str, prompt: &str) -> Result<bool> {
        let prompt = format!("{prompt} [y/N]");
        match self.value(key, &prompt, Some("no"))?.to_ascii_lowercase().as_str() {
            "yes" | "y" | "true" | "1" => Ok(true),
            "no" | "n" | "false" | "0" => Ok(false),
            _ => anyhow::bail!("OLU_INIT_{key}: enter yes or no"),
        }
    }
}

fn quoted(value: impl Into<String>) -> toml_edit::Value {
    toml_edit::Value::from(value.into())
}

fn default_service_config() -> PathBuf {
    let local = PathBuf::from("/etc/olu/olu.toml");
    if local.exists() { local } else { PathBuf::from("/var/lib/olu/olu.toml") }
}

/// Generate a configuration and its private files without replacing an existing installation.
fn init_cmd(config: Option<&Path>, non_interactive: bool) -> Result<()> {
    use olud::auth::{Auth, Role};
    use rand::distributions::{Alphanumeric, DistString};
    let path = std::path::absolute(config.map(Path::to_path_buf).unwrap_or_else(default_service_config))?;
    let parent = path.parent().context("configuration needs a parent directory")?;
    let users = parent.join("users.toml");
    for target in [&path, &users] {
        match target.symlink_metadata() {
            Ok(_) => anyhow::bail!("{} already exists", target.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("checking {}", target.display())),
        }
    }

    let setup = Setup { non_interactive };
    let mut secrets = Vec::new();
    let mut systems = Vec::new();
    let mut bridges = String::new();
    let mut push_system = |name: &str, block: &str| systems.push(format!("[[system]]\nname = {}\n{block}", quoted(name)));
    let mut push_bridge = |name: &str, rules: &[(&str, u8, u32)]| {
        bridges.push_str(&format!("\n[[bridge]]\nname = {}\n", quoted(name)));
        for (system, ts, tgid) in rules {
            bridges.push_str(&format!(
                "[[bridge.rule]]\nsystem = {}\nts = {ts}\ntgid = {tgid}\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n",
                quoted(*system),
            ));
        }
    };

    let master = setup.enabled("MASTER", "Set up a local DMR master?")?;
    if master {
        let listen = quoted(setup.value("MASTER_LISTEN", "Master listen address [0.0.0.0:62031]:", Some("0.0.0.0:62031"))?);
        let random = Alphanumeric.sample_string(&mut rand::rngs::OsRng, 24);
        let pass = if non_interactive {
            setup.value("MASTER_PASS", "", Some(&random))?
        } else {
            let value = rpassword::prompt_password("Master passphrase [generate]: ")?;
            if value.is_empty() { random } else { value }
        };
        let file = parent.join("secrets/master.pass");
        push_system("MASTER", &format!(
            "mode = \"master\"\nlisten = {listen}\npassphrase_file = {}\nrepeat = true\nunit = true\n",
            quoted(file.to_str().context("secret path must be UTF-8")?),
        ));
        secrets.push((file, pass));
        push_bridge("LOCAL", &[("MASTER", 1, 9), ("MASTER", 2, 9)]);
    }

    if setup.enabled("PEER", "Set up a DMR peer uplink?")? {
        let listen = quoted(setup.value("PEER_LISTEN", "Peer listen address [0.0.0.0:54001]:", Some("0.0.0.0:54001"))?);
        let upstream = quoted(setup.value("PEER_MASTER", "Upstream master address (host:port):", None)?);
        let callsign = quoted(setup.value("CALLSIGN", "Your callsign:", None)?);
        let radio_id: u32 = setup.value("PEER_RADIO_ID", "Your DMR ID:", std::env::var("OLU_INIT_RADIO_ID").ok().as_deref())?.parse().context("invalid DMR ID")?;
        let pass = if non_interactive {
            setup.value("PEER_PASS", "", None)?
        } else {
            rpassword::prompt_password("Upstream master passphrase: ")?
        };
        let file = parent.join("secrets/peer.pass");
        push_system("PEER", &format!(
            "mode = \"peer\"\nlisten = {listen}\nmaster = {upstream}\nradio_id = {radio_id}\npassphrase_file = {}\ninfo = {{ callsign = {callsign} }}\n",
            quoted(file.to_str().context("secret path must be UTF-8")?),
        ));
        secrets.push((file, pass));
    }

    if setup.enabled("M17", "Set up M17 reflector?")? {
        let listen = quoted(setup.value("M17_LISTEN", "M17 reflector listen address (0.0.0.0:17000):", Some("0.0.0.0:17000"))?);
        let cs = quoted(setup.value("M17_CALLSIGN", "M17 callsign (e.g. M17-OLU):", Some("M17-OLU"))?);
        let mods = quoted(setup.value("M17_MODULES", "Modules (e.g. ABC):", Some("ABC"))?);
        push_system(
            "M17-LOCAL",
            &format!("mode = \"m17-reflector\"\nlisten = {listen}\ncallsign = {cs}\nmodules = {mods}\n"),
        );
    }
    if setup.enabled("YSF", "Set up YSF reflector?")? {
        let listen = quoted(setup.value("YSF_LISTEN", "YSF reflector listen address (0.0.0.0:42000):", Some("0.0.0.0:42000"))?);
        let rn = quoted(setup.value("YSF_NAME", "Reflector name (e.g. OLU Example):", Some("OLU Example"))?);
        push_system(
            "YSF-LOCAL",
            &format!(
                "mode = \"ysf-reflector\"\nlisten = {listen}\nreflector_name = {rn}\ndescription = \"OLU\"\npoll_name = \"OLU\"\n"
            ),
        );
    }
    if setup.enabled("DSTAR", "Set up D-STAR DExtra reflector?")? {
        let listen = quoted(setup.value("DSTAR_LISTEN", "D-STAR reflector listen address (0.0.0.0:30001):", Some("0.0.0.0:30001"))?);
        let cs = quoted(setup.value("DSTAR_CALLSIGN", "D-STAR callsign (e.g. XRF999):", Some("XRF999"))?);
        let mods = quoted(setup.value("DSTAR_MODULES", "Modules (e.g. ABC):", Some("ABC"))?);
        push_system(
            "DSTAR-LOCAL",
            &format!(
                "mode = \"dstar-reflector\"\nlisten = {listen}\nprotocol = \"dextra\"\ncallsign = {cs}\nmodules = {mods}\n"
            ),
        );
    }
    if setup.enabled("NXDN", "Set up NXDN reflector?")? {
        let listen = quoted(setup.value("NXDN_LISTEN", "NXDN reflector listen address (0.0.0.0:41400):", Some("0.0.0.0:41400"))?);
        let tg: u32 = setup.value("NXDN_TG", "NXDN talkgroup (e.g. 10200):", Some("10200"))?.parse().context("invalid talkgroup")?;
        push_system(
            "NXDN-LOCAL",
            &format!("mode = \"nxdn-reflector\"\nlisten = {listen}\ntg = {tg}\n"),
        );
    }
    if setup.enabled("P25", "Set up P25 Phase 1 reflector?")? {
        let listen = quoted(setup.value("P25_LISTEN", "P25 reflector listen address (0.0.0.0:41000):", Some("0.0.0.0:41000"))?);
        let tg: u32 = setup.value("P25_TG", "P25 talkgroup (e.g. 10200):", Some("10200"))?.parse().context("invalid talkgroup")?;
        push_system(
            "P25-LOCAL",
            &format!("mode = \"p25-reflector\"\nlisten = {listen}\ntg = {tg}\n"),
        );
    }

    if master && setup.enabled("ECHO", "Set up echo on TG 9999, slot 2?")? {
        push_system("ECHO", "mode = \"echo\"\n");
        push_bridge("ECHO", &[("MASTER", 2, 9999), ("ECHO", 2, 9999)]);
    }
    if master && setup.enabled("WX", "Set up weather alerts (requires TTS and AMBE+2)?")? {
        let radio_id: u32 = setup.value("WX_RADIO_ID", "Weather radio ID [9990]:", Some("9990"))?.parse().context("invalid weather radio ID")?;
        let argv = setup.value("WX_TTS", "TTS executable and arguments, separated by commas:", None)?;
        let zones = setup.value("WX_ZONES", "NWS zones, separated by commas:", None)?;
        let list = |value: &str| value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| quoted(s).to_string()).collect::<Vec<_>>().join(", ");
        let tg: u32 = setup.value("WX_TG", "Weather talkgroup [10]:", Some("10"))?.parse().context("invalid weather talkgroup")?;
        push_system("WX", &format!(
            "mode = \"weather\"\nradio_id = {radio_id}\ntts = [{}]\n[[system.area]]\nname = \"Weather Area\"\nzones = [{}]\ntg = {tg}\n",
            list(&argv), list(&zones),
        ));
        push_bridge("WEATHER", &[("MASTER", 2, tg), ("WX", 2, tg)]);
    }

    let admin = if setup.enabled("WEB_ADMIN", "Create the administrator later in the web UI?")? {
        None
    } else {
        let name = setup.value("ADMIN", "Admin username [admin]:", Some("admin"))?;
        let pass = if non_interactive { std::env::var("OLU_INIT_ADMIN_PASS").context("set OLU_INIT_ADMIN_PASS or OLU_INIT_WEB_ADMIN=yes")? } else { password(true)? };
        Some((name, pass))
    };

    let listen = quoted(setup.value("API_LISTEN", "API listen address [127.0.0.1:8080]:", Some("127.0.0.1:8080"))?);
    let mut text = format!(
        "# Generated by olud init\nversion = 1\n\n[api]\nlisten = {listen}\nusers_file = {}\n\n",
        quoted(users.to_str().context("users path must be UTF-8")?),
    );
    text.push_str(&systems.join("\n"));
    text.push_str(&bridges);
    let cfg = olu_config::Config::from_toml(&text)?;

    std::fs::create_dir_all(parent)?;
    let work = parent.join(".olu-init");
    std::fs::create_dir(&work).with_context(|| format!("acquiring setup directory {}", work.display()))?;
    let mut created = Vec::new();
    let result = (|| -> Result<()> {
        for (target, secret) in &secrets {
            let dir = target.parent().expect("secret directory");
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(dir) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
            write_init_file(target, secret.as_bytes(), 0o600, &mut created)?;
        }
        check_config(&cfg, &path)?;
        if let Some((name, pass)) = admin {
            let staged = work.join("users.toml");
            Auth::load(&staged, cfg.api.session_hours)?.add_user(&name, Role::Admin, &pass)?;
            std::fs::hard_link(&staged, &users).with_context(|| format!("creating {}", users.display()))?;
            created.push(users);
        }
        let staged = work.join("olu.toml");
        write_init_file(&staged, text.as_bytes(), 0o644, &mut created)?;
        std::fs::hard_link(staged, &path).with_context(|| format!("creating {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        for file in created {
            let _ = std::fs::remove_file(file);
        }
    }
    std::fs::remove_dir_all(work)?;
    result?;
    println!("Initial setup complete. Configuration saved to {}", path.display());
    Ok(())
}

fn write_init_file(path: &Path, bytes: &[u8], mode: u32, created: &mut Vec<PathBuf>) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path).with_context(|| format!("creating {}", path.display()))?;
    created.push(path.to_path_buf());
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Show enabled listeners. Firewall commands use numeric ports and omit loopback and ephemeral listeners.
fn ports_cmd(config: &Path) -> Result<()> {
    use std::collections::BTreeSet;
    use std::net::{IpAddr, SocketAddr};
    let cfg = olu_config::Config::load(config)?;
    let mut firewall = BTreeSet::new();
    let mut show = |name: &str, addr: &str, protocol: &str| -> Result<()> {
        let (host, port) = addr.rsplit_once(':').with_context(|| format!("{name}: invalid listen address"))?;
        let port: u16 = port.parse().with_context(|| format!("{name}: invalid port"))?;
        let host = host.trim_matches(['[', ']']);
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| olu_core::net::canonical(ip).is_loopback());
        println!("  {addr}/{protocol} ({name})");
        if port != 0 && !loopback {
            firewall.insert((protocol.to_owned(), port));
        }
        Ok(())
    };
    println!("Listeners in {}", config.display());
    for system in cfg.systems.iter().filter(|s| s.enabled && !s.listen.is_empty()) {
        show(&system.name, &system.listen, "udp")?;
        if system.mode.is_echolink() {
            let mut control: SocketAddr = system.listen.parse()?;
            control.set_port(olu_config::ECHOLINK_CONTROL_PORT);
            show("EchoLink control", &control.to_string(), "udp")?;
        }
    }
    if cfg.api.enabled {
        show("Management API", &cfg.api.listen, "tcp")?;
    }
    if !firewall.is_empty() {
        println!("\nufw");
        for (protocol, port) in &firewall {
            println!("sudo ufw allow {port}/{protocol}");
        }
        println!("\nfirewalld");
        for (protocol, port) in &firewall {
            println!("sudo firewall-cmd --permanent --add-port={port}/{protocol}");
        }
        println!("sudo firewall-cmd --reload");
    }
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
            let config = config.unwrap_or_else(default_service_config);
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
        Cmd::Init { config, non_interactive } => init_cmd(config.as_deref(), non_interactive)?,
        Cmd::Ports { config } => ports_cmd(&config)?,
        Cmd::Check { config } => {
            let config = config.unwrap_or_else(default_service_config);
            let cfg = olu_config::Config::load(&config)?;
            check_config(&cfg, &config)?;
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

fn check_config(cfg: &olu_config::Config, config: &Path) -> Result<()> {
    if let Some(dprs) = cfg.global.dprs.as_ref().filter(|d| d.sends()) {
        dprs.read_passcode()?;
    }
    for s in cfg.systems.iter().filter(|s| s.enabled && s.mode.is_dmr() && !s.mode.is_builtin()) {
        olud::dmr_secret_ok(s)?;
    }
    let reg = olud::codec_registry(cfg);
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
        olud::cross_bridge_ready(cfg, &reg, b).map_err(|e| anyhow::anyhow!("cross_bridge {}: unavailable: {e}", b.name))?;
    }
    println!("{}: OK ({} systems, {} bridges)", config.display(), cfg.systems.len(), cfg.bridges.len());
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
