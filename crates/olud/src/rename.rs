//! Renaming a system: its own name, and every bridge member and talkgroup rule that names it.

/// Tables whose `members` name systems ("SYSTEM" or "SYSTEM:..."; "bridge:..." names a
/// talkgroup bridge).
const MEMBER_TABLES: [&str; 8] = ["m17_bridge", "ysf_bridge", "dstar_bridge", "nxdn_bridge", "p25_bridge", "analog_bridge", "usrp_bridge", "cross_bridge"];

/// A system name: letters, digits, - and _, at most 64.
pub fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n != "bridge" && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn name_of(t: &toml_edit::Table) -> Option<&str> {
    t.get("name").and_then(|v| v.as_str())
}

/// Puts `text` in place of a string value, keeping its spacing and comments.
fn set_str(v: &mut toml_edit::Value, text: &str) {
    let decor = v.decor().clone();
    *v = toml_edit::Value::from(text);
    *v.decor_mut() = decor;
}

/// Rename system `old` to `new` in `doc`: the system, bridge members and talkgroup rules.
/// Returns what was changed besides the system itself. On an error `doc` is unchanged.
pub fn rename_system(doc: &mut toml_edit::DocumentMut, old: &str, new: &str) -> Result<Vec<String>, String> {
    if !name_ok(new) {
        return Err("a name of letters, digits, - and _ (at most 64)".into());
    }
    let systems = doc.get_mut("system").and_then(|s| s.as_array_of_tables_mut()).ok_or_else(|| format!("no system called {old}"))?;
    if new != old && systems.iter().any(|t| name_of(t) == Some(new)) {
        return Err(format!("there is already a system called {new}"));
    }
    let t = systems.iter_mut().find(|t| name_of(t) == Some(old)).ok_or_else(|| format!("no system called {old}"))?;
    if let Some(v) = t.get_mut("name").and_then(|i| i.as_value_mut()) {
        set_str(v, new);
    }
    let mut marks = crate::api::mcp::read_marks(doc);
    if marks.remove(&format!("system/{old}")) {
        marks.insert(format!("system/{new}"));
        crate::api::mcp::write_marks(doc, &marks);
    }
    let mut changed = vec![];
    if let Some(bridges) = doc.get_mut("bridge").and_then(|b| b.as_array_of_tables_mut()) {
        for b in bridges.iter_mut() {
            let bname = name_of(b).unwrap_or("").to_string();
            if let Some(rules) = b.get_mut("rule").and_then(|r| r.as_array_of_tables_mut()) {
                for r in rules.iter_mut() {
                    if let Some(v) = r.get_mut("system").and_then(|i| i.as_value_mut()).filter(|v| v.as_str() == Some(old)) {
                        set_str(v, new);
                        changed.push(format!("talkgroup {bname}"));
                    }
                }
            }
        }
    }
    for kind in MEMBER_TABLES {
        let Some(list) = doc.get_mut(kind).and_then(|b| b.as_array_of_tables_mut()) else { continue };
        for b in list.iter_mut() {
            let bname = name_of(b).unwrap_or("").to_string();
            let Some(members) = b.get_mut("members").and_then(|m| m.as_array_mut()) else { continue };
            for v in members.iter_mut() {
                let Some(m) = v.as_str() else { continue };
                let renamed = if m == old {
                    Some(new.to_string())
                } else {
                    m.strip_prefix(old).and_then(|rest| rest.strip_prefix(':')).map(|rest| format!("{new}:{rest}"))
                };
                if let Some(r) = renamed {
                    set_str(v, &r);
                    changed.push(format!("{} {bname}", kind.replace('_', " ")));
                }
            }
        }
    }
    let dprs_sources = doc.get_mut("global")
        .and_then(|g| g.as_table_like_mut())
        .and_then(|g| g.get_mut("dprs"))
        .and_then(|dprs| dprs.as_table_like_mut())
        .and_then(|dprs| dprs.get_mut("source"));
    if let Some(sources) = dprs_sources {
        let mut rename = |value: Option<&mut toml_edit::Value>| {
            if let Some(value) = value.filter(|v| v.as_str() == Some(old)) {
                set_str(value, new);
                changed.push("D-PRS source".into());
            }
        };
        if let Some(rows) = sources.as_array_of_tables_mut() {
            for row in rows.iter_mut() {
                rename(row.get_mut("system").and_then(|item| item.as_value_mut()));
            }
        } else if let Some(rows) = sources.as_array_mut() {
            for row in rows.iter_mut().filter_map(|row| row.as_inline_table_mut()) {
                rename(row.get_mut("system"));
            }
        }
    }
    changed.dedup();
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"version = 1

[[global.dprs.source]]
system = "XLX020-D" # D-PRS ingress

# the D-STAR link
[[system]]
name = "XLX020-D"   # keep this comment
mode = "dstar-client"

[[system]]
name = "XLX020-DX"
mode = "dstar-client"

[[system]]
name = "HUB"
mode = "iax2"

[[bridge]]
name = "CLUBNET"
[[bridge.rule]]
system = "XLX020-D"
ts = 1
[[bridge.rule]]
system = "XLX020-DX"
ts = 2

[[dstar_bridge]]
name = "S"
members = ["DSTAR-DEXTRA:S", "XLX020-D:S", "XLX020-DX:S"]

[[analog_bridge]]
name = "A"
members = ["HUB"]

[[cross_bridge]]
name = "X"
members = ["bridge:XLX020-D:31340", "XLX020-D:D", "HUB:41001"]
"#;

    fn renamed(old: &str, new: &str) -> String {
        let mut d: toml_edit::DocumentMut = DOC.parse().unwrap();
        rename_system(&mut d, old, new).unwrap();
        d.to_string()
    }

    #[test]
    fn renames_the_system_and_every_reference() {
        let s = renamed("XLX020-D", "XRF020-D");
        assert!(s.contains("name = \"XRF020-D\"   # keep this comment"), "{s}");
        assert!(s.contains("system = \"XRF020-D\"") && s.contains("system = \"XLX020-DX\""), "{s}");
        assert!(s.contains(r#"members = ["DSTAR-DEXTRA:S", "XRF020-D:S", "XLX020-DX:S"]"#), "{s}");
        assert!(s.contains("system = \"XRF020-D\" # D-PRS ingress"), "{s}");
        // "bridge:NAME" names a talkgroup bridge, not a system.
        assert!(s.contains(r#"members = ["bridge:XLX020-D:31340", "XRF020-D:D", "HUB:41001"]"#), "{s}");
        assert!(s.contains("name = \"XLX020-DX\""));
    }

    #[test]
    fn renames_whole_members() {
        let s = renamed("HUB", "DSTAR-HUB");
        assert!(s.contains(r#"members = ["DSTAR-HUB"]"#) && s.contains(r#""DSTAR-HUB:41001""#), "{s}");
    }

    #[test]
    fn refuses_bad_names() {
        let mut d: toml_edit::DocumentMut = DOC.parse().unwrap();
        assert!(rename_system(&mut d, "HUB", "XLX020-DX").unwrap_err().contains("already"));
        assert!(rename_system(&mut d, "NOPE", "X").unwrap_err().contains("no system"));
        for bad in ["", "has space", "a:b", "bridge", &"x".repeat(65)] {
            assert!(rename_system(&mut d, "HUB", bad).is_err(), "{bad}");
        }
        assert_eq!(d.to_string(), DOC, "refused renames change nothing");
    }
}
