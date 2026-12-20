//! Process and host figures for the API, the web UI and `/metrics`: CPU, memory, threads, load and
//! network counters. Read from `/proc` on Linux; elsewhere the fields are absent.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Interface {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Host {
    pub uptime_secs: u64,
    /// CPU seconds used by olud (user + system).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<f64>,
    /// Share of one core used since the previous sample (100 = one core busy).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
    /// Memory of olud the kernel has moved to swap: a leak can show here and not in `rss_bytes`.
    pub swap_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_fds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_avg: Option<[f64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_available_bytes: Option<u64>,
    pub cpus: usize,
    pub interfaces: Vec<Interface>,
}

#[derive(Default)]
pub struct Sampler {
    last: Mutex<Option<(Instant, f64)>>,
}

#[cfg(target_os = "linux")]
fn ticks_per_sec() -> f64 {
    // SAFETY: sysconf has no preconditions.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 { t as f64 } else { 100.0 }
}

#[cfg(target_os = "linux")]
fn page_size() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if p > 0 { p as u64 } else { 4096 }
}

/// utime + stime from /proc/self/stat (fields 14 and 15, after the parenthesised command name).
pub fn parse_cpu_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

pub fn parse_net_dev(s: &str) -> Vec<Interface> {
    s.lines()
        .skip(2)
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            (v.len() >= 12).then(|| Interface { name: name.trim().to_string(), rx_bytes: v[0], rx_packets: v[1], rx_dropped: v[3], tx_bytes: v[8], tx_packets: v[9], tx_dropped: v[11] })
        })
        .collect()
}

fn meminfo(s: &str, key: &str) -> Option<u64> {
    s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).map(|kb| kb * 1024)
}

impl Sampler {
    pub fn sample(&self, uptime_secs: u64) -> Host {
        let mut h = Host { uptime_secs, cpus: std::thread::available_parallelism().map_or(1, |n| n.get()), ..Default::default() };
        #[cfg(target_os = "linux")]
        {
            let read = |p: &str| std::fs::read_to_string(p).ok();
            if let Some(t) = read("/proc/self/stat").as_deref().and_then(parse_cpu_ticks) {
                let secs = t as f64 / ticks_per_sec();
                h.cpu_seconds = Some(secs);
                let now = Instant::now();
                let mut last = self.last.lock().expect("sampler");
                if let Some((t0, s0)) = *last {
                    let dt = now.duration_since(t0).as_secs_f64();
                    if dt > 0.2 {
                        h.cpu_percent = Some(((secs - s0) / dt * 1000.0).round() / 10.0);
                        *last = Some((now, secs));
                    }
                } else {
                    *last = Some((now, secs));
                }
            }
            if let Some(s) = read("/proc/self/statm") {
                h.rss_bytes = s.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).map(|p| p * page_size());
            }
            if let Some(s) = read("/proc/self/status") {
                h.threads = s.lines().find(|l| l.starts_with("Threads:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok());
                h.swap_bytes = s.lines().find_map(|l| l.strip_prefix("VmSwap:")).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()).map(|kb| kb * 1024);
            }
            h.open_fds = std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count() as u64);
            if let Some(s) = read("/proc/loadavg") {
                let v: Vec<f64> = s.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
                if v.len() == 3 {
                    h.load_avg = Some([v[0], v[1], v[2]]);
                }
            }
            if let Some(s) = read("/proc/meminfo") {
                h.mem_total_bytes = meminfo(&s, "MemTotal:");
                h.mem_available_bytes = meminfo(&s, "MemAvailable:");
            }
            if let Some(s) = read("/proc/net/dev") {
                h.interfaces = parse_net_dev(&s);
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc() {
        let stat = "1234 (ol ud) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 12 0 1000 1000000 500 18446744073709551615";
        assert_eq!(parse_cpu_ticks(stat), Some(300));
        let dev = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 100 2 0 0 0 0 0 0 100 2 0 0 0 0 0 0\n  eth0: 5000 40 0 3 0 0 0 0 7000 50 0 1 0 0 0 0\n";
        let i = parse_net_dev(dev);
        assert_eq!(i.len(), 2);
        assert_eq!((i[1].name.as_str(), i[1].rx_bytes, i[1].rx_dropped, i[1].tx_bytes, i[1].tx_packets, i[1].tx_dropped), ("eth0", 5000, 3, 7000, 50, 1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn samples_this_process() {
        let s = Sampler::default();
        let h = s.sample(1);
        assert!(h.swap_bytes.is_some());
        assert!(h.rss_bytes.unwrap() > 0 && h.threads.unwrap() >= 1 && h.cpu_seconds.is_some());
    }
}
