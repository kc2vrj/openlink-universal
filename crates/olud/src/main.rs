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

/// First-run setup: write an initial configuration file interactively, create the admin user,
/// generate secret files, then validate with `olud check`.
fn init_cmd(config: Option<&std::path::Path>, non_interactive: bool) -> Result<()> {
    let path = match config {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from("/etc/olu/olu.toml"),
    };

    // --- helpers -------------------------------------------------------------
    let ask = |prompt: &str| -> Result<String> {
        print!("{prompt} ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim().to_string())
    };
    let ask_env = |name: &str, prompt: &str| -> Result<String> {
        if let Ok(v) = std::env::var(name) {
            if !v.is_empty() {
                return Ok(v);
            }
        }
        if non_interactive {
            anyhow::bail!("{name} is required for --non-interactive");
        }
        ask(prompt)
    };
    let ask_bool = |prompt: &str| -> Result<bool> {
        loop {
            let ans = ask(&format!("{prompt} (y/n)"))?;
            match ans.to_lowercase().as_str() {
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => println!("please answer y or n"),
            }
        }
    };

    // --- questions -----------------------------------------------------------
    let _callsign = ask_env("OLU_INIT_CALLSIGN", "Your callsign (e.g. N0CALL):")?;
    let _radio_id: u32 = ask_env("OLU_INIT_RADIO_ID", "Your DMR ID (e.g. 3120001):")?
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid DMR ID: {e}"))?;
    let network = ask_env("OLU_INIT_NETWORK", "Network name (e.g. NC-MASTER):")?;
    let net_lower = network.to_lowercase();

    // --- secret directory ----------------------------------------------------
    let secret_dir = PathBuf::from("/etc/olu/secrets");
    std::fs::create_dir_all(&secret_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&secret_dir, std::fs::Permissions::from_mode(0o700))?;
    }

fn write_secret(dir: &std::path::Path, name: &str, value: &str) -> Result<()> {
        let p = dir.join(name);
        std::fs::write(&p, value)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
        }
        println!("wrote secret {name} to {}", p.display());
        Ok(())
    }

    // --- build config --------------------------------------------------------
    let mut systems: Vec<String> = Vec::new();
    let mut bridges: Vec<String> = Vec::new();
    let mut listen_ports: Vec<String> = Vec::new();

    let mut push_system = |name: &str, listen: &str, block: &str| {
        if !listen.is_empty() {
            listen_ports.push(listen.to_string());
        }
        systems.push(format!("[[system]]\nname = \"{name}\"\n{block}"));
    };

    let mut push_bridge = |name: &str, system: &str, ts: u8, tgid: u32| {
        bridges.push(format!(
            "\n[[bridge]]\nname = \"{name}\"\n[[bridge.rule]]\nsystem = \"{system}\"\nts = {ts}\ntgid = {tgid}\nactive = true\ntimeout_secs = 0\ntimer_type = \"NONE\"\n"
        ));
    };

    // --- master --------------------------------------------------------------
    if ask_bool("Set up a local DMR master (listens for repeaters/hotspots)?")? {
        let listen = ask_env("OLU_INIT_MASTER_LISTEN", "Master listen address (0.0.0.0:62031):")?;
        let pass = ask_env("OLU_INIT_MASTER_PASS", "Master passphrase (auto-generated if blank):")?;
        let pass = if pass.is_empty() {
            let mut s = String::new();
            for _ in 0..20 {
                s.push(char::from(b'A' + (rand::random::<u8>() % 26)));
            }
            s
        } else {
            pass
        };
        write_secret(&secret_dir, &format!("{net_lower}-master.pass"), &pass)?;
        push_system(
            "MASTER",
            &listen,
            &format!(
                "mode = \"master\"\nlisten = \"{listen}\"\npassphrase_file = \"/etc/olu/secrets/{network}-master.pass\"\nrepeat = true\nmax_peers = 20\ngroup_hangtime_secs = 5\nunit = true\n"
            ),
        );
        push_bridge("LOCAL", "MASTER", 1, 9);
        push_bridge("LOCAL", "MASTER", 2, 9);
    }

    // --- peer/uplink ---------------------------------------------------------
    if ask_bool("Set up a DMR peer (connect to another master)?")? {
        let listen = ask_env("OLU_INIT_PEER_LISTEN", "Peer listen address (0.0.0.0:54001):")?;
        let master = ask_env("OLU_INIT_PEER_MASTER", "Master address (host:port):")?;
        let radio_id: u32 = ask_env("OLU_INIT_PEER_RADIO_ID", "Your DMR ID (e.g. 3120001):")?
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid DMR ID: {e}"))?;
        let pass = ask_env("OLU_INIT_PEER_PASS", "Peer passphrase (auto-generated if blank):")?;
        let pass = if pass.is_empty() {
            let mut s = String::new();
            for _ in 0..20 {
                s.push(char::from(b'A' + (rand::random::<u8>() % 26)));
            }
            s
        } else {
            pass
        };
        write_secret(&secret_dir, &format!("{net_lower}-peer.pass"), &pass)?;
        push_system(
            "PEER",
            &listen,
            &format!(
                "mode = \"peer\"\nlisten = \"{listen}\"\nmaster = \"{master}\"\nradio_id = {radio_id}\npassphrase_file = \"/etc/olu/secrets/{network}-peer.pass\"\n"
            ),
        );
    }

    // --- reflectors ----------------------------------------------------------
    if ask_bool("Set up an M17 reflector?")? {
        let listen = ask_env("OLU_INIT_M17_LISTEN", "M17 reflector listen address (0.0.0.0:17000):")?;
        let cs = ask_env("OLU_INIT_M17_CALLSIGN", "M17 callsign (e.g. M17-OLU):")?;
        let mods = ask_env("OLU_INIT_M17_MODULES", "Modules (e.g. ABC):")?;
        push_system(
            "M17-LOCAL",
            &listen,
            &format!("mode = \"m17-reflector\"\nlisten = \"{listen}\"\ncallsign = \"{cs}\"\nmodules = \"{mods}\"\n"),
        );
    }
    if ask_bool("Set up a YSF reflector?")? {
        let listen = ask_env("OLU_INIT_YSF_LISTEN", "YSF reflector listen address (0.0.0.0:42000):")?;
        let rn = ask_env("OLU_INIT_YSF_NAME", "Reflector name (e.g. OLU Example):")?;
        push_system(
            "YSF-LOCAL",
            &listen,
            &format!(
                "mode = \"ysf-reflector\"\nlisten = \"{listen}\"\nreflector_name = \"{rn}\"\ndescription = \"OLU\"\npoll_name = \"OLU\"\n"
            ),
        );
    }
    if ask_bool("Set up a D-STAR DExtra reflector?")? {
        let listen = ask_env("OLU_INIT_DSTAR_LISTEN", "D-STAR reflector listen address (0.0.0.0:30001):")?;
        let cs = ask_env("OLU_INIT_DSTAR_CALLSIGN", "D-STAR callsign (e.g. XRF999):")?;
        let mods = ask_env("OLU_INIT_DSTAR_MODULES", "Modules (e.g. ABC):")?;
        push_system(
            "DSTAR-LOCAL",
            &listen,
            &format!(
                "mode = \"dstar-reflector\"\nlisten = \"{listen}\"\nprotocol = \"dextra\"\ncallsign = \"{cs}\"\nmodules = \"{mods}\"\n"
            ),
        );
    }
    if ask_bool("Set up an NXDN reflector?")? {
        let listen = ask_env("OLU_INIT_NXDN_LISTEN", "NXDN reflector listen address (0.0.0.0:41400):")?;
        let tg = ask_env("OLU_INIT_NXDN_TG", "NXDN talkgroup (e.g. 10200):")?;
        push_system(
            "NXDN-LOCAL",
            &listen,
            &format!("mode = \"nxdn-reflector\"\nlisten = \"{listen}\"\ntg = {tg}\n"),
        );
    }
    if ask_bool("Set up a P25 Phase 1 reflector?")? {
        let listen = ask_env("OLU_INIT_P25_LISTEN", "P25 reflector listen address (0.0.0.0:41000):")?;
        let tg = ask_env("OLU_INIT_P25_TG", "P25 talkgroup (e.g. 10200):")?;
        push_system(
            "P25-LOCAL",
            &listen,
            &format!("mode = \"p25-reflector\"\nlisten = \"{listen}\"\ntg = {tg}\n"),
        );
    }

    // --- echo/weather/announce -----------------------------------------------
    if ask_bool("Set up the built-in echo (parrot) on TG 9999?")? {
        push_system("ECHO", "", "mode = \"echo\"\n");
        push_bridge("ECHO", "MASTER", 2, 9999);
        push_bridge("ECHO", "ECHO", 2, 9999);
    }
    if ask_bool("Set up weather alerts (needs tts + AMBE+2)?")? {
        let listen = ask_env("OLU_INIT_WX_LISTEN", "Weather system listen (leave blank to skip listen):")?;
        let rid: u32 = ask_env("OLU_INIT_WX_RADIO_ID", "Weather radio ID (e.g. 9990):")?
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid radio ID: {e}"))?;
        let tts = ask_env("OLU_INIT_WX_TTS", "TTS command (e.g. piper --model ... --output_raw):")?;
        let zones = ask_env("OLU_INIT_WX_ZONES", "NWS zones (comma-separated, e.g. WAC045):")?;
        let tgid: u32 = ask_env("OLU_INIT_WX_TG", "Weather talkgroup (e.g. 10):")?
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid talkgroup: {e}"))?;
        push_system(
            "WX",
            &listen,
            &format!(
                "mode = \"weather\"\nradio_id = {rid}\ntts = [{tts:?}]\n[[system.area]]\nname = \"Weather Area\"\nzones = [{zones:?}]\ntg = {tgid}\n",
            ),
        );
    }

    // --- admin user ----------------------------------------------------------
    let admin_name = ask_env("OLU_INIT_ADMIN", "Admin username (admin):")?;
    let admin_name = if admin_name.is_empty() { "admin".to_string() } else { admin_name };
    let admin_pass = if non_interactive {
        std::env::var("OLU_INIT_ADMIN_PASS")?
    } else {
        password(true)?
    };

    // --- write config --------------------------------------------------------
    let mut toml = String::new();
    toml.push_str("# OpenLink Universal — generated by `olud init`\n");
    toml.push_str("version = 1\n\n");
    toml.push_str("[global]\n");
    toml.push_str("ping_time_secs = 5\n");
    toml.push_str("max_missed = 3\n");
    toml.push_str("# data_dir = \"/var/lib/olu\"\n# callsign_lookup = true\n\n");
    toml.push_str("[api]\n");
    toml.push_str("listen = \"127.0.0.1:8080\"\n");
    toml.push_str("users_file = \"/etc/olu/users.toml\"\n");
    toml.push_str("# audit_file = \"/var/lib/olu/audit.log\"\n\n");
    for s in &systems {
        toml.push_str(s);
        toml.push('\n');
    }
    for b in &bridges {
        toml.push_str(b);
    }
    toml.push_str("\n# --- codecs ---\n");
    toml.push_str("# [codecs]\n");
    toml.push_str("# codec2_library = \"/usr/lib/x86_64-linux-gnu/libcodec2.so.1.0\"\n");
    toml.push_str("# tcd_library = \"/opt/olu/libolu_tcd.so\"\n");

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &toml)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    }
    println!("wrote configuration to {}", path.display());

    // --- create admin user ---------------------------------------------------
    let cfg = olu_config::Config::load(&path)?;
    let users_file = cfg.api.users_file.clone().ok_or_else(|| {
        anyhow::anyhow!("{}: set api.users_file in the config", path.display())
    })?;
    use olud::auth::{Auth, Role};
    let auth = Auth::load(std::path::Path::new(&users_file), cfg.api.session_hours)?;
    auth.add_user(&admin_name, Role::Admin, &admin_pass)?;
    println!("added admin user {admin_name} to {users_file}");

    // --- validate ------------------------------------------------------------
    println!("\nValidating configuration with `olud check`...");
    let check = std::process::Command::new("olud")
        .args(["check", "--config", path.to_str().unwrap()])
        .output()?;
    print!("{}", String::from_utf8_lossy(&check.stdout));
    eprint!("{}", String::from_utf8_lossy(&check.stderr));
    if !check.status.success() {
        anyhow::bail!("olud check failed (exit {})", check.status);
    }
    println!("\nInitial setup complete. Start olud with:\n  olud run --config {}", path.display());
    Ok(())
}

/// Print every UDP/TCP port the configuration listens on, plus ready-to-paste
/// ufw and firewalld commands.
fn ports_cmd(config: &PathBuf) -> Result<()> {
    let text = std::fs::read_to_string(config)?;
    let doc: toml_edit::DocumentMut = text.parse()?;

    let mut udp: Vec<String> = Vec::new();
    let mut tcp: Vec<String> = Vec::new();

    // Systems
    if let Some(sys) = doc.get("system").and_then(|v| v.as_array_of_tables()) {
        for s in sys {
            let mode = s.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            let listen = s.get("listen").and_then(|v| v.as_str()).unwrap_or("");
            if listen.is_empty() {
                continue;
            }
            let proto = match mode {
                "master" | "peer" | "ipsc-peer" | "ipsc-master" | "openbridge" => "udp",
                "m17-reflector" | "m17-client" => "udp",
                "ysf-reflector" | "ysf-client" => "udp",
                "dstar-reflector" | "dstar-client" => "udp",
                "nxdn-reflector" | "nxdn-client" => "udp",
                "p25-reflector" | "p25-client" => "udp",
                "usrp" | "iax2" | "echolink" => "udp",
                _ => "udp",
            };
            let entry = format!("{listen}/{proto}");
            if proto == "udp" {
                udp.push(entry);
            } else {
                tcp.push(entry);
            }
        }
    }

    // API
    if let Some(api) = doc.get("api").and_then(|v| v.as_table()) {
        if let Some(listen) = api.get("listen").and_then(|v| v.as_str()) {
            tcp.push(format!("{listen}/tcp"));
        }
    }

    udp.sort();
    udp.dedup();
    tcp.sort();
    tcp.dedup();

    println!("=== Ports in {} ===", config.display());
    if !udp.is_empty() {
        println!("\nUDP:");
        for p in &udp {
            println!("  {p}");
        }
    }
    if !tcp.is_empty() {
        println!("\nTCP:");
        for p in &tcp {
            println!("  {p}");
        }
    }

    println!("\n=== ufw ===");
    for p in &udp {
        let port = p.split('/').next().unwrap_or(p);
        println!("sudo ufw allow {port}/udp");
    }
    for p in &tcp {
        let port = p.split('/').next().unwrap_or(p);
        println!("sudo ufw allow {port}/tcp");
    }

    println!("\n=== firewalld ===");
    for p in &udp {
        let port = p.split('/').next().unwrap_or(p);
        println!("sudo firewall-cmd --permanent --add-port={port}/udp");
    }
    for p in &tcp {
        let port = p.split('/').next().unwrap_or(p);
        println!("sudo firewall-cmd --permanent --add-port={port}/tcp");
    }
    println!("sudo firewall-cmd --reload");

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
        Cmd::Init { config, non_interactive } => init_cmd(config.as_deref(), non_interactive)?,
        Cmd::Ports { config } => ports_cmd(&config)?,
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
