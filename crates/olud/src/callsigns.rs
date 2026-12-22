//! Callsigns and first names for DMR (and P25) radio IDs, from the RadioID.net user list, and
//! for NXDN IDs from its NXDN list. The
//! list (about 17 MB of CSV, updated daily upstream) is kept in `global.data_dir`, loaded at
//! start and refreshed once a day; calls are labelled as they start.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

const FILE: &str = "radioid-users.csv";
/// NXDN radio IDs, which are not DMR IDs, in the same layout.
pub const NXDN_FILE: &str = "radioid-nxdn.csv";
pub const NXDN_URL: &str = "https://database.radioid.net/static/nxdn.csv";
/// How often the list is fetched again.
pub const REFRESH: Duration = Duration::from_secs(24 * 3600);
const USER_AGENT: &str = concat!("OpenLinkUniversal/", env!("CARGO_PKG_VERSION"), " (callsign lookup)");

/// Radio ID -> (callsign, first name).
type Users = HashMap<u32, (Box<str>, Box<str>)>;

/// Callsign -> the radio ID its calls are sent under in other modes.
type Ids = HashMap<Box<str>, u32>;

/// Radio ID -> (callsign, first name), and callsign -> radio ID.
#[derive(Default)]
pub struct Directory {
    map: RwLock<(Users, Ids)>,
}

impl std::fmt::Debug for Directory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Directory({} users)", self.len())
    }
}

impl Directory {
    pub fn lookup(&self, id: u32) -> Option<(String, String)> {
        self.map.read().expect("callsigns").0.get(&id).map(|(c, n)| (c.to_string(), n.to_string()))
    }

    /// The radio ID of a callsign (as heard on D-STAR or YSF: letters and digits, any case,
    /// maybe with a suffix after a space or '/'): its lowest ID that fits DMR's 24 bits, so
    /// a person's own ID rather than one of their hotspots'.
    pub fn id_of(&self, call: &str) -> Option<u32> {
        let call = call.trim().split([' ', '/', '-']).next()?.to_ascii_uppercase();
        self.map.read().expect("callsigns").1.get(call.as_str()).copied()
    }

    pub fn len(&self) -> usize {
        self.map.read().expect("callsigns").0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn replace(&self, m: Users) {
        let ids = ids(&m);
        *self.map.write().expect("callsigns") = (m, ids);
    }
}

/// The fields of one CSV line (quotes and doubled quotes handled).
fn fields(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Radio ID, callsign and first name from each line after the header.
pub fn parse(csv: &str) -> Users {
    let mut m = HashMap::new();
    for line in csv.lines().skip(1) {
        let f = fields(line.trim_end_matches('\r'));
        let (Some(id), Some(call)) = (f.first().and_then(|v| v.trim().parse::<u32>().ok()), f.get(1).map(|v| v.trim())) else { continue };
        if call.is_empty() || call.len() > 12 || !call.chars().all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '-') {
            continue;
        }
        let name: String = f.get(2).map(|v| v.trim()).unwrap_or("").chars().take(24).collect();
        m.insert(id, (call.to_ascii_uppercase().into_boxed_str(), name.into_boxed_str()));
    }
    m
}

/// Each callsign's lowest radio ID that fits 24 bits.
fn ids(m: &Users) -> Ids {
    let mut ids: Ids = HashMap::with_capacity(m.len());
    for (&id, (call, _)) in m.iter().filter(|(&id, _)| id > 0 && id <= 0xFF_FFFF) {
        let e = ids.entry(call.clone()).or_insert(id);
        *e = (*e).min(id);
    }
    ids
}

/// Writes a state file readable by its owner only (whatever the process umask).
pub(crate) fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    std::io::Write::write_all(&mut f, data)
}

fn age(p: &Path) -> Option<Duration> {
    std::fs::metadata(p).ok()?.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok())
}

fn download(url: &str, dest: &Path) -> anyhow::Result<usize> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(120)).user_agent(USER_AGENT).build();
    let resp = agent.get(url).call().map_err(|e| anyhow::anyhow!("{url}: {e}"))?;
    let mut body = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(resp.into_reader(), 200 << 20), &mut body)?;
    let n = parse(&body).len();
    anyhow::ensure!(n > 1000, "{url}: only {n} users in the list; keeping the old one");
    let tmp = dest.with_extension("csv.part");
    write_private(&tmp, body.as_bytes())?;
    std::fs::rename(&tmp, dest)?;
    Ok(n)
}

/// Loads the kept list, then keeps it fresh: fetched now if missing or older than a day, then
/// daily. Runs until the process ends.
pub fn start(dir: PathBuf, url: String, d: Arc<Directory>) {
    start_list(dir, FILE, url, d, "callsign list");
}

/// The same for another list in the same layout, kept as `file`.
pub fn start_list(dir: PathBuf, file: &'static str, url: String, d: Arc<Directory>, what: &'static str) {
    tokio::spawn(async move {
        let p = dir.join(file);
        let load = |p: PathBuf, d: Arc<Directory>| async move {
            let r = tokio::task::spawn_blocking(move || std::fs::read_to_string(&p).map(|s| parse(&s))).await;
            if let Ok(Ok(m)) = r {
                d.replace(m);
            }
        };
        load(p.clone(), d.clone()).await;
        if !d.is_empty() {
            tracing::info!(users = d.len(), list = what, "loaded");
        }
        loop {
            let wait = age(&p).map_or(Duration::ZERO, |a| REFRESH.saturating_sub(a));
            tokio::time::sleep(wait).await;
            let (u, dest) = (url.clone(), p.clone());
            match tokio::task::spawn_blocking(move || download(&u, &dest)).await {
                Ok(Ok(n)) => {
                    load(p.clone(), d.clone()).await;
                    tracing::info!(users = n, list = what, "refreshed");
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, list = what, "not refreshed; trying again in an hour");
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                }
                Err(e) => tracing::warn!(error = %e, list = what, "download task failed"),
            }
            if age(&p).is_none_or(|a| a >= REFRESH) {
                // The file could not be written or dated: do not spin.
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_the_user_list() {
        let csv = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\r\n1023007,VA3BOC,Hans,,Cornwall,Ontario,Canada\r\n1234568,kc2abc,\"Mary, Jo\",X,\"Edison, Town\",New Jersey,United States\r\nbad,LINE\r\n42,,NoCall,,,,\r\n43,HAS SPACE,X,,,,\r\n";
        let m = super::parse(csv);
        assert_eq!(m.len(), 2);
        assert_eq!(m[&1023007], ("VA3BOC".into(), "Hans".into()));
        assert_eq!(m[&1234568], ("KC2ABC".into(), "Mary, Jo".into()));
        let d = super::Directory::default();
        d.replace(super::parse("RADIO_ID,CALLSIGN\n1234568,KC2ABC\n1234567,KC2ABC\n123456701,KC2ABC\n123456700,W1XYZ\n"));
        assert_eq!(d.id_of("kc2abc"), Some(1234567));
        assert_eq!(d.id_of("KC2ABC  B"), Some(1234567));
        assert_eq!(d.id_of("KC2ABC/P"), Some(1234567));
        // Only a hotspot ID, too long for a DMR source: none.
        assert_eq!(d.id_of("W1XYZ"), None);
        assert_eq!(d.id_of(""), None);
        assert_eq!(super::fields(r#"a,"b ""c""",d"#), ["a", r#"b "c""#, "d"]);
    }
}
