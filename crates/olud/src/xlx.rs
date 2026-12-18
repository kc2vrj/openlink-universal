//! XLX directory registration ("calling home"). Every `push_secs` the reflector reports itself
//! to the XLX directory (xlxapi.rlx.lu), which publishes the XLX host list that hotspots
//! download. The first report claims the reflector name with a random 16-character hash; later
//! reports must carry the same hash, so it is kept in `global.data_dir` (a hash lost to a wiped
//! /tmp locks the name until the directory's operators release it).

use olu_config::XlxCallHome;
use rand::Rng;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// When olud started: the uptime reported, across config applies.
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Note the process start (call once, early).
pub fn mark_start() {
    STARTED.get_or_init(Instant::now);
}

const HASH_FILE: &str = "xlx-callhome.hash";
const HASH_LEN: usize = 16;
const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (XLX call home)");
const VERSION: &str = concat!("OpenLinkUniversal-", env!("CARGO_PKG_VERSION"));

pub fn hash_path(dir: &Path) -> PathBuf {
    dir.join(HASH_FILE)
}

fn valid_hash(h: &str) -> bool {
    h.len() == HASH_LEN && h.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The saved hash, or a new one saved (mode 0600) for every later report.
pub fn load_or_create_hash(dir: &Path) -> anyhow::Result<String> {
    let p = hash_path(dir);
    match std::fs::read_to_string(&p) {
        Ok(s) if valid_hash(s.trim()) => return Ok(s.trim().to_string()),
        Ok(_) => anyhow::bail!("{} is not a {HASH_LEN}-character hash; fix or remove it", p.display()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        Err(_) => {}
    }
    const CHARS: &[u8] = b"1234567890abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut r = rand::thread_rng();
    let h: String = (0..HASH_LEN).map(|_| CHARS[r.gen_range(0..CHARS.len())] as char).collect();
    crate::control::write_atomic(&p, h.as_bytes(), true)?;
    tracing::info!(file = %p.display(), "XLX call-home hash created: keep a copy, it proves the reflector name is yours");
    Ok(h)
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o
}

/// The document the XLX dashboard posts as the form field `xml`.
pub fn document(c: &XlxCallHome, hash: &str, uptime: Duration) -> String {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<query>CallingHome</query>\n<reflector>\n");
    for (tag, v) in [
        ("name", c.reflector.as_str()),
        ("uptime", &uptime.as_secs().to_string()),
        ("hash", hash),
        ("url", &c.dashboard_url),
        ("country", &c.country),
        ("comment", &c.comment),
        ("ip", c.override_ip.as_deref().unwrap_or("")),
        ("reflectorversion", VERSION),
    ] {
        x.push_str(&format!("   <{tag}>{}</{tag}>\n", esc(v)));
    }
    x.push_str("</reflector>\n<interlinks>\n</interlinks>");
    x
}

fn push(c: &XlxCallHome, hash: &str, uptime: Duration) -> anyhow::Result<String> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).user_agent(USER_AGENT).build();
    let doc = document(c, hash, uptime);
    let r = agent.post(&c.server_url).send_form(&[("xml", doc.as_str())])?;
    let body = r.into_string().unwrap_or_default();
    Ok(body.trim().chars().take(200).collect())
}

/// Report now, then every `push_secs`, until the engine stops (an apply starts it again with
/// the new settings; a removed `[xlx_callhome]` is not started again).
pub async fn task(c: XlxCallHome, dir: PathBuf, mut shutdown: watch::Receiver<bool>) {
    let started = *STARTED.get_or_init(Instant::now);
    {
        let d = dir.clone();
        let hash = match tokio::task::spawn_blocking(move || load_or_create_hash(&d)).await {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "XLX call home disabled: no hash");
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "XLX call home disabled");
                return;
            }
        };
        let mut ok_before = false;
        loop {
            let (cc, h, up) = (c.clone(), hash.clone(), started.elapsed());
            // A slow directory must not hold up an engine stop (and with it a config apply):
            // the request is left to finish on its own.
            let pushed = tokio::select! {
                r = tokio::task::spawn_blocking(move || push(&cc, &h, up)) => r,
                r = shutdown.changed() => {
                    if r.is_err() || *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            };
            match pushed {
                Ok(Ok(reply)) => {
                    if ok_before {
                        tracing::debug!(reflector = %c.reflector, %reply, "XLX directory updated");
                    } else {
                        tracing::info!(reflector = %c.reflector, %reply, "XLX directory updated");
                    }
                    ok_before = true;
                }
                Ok(Err(e)) => {
                    tracing::warn!(reflector = %c.reflector, error = %e, "XLX call home failed; trying again later");
                    ok_before = false;
                }
                Err(e) => tracing::warn!(error = %e, "XLX call home task failed"),
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(c.push_secs)) => {}
                r = shutdown.changed() => {
                    if r.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> XlxCallHome {
        olu_config::Config::from_toml("version = 1\n[global]\ndata_dir = \"/tmp\"\n[xlx_callhome]\nreflector = \"XLX999\"\ndashboard_url = \"https://dmr.example\"\ncountry = \"USA\"\ncomment = \"NJ & NC <linked>\"\n").unwrap().xlx_callhome.unwrap()
    }

    #[test]
    fn document_matches_the_dashboard_layout() {
        let x = document(&cfg(), "abcdEFGH12345678", Duration::from_secs(4242));
        assert!(x.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<query>CallingHome</query>\n<reflector>"));
        for want in ["<name>XLX999</name>", "<uptime>4242</uptime>", "<hash>abcdEFGH12345678</hash>", "<url>https://dmr.example</url>", "<country>USA</country>", "<comment>NJ &amp; NC &lt;linked&gt;</comment>", "<ip></ip>", "<interlinks>\n</interlinks>"] {
            assert!(x.contains(want), "{want} in {x}");
        }
    }

    #[test]
    fn hash_is_created_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("olu-xlx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(hash_path(&dir));
        let a = load_or_create_hash(&dir).unwrap();
        assert!(valid_hash(&a));
        assert_eq!(load_or_create_hash(&dir).unwrap(), a, "the same hash after a restart");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(hash_path(&dir)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(hash_path(&dir), "short").unwrap();
        assert!(load_or_create_hash(&dir).is_err(), "a damaged hash is not silently replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_posts_the_document_as_a_form_field() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = cfg();
        c.server_url = format!("http://{}/api.php", l.local_addr().unwrap());
        let srv = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).unwrap();
                req.extend_from_slice(&buf[..n]);
                let t = String::from_utf8_lossy(&req);
                if let Some(i) = t.find("\r\n\r\n") {
                    let len: usize = t.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                    if req.len() >= i + 4 + len {
                        break;
                    }
                }
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").unwrap();
            String::from_utf8(req).unwrap()
        });
        assert_eq!(push(&c, "abcdEFGH12345678", Duration::from_secs(7)).unwrap(), "OK");
        let req = srv.join().unwrap();
        assert!(req.starts_with("POST /api.php "), "{req}");
        assert!(req.to_ascii_lowercase().contains("content-type: application/x-www-form-urlencoded"));
        let body = &req[req.find("\r\n\r\n").unwrap() + 4..];
        let (k, v) = body.split_once('=').unwrap();
        assert_eq!(k, "xml");
        let decoded: String = {
            let b = v.replace('+', " ");
            let mut out = Vec::new();
            let bytes = b.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%' {
                    out.push(u8::from_str_radix(&b[i + 1..i + 3], 16).unwrap());
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            String::from_utf8(out).unwrap()
        };
        assert_eq!(decoded, document(&c, "abcdEFGH12345678", Duration::from_secs(7)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_does_not_wait_for_a_silent_directory() {
        // Accepts the connection and never answers.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = cfg();
        c.server_url = format!("http://{}/api.php", l.local_addr().unwrap());
        let hold = std::thread::spawn(move || {
            let conn = l.accept();
            std::thread::sleep(Duration::from_secs(3));
            drop(conn);
        });
        let dir = std::env::temp_dir().join(format!("olu-xlx-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = watch::channel(false);
        let t = tokio::spawn(task(c, dir.clone(), rx));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let t0 = Instant::now();
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), t).await.expect("the task stopped during the push").unwrap();
        assert!(t0.elapsed() < Duration::from_secs(1), "stop took {:?}", t0.elapsed());
        let _ = hold.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_is_checked() {
        let base = "version = 1\n[global]\ndata_dir = \"/tmp\"\n[xlx_callhome]\n";
        assert!(olu_config::Config::from_toml(&format!("{base}reflector = \"XLX999\"\n")).is_ok());
        for bad in ["reflector = \"XRF999\"", "reflector = \"XLX31\"", "reflector = \"XLX999\"\npush_secs = 60", "reflector = \"XLX999\"\noverride_ip = \"nope\""] {
            assert!(olu_config::Config::from_toml(&format!("{base}{bad}\n")).is_err(), "{bad}");
        }
        assert!(olu_config::Config::from_toml("version = 1\n[xlx_callhome]\nreflector = \"XLX999\"\n").is_err(), "needs data_dir");
    }
}
