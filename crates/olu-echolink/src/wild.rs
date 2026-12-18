//! Callsign wildcards: `*` matches any run, `?` any one character,
//! everything else compares ASCII case-insensitively.

pub fn matches(pattern: &str, callsign: &str) -> bool {
    let p = pattern.as_bytes();
    let s = callsign.as_bytes();
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, si));
            pi += 1;
        } else if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&s[si])) {
            pi += 1;
            si += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(matches("*-*", "w1aw-l"));
        assert!(!matches("*-*", "W1AW"));
        assert!(matches("n?call*", "N0CALL-R"));
    }

    #[test]
    fn edge_cases() {
        assert!(matches("", ""));
        assert!(!matches("", "A"));
        assert!(matches("*", ""));
        assert!(matches("W1AW", "w1aw"));
        assert!(!matches("W1AW", "W1AW-L"));
        assert!(!matches("?", ""));
        assert!(matches("*A*B*", "xxaxxbxx"));
        assert!(!matches("*A*B*", "xxbxxaxx"));
        assert!(matches("*-R", "N0CALL-R"));
        assert!(!matches("*-R", "N0CALL-L"));
    }
}
