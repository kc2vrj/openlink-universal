//! A parser for the Python literal subset used in HBLink3 `rules.py`: dicts, lists, tuples,
//! strings, integers, True/False/None, comments and trailing commas. Nothing is evaluated.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Py {
    Dict(Vec<(Py, Py)>),
    List(Vec<Py>),
    Str(String),
    Int(i64),
    Bool(bool),
    None,
}

impl Py {
    pub fn as_str(&self) -> Option<&str> {
        if let Py::Str(s) = self { Some(s) } else { None }
    }
    pub fn as_int(&self) -> Option<i64> {
        if let Py::Int(i) = self { Some(*i) } else { None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Py::Bool(b) => Some(*b),
            Py::Int(i) => Some(*i != 0),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&Py> {
        if let Py::Dict(kv) = self {
            kv.iter().find(|(k, _)| k.as_str() == Some(key)).map(|(_, v)| v)
        } else {
            None
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("rules.py line {line}: {msg}")]
pub struct PyError {
    pub line: usize,
    pub msg: String,
}

struct P<'a> {
    s: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn line(&self) -> usize {
        1 + self.s[..self.i.min(self.s.len())].iter().filter(|&&c| c == b'\n').count()
    }
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, PyError> {
        Err(PyError { line: self.line(), msg: msg.into() })
    }
    fn ws(&mut self) {
        while self.i < self.s.len() {
            match self.s[self.i] {
                b' ' | b'\t' | b'\r' | b'\n' | b'\\' => self.i += 1,
                b'#' => {
                    while self.i < self.s.len() && self.s[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn value(&mut self, depth: usize) -> Result<Py, PyError> {
        if depth > 32 {
            return self.err("nesting too deep");
        }
        match self.peek() {
            Some(b'{') => self.seq(b'}', depth, true),
            Some(b'[') => self.seq(b']', depth, false),
            Some(b'(') => self.seq(b')', depth, false),
            Some(q @ (b'\'' | b'"')) => self.string(q),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.int(),
            Some(c) if c.is_ascii_alphabetic() => {
                let start = self.i;
                while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_') {
                    self.i += 1;
                }
                match &self.s[start..self.i] {
                    b"True" => Ok(Py::Bool(true)),
                    b"False" => Ok(Py::Bool(false)),
                    b"None" => Ok(Py::None),
                    other => self.err(format!("only literals are allowed, found {:?}", String::from_utf8_lossy(other))),
                }
            }
            Some(c) => self.err(format!("unexpected {:?}", c as char)),
            None => self.err("unexpected end of file"),
        }
    }
    fn seq(&mut self, close: u8, depth: usize, dict: bool) -> Result<Py, PyError> {
        self.i += 1;
        let mut items = Vec::new();
        let mut kv = Vec::new();
        loop {
            if self.peek() == Some(close) {
                self.i += 1;
                break;
            }
            let v = self.value(depth + 1)?;
            if dict {
                if self.peek() != Some(b':') {
                    return self.err("expected ':' in dict");
                }
                self.i += 1;
                let val = self.value(depth + 1)?;
                kv.push((v, val));
            } else {
                items.push(v);
            }
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(c) if c == close => {}
                _ => return self.err(format!("expected ',' or '{}'", close as char)),
            }
        }
        Ok(if dict { Py::Dict(kv) } else { Py::List(items) })
    }
    fn string(&mut self, q: u8) -> Result<Py, PyError> {
        self.i += 1;
        let mut out = Vec::new();
        while self.i < self.s.len() {
            let c = self.s[self.i];
            self.i += 1;
            if c == q {
                return Ok(Py::Str(String::from_utf8_lossy(&out).into_owned()));
            }
            if c == b'\\' && self.i < self.s.len() {
                out.push(self.s[self.i]);
                self.i += 1;
            } else if c == b'\n' {
                return self.err("unterminated string");
            } else {
                out.push(c);
            }
        }
        self.err("unterminated string")
    }
    fn int(&mut self) -> Result<Py, PyError> {
        let start = self.i;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'_') {
            self.i += 1;
        }
        let t: String = String::from_utf8_lossy(&self.s[start..self.i]).replace('_', "");
        t.parse().map(Py::Int).or_else(|_| self.err(format!("bad integer {t:?}")))
    }
}

/// Find top-level `NAME = <literal>` assignments for the given names. Other statements are skipped
/// line by line and never evaluated.
pub fn assignments(src: &str, names: &[&str]) -> Result<BTreeMap<String, Py>, PyError> {
    let mut out = BTreeMap::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_doc: Option<&str> = None;
    while i < bytes.len() {
        let end = src[i..].find('\n').map(|n| i + n).unwrap_or(bytes.len());
        let line = &src[i..end];
        let trimmed = line.trim_start();
        if let Some(q) = in_doc {
            if trimmed.contains(q) {
                in_doc = None;
            }
            i = end + 1;
            continue;
        }
        for q in ["'''", "\"\"\""] {
            if trimmed.starts_with(q) && !trimmed[3..].contains(q) {
                in_doc = Some(q);
            }
        }
        if in_doc.is_none() && line.len() == trimmed.len() {
            for &name in names {
                if let Some(rest) = trimmed.strip_prefix(name) {
                    if rest.trim_start().starts_with('=') && !rest.trim_start().starts_with("==") {
                        let eq = i + (line.len() - rest.len()) + rest.find('=').expect("checked") + 1;
                        let mut p = P { s: bytes, i: eq };
                        let v = p.value(0)?;
                        out.insert(name.to_string(), v);
                        let consumed = p.i;
                        i = src[consumed..].find('\n').map(|n| consumed + n + 1).unwrap_or(bytes.len());
                        continue;
                    }
                }
            }
        }
        i = end + 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_literals_and_skips_code() {
        let src = r#"
'''
BRIDGES = {'fake': 1}  -- inside a docstring, ignored
'''
import os  # not executed
BRIDGES = {
    'WORLD': [
        {'SYSTEM': 'MASTER-1', 'TS': 1, 'TGID': 1, 'ACTIVE': True, 'ON': [2,], 'OFF': [], "X": None},  # c
    ],
}
UNIT = ['ONE', "TWO"]
if __name__ == '__main__':
    print(BRIDGES)
"#;
        let a = assignments(src, &["BRIDGES", "UNIT"]).unwrap();
        let w = a["BRIDGES"].get("WORLD").unwrap();
        let Py::List(rules) = w else { panic!() };
        assert_eq!(rules[0].get("SYSTEM").unwrap().as_str(), Some("MASTER-1"));
        assert_eq!(rules[0].get("ON"), Some(&Py::List(vec![Py::Int(2)])));
        assert_eq!(rules[0].get("X"), Some(&Py::None));
        assert_eq!(a["UNIT"], Py::List(vec![Py::Str("ONE".into()), Py::Str("TWO".into())]));
    }

    #[test]
    fn refuses_expressions() {
        let e = assignments("BRIDGES = {'A': os.system('rm -rf /')}\n", &["BRIDGES"]).unwrap_err();
        assert!(e.msg.contains("only literals"));
        assert!(assignments("BRIDGES = [1, 2\n", &["BRIDGES"]).is_err());
        let deep = format!("BRIDGES = {}{}\n", "[".repeat(100), "]".repeat(100));
        assert!(assignments(&deep, &["BRIDGES"]).is_err());
    }
}
