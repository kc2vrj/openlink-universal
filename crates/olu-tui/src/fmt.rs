//! Formatting helpers.

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Local (year, month, day, hour, minute, second) for a Unix time in milliseconds.
fn local(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
    #[cfg(unix)]
    {
        let t = (ms / 1000) as libc::time_t;
        // SAFETY: localtime_r only writes the `tm` it is given.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return (tm.tm_year as i64 + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32);
        }
    }
    utc(ms)
}

fn utc(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
    let s = (ms / 1000) as i64;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // Civil date from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

/// "HH:MM:SS", local time.
pub fn clock(ms: u64) -> String {
    let (_, _, _, h, m, s) = local(ms);
    format!("{h:02}:{m:02}:{s:02}")
}

/// "YYYY-MM-DD HH:MM:SS", local time.
pub fn date_time(ms: u64) -> String {
    let (y, mo, d, h, m, s) = local(ms);
    format!("{y}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

pub fn bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// "3 h 12 min", "4 min 9 s", "12 s".
pub fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        3600..=86_399 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    }
}

/// The same rule olud's metrics use: a system is up unless its state says otherwise.
pub fn is_up(state: &str) -> bool {
    const DOWN: [&str; 11] = ["starting", "connecting", "linking", "unlinked", "rejected", "disconnected", "sent", "unavailable", "error", "unreachable", "no ambe"];
    let s = state.to_ascii_lowercase();
    !s.is_empty() && !DOWN.iter().any(|d| s.contains(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc(1_796_826_167_744), (2026, 12, 9, 14, 22, 47));
        assert_eq!(utc(951_782_400_000), (2000, 2, 29, 0, 0, 0));
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(8_808_038), "8.4 MiB");
        assert_eq!(duration(6_000), "6 s");
        assert_eq!(duration(3_725_000), "1 h 2 min");
        assert!(is_up("0 peers") && is_up("linked") && !is_up("linking") && !is_up("disconnected") && !is_up(""));
    }
}
