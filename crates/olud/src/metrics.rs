//! Prometheus text exposition (`GET /metrics`).

use crate::host::Host;
use crate::status::Status;
use std::fmt::Write;

/// Label value escaping (backslash, quote, newline).
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

struct Out(String);

impl Out {
    fn help(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }
    fn v(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        let l: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{}\"", esc(v))).collect();
        if l.is_empty() {
            let _ = writeln!(self.0, "{name} {value}");
        } else {
            let _ = writeln!(self.0, "{name}{{{}}} {value}", l.join(","));
        }
    }
}

/// A system counts as up once linked, connected or serving; not while starting, logging in,
/// linking, unlinked, rejected or unavailable.
pub fn is_up(state: &str) -> bool {
    let s = state.to_ascii_lowercase();
    const DOWN: [&str; 12] = ["starting", "connecting", "linking", "unlinked", "rejected", "disconnected", "sent", "unavailable", "error", "unreachable", "no ambe", "not logged in"];
    !s.is_empty() && !DOWN.iter().any(|d| s.contains(d))
}

pub fn render(st: &Status, host: &Host, codecs: &[(String, Option<olu_codec::dvsi::DeviceStatus>)]) -> String {
    let mut o = Out(String::new());
    o.help("olu_up", "gauge", "1 while olud runs.");
    o.v("olu_up", &[("version", env!("CARGO_PKG_VERSION"))], 1.0);

    o.help("olu_system_up", "gauge", "1 if the system is linked, listening or serving.");
    for (n, s) in &st.systems {
        o.v("olu_system_up", &[("system", n), ("mode", &s.mode)], f64::from(u8::from(is_up(&s.state))));
    }
    for (metric, help, get) in [
        ("olu_system_rx_packets_total", "Packets received.", (|s: &crate::status::SystemStatus| s.rx_packets) as fn(&crate::status::SystemStatus) -> u64),
        ("olu_system_tx_packets_total", "Packets sent.", |s| s.tx_packets),
        ("olu_system_dropped_malformed_total", "Packets dropped as malformed.", |s| s.dropped_malformed),
        ("olu_system_dropped_filtered_total", "OpenBridge frames refused by the talkgroup, subscriber or slot rules.", |s| s.dropped_filtered),
        ("olu_system_dropped_queue_full_total", "Frames dropped because the system's queue was full.", |s| s.dropped_queue_full),
        ("olu_system_dropped_queue_closed_total", "Frames dropped because their receiver had gone.", |s| s.dropped_queue_closed),
        ("olu_system_dropped_late_total", "Cross bridges: frames dropped as too late to play.", |s| s.dropped_late),
        ("olu_system_dropped_denied_total", "Packets dropped by the system's allow/deny lists.", |s| s.dropped_denied),
        ("olu_system_dropped_rate_limited_total", "Packets dropped over the per-source rate limit.", |s| s.dropped_rate_limited),
    ] {
        o.help(metric, "counter", help);
        for (n, s) in &st.systems {
            o.v(metric, &[("system", n), ("mode", &s.mode)], get(s) as f64);
        }
    }
    o.help("olu_system_peers", "gauge", "Connected peers (DMR) or linked clients (reflectors).");
    for (n, s) in &st.systems {
        let clients = s.clients.as_array().map_or(0, |a| a.len()).max(s.peers.len());
        o.v("olu_system_peers", &[("system", n)], clients as f64);
    }

    let active = st.last_heard.iter().filter(|h| h.duration_ms.is_none()).count();
    o.help("olu_calls_active", "gauge", "Calls in progress (started, not yet ended).");
    o.v("olu_calls_active", &[], active as f64);

    // Transcoder (cross bridge) load: the status JSON of each "transcoder" system.
    let mut xc = Vec::new();
    for (n, s) in &st.systems {
        if s.mode == "transcoder" {
            if let Some(o) = s.clients.as_object() {
                xc.push((n.clone(), o.clone()));
            }
        }
    }
    for (key, metric, kind, help) in [
        ("streams", "olu_xcode_streams_total", "counter", "Streams transcoded."),
        ("frames_in", "olu_xcode_frames_in_total", "counter", "Frames received by the transcoder."),
        ("frames_out", "olu_xcode_frames_out_total", "counter", "Frames sent by the transcoder."),
        ("codec_errors", "olu_xcode_codec_errors_total", "counter", "Codec errors."),
        ("refused", "olu_xcode_refused_total", "counter", "Streams refused (encrypted, data-only)."),
        ("over_capacity", "olu_xcode_over_capacity_total", "counter", "Streams refused at max_streams."),
        ("busy_us", "olu_xcode_busy_microseconds_total", "counter", "Time spent decoding and encoding."),
        ("max_us", "olu_xcode_max_microseconds", "gauge", "Longest time spent on one input frame."),
    ] {
        o.help(metric, kind, help);
        for (n, m) in &xc {
            if let Some(v) = m.get(key).and_then(|v| v.as_f64()) {
                o.v(metric, &[("bridge", n.trim_start_matches("xc:"))], v);
            }
        }
    }

    o.help("olu_codec_device_open", "gauge", "1 if the hardware codec device is open.");
    for (n, d) in codecs {
        if let Some(d) = d {
            o.v("olu_codec_device_open", &[("device", n)], f64::from(u8::from(d.open)));
        }
    }
    o.help("olu_codec_device_frames_total", "counter", "Frames processed by the hardware codec device.");
    o.help("olu_codec_device_errors_total", "counter", "Hardware codec device errors.");
    for (n, d) in codecs {
        if let Some(d) = d {
            o.v("olu_codec_device_frames_total", &[("device", n)], d.frames as f64);
            o.v("olu_codec_device_errors_total", &[("device", n)], d.errors as f64);
        }
    }

    o.help("olu_process_uptime_seconds", "gauge", "Seconds since olud started.");
    o.v("olu_process_uptime_seconds", &[], host.uptime_secs as f64);
    if let Some(v) = host.cpu_seconds {
        o.help("olu_process_cpu_seconds_total", "counter", "CPU time used by olud.");
        o.v("olu_process_cpu_seconds_total", &[], v);
    }
    if let Some(v) = host.rss_bytes {
        o.help("olu_process_resident_memory_bytes", "gauge", "Resident memory of olud.");
        o.v("olu_process_resident_memory_bytes", &[], v as f64);
    }
    if let Some(v) = host.swap_bytes {
        o.help("olu_process_swap_bytes", "gauge", "Memory of olud moved to swap.");
        o.v("olu_process_swap_bytes", &[], v as f64);
    }
    if let Some(v) = host.threads {
        o.help("olu_process_threads", "gauge", "Threads of olud.");
        o.v("olu_process_threads", &[], v as f64);
    }
    if let Some(v) = host.open_fds {
        o.help("olu_process_open_fds", "gauge", "Open file descriptors of olud.");
        o.v("olu_process_open_fds", &[], v as f64);
    }
    o.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposition_format() {
        let mut st = Status::default();
        st.systems.insert("RE\"F".into(), crate::status::SystemStatus { mode: "m17-reflector".into(), state: "listening".into(), rx_packets: 7, ..Default::default() });
        let t = render(&st, &Host { uptime_secs: 5, ..Default::default() }, &[]);
        assert!(t.contains("olu_system_rx_packets_total{system=\"RE\\\"F\",mode=\"m17-reflector\"} 7\n"), "{t}");
        assert!(t.contains("olu_system_up{system=\"RE\\\"F\",mode=\"m17-reflector\"} 1\n"));
        assert!(t.contains("# TYPE olu_calls_active gauge\nolu_calls_active 0\n"));
        for (state, up) in [("linked (XRF237)", true), ("3 peers", true), ("connected", true), ("idle", true), ("unlinked", false), ("loginsent", false), ("connecting", false), ("starting", false), ("unavailable: no codec", false), ("linking", false)] {
            assert_eq!(is_up(state), up, "{state}");
        }
        // Every sample line belongs to a declared metric.
        let declared: Vec<&str> = t.lines().filter_map(|l| l.strip_prefix("# TYPE ")).filter_map(|l| l.split(' ').next()).collect();
        for l in t.lines().filter(|l| !l.starts_with('#')) {
            let name = l.split(['{', ' ']).next().unwrap();
            assert!(declared.contains(&name), "{name} undeclared");
        }
    }

    #[test]
    fn grafana_dashboard_uses_only_exported_metrics() {
        let mut st = Status::default();
        let load = serde_json::json!({ "streams": 1, "frames_in": 1, "frames_out": 1, "codec_errors": 0, "refused": 0, "over_capacity": 0, "busy_us": 5, "max_us": 1 });
        st.systems.insert("xc:X".into(), crate::status::SystemStatus { mode: "transcoder".into(), state: "idle".into(), clients: load, ..Default::default() });
        let host = Host { uptime_secs: 1, cpu_seconds: Some(1.0), rss_bytes: Some(1), threads: Some(1), open_fds: Some(1), ..Default::default() };
        let dev = olu_codec::dvsi::DeviceStatus { product: "AMBE3000".into(), version: "V1".into(), open: true, frames: 1, errors: 0, last_error: String::new(), max_us: 1 };
        let t = render(&st, &host, &[("dvsi".into(), Some(dev))]);
        let exported: Vec<&str> = t.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split(['{', ' ']).next()).collect();
        let dash = include_str!("../../../packaging/grafana/olu-dashboard.json");
        let mut used = std::collections::BTreeSet::new();
        for (i, _) in dash.match_indices("olu_") {
            let name: String = dash[i..].chars().take_while(|c| c.is_ascii_lowercase() || *c == '_').collect();
            used.insert(name);
        }
        assert!(used.len() > 15, "{used:?}");
        for m in &used {
            assert!(exported.contains(&m.as_str()), "the dashboard uses {m}, which olud does not export");
        }
    }
}
