//! Renaming a system (its own name, and every bridge member and talkgroup rule that names it) or
//! a bridge (its own name, and the cross bridge that joins it).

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

/// A bridge name as typed, trimmed: up to 64 characters, spaces allowed. A colon would read as
/// the end of the name in a "bridge:NAME:TG" member.
fn bridge_name(n: &str) -> Result<&str, String> {
    let n = n.trim();
    if n.is_empty() || n.chars().count() > 64 || n.chars().any(|c| c == ':' || c.is_control()) {
        return Err("a bridge needs a name of 1 to 64 characters, without a colon".into());
    }
    Ok(n)
}

/// Rename the `kind` (bridge, cross_bridge, ...) called `old` to `new` in `doc`, with its MCP
/// mark. For a talkgroup bridge, the cross bridge joined to it follows, and so does that one's
/// own name where it was made from the talkgroup's. Returns the new name as stored. On an error
/// `doc` is unchanged.
pub fn rename_bridge(doc: &mut toml_edit::DocumentMut, kind: &str, old: &str, new: &str) -> Result<String, String> {
    let what = if kind == "bridge" { "talkgroup bridge".to_string() } else { kind.replace('_', " ") };
    let missing = || format!("no {what} called {old}");
    let list = doc.get_mut(kind).and_then(|b| b.as_array_of_tables_mut()).ok_or_else(missing)?;
    if !list.iter().any(|t| name_of(t) == Some(old)) {
        return Err(missing());
    }
    if new == old {
        return Ok(old.to_string());
    }
    let new = bridge_name(new)?;
    if new != old && list.iter().any(|t| name_of(t) == Some(new)) {
        return Err(format!("there is already a {what} called {new}"));
    }
    if let Some(v) = list.iter_mut().find(|t| name_of(t) == Some(old)).and_then(|t| t.get_mut("name")).and_then(|i| i.as_value_mut()) {
        set_str(v, new);
    }
    let mut marks = crate::api::mcp::read_marks(doc);
    if marks.remove(&format!("{kind}/{old}")) {
        marks.insert(format!("{kind}/{new}"));
        crate::api::mcp::write_marks(doc, &marks);
    }
    if kind != "bridge" {
        return Ok(new.to_string());
    }
    let (auto, auto_new) = (crate::talkgroups::cross_name(old), crate::talkgroups::cross_name(new));
    let mut follows = false;
    if let Some(list) = doc.get_mut("cross_bridge").and_then(|b| b.as_array_of_tables_mut()) {
        for x in list.iter_mut() {
            let named = name_of(x) == Some(&auto);
            for v in x.get_mut("members").and_then(|m| m.as_array_mut()).into_iter().flat_map(|m| m.iter_mut()) {
                if let Some((_, tg)) = v.as_str().and_then(olu_config::split_conference_member).filter(|(n, _)| n == old) {
                    set_str(v, &format!("bridge:{new}:{tg}"));
                    follows |= named;
                }
            }
        }
        follows &= !list.iter().any(|t| name_of(t) == Some(&auto_new));
    }
    if follows {
        rename_bridge(doc, "cross_bridge", &auto, &auto_new)?;
    }
    Ok(new.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BRIDGES: &str = r#"version = 1

[mcp]
editable = ["bridge/Club net", "cross_bridge/W0ABC Link", "cross_bridge/Other"]

[[bridge]]
name = "Club net" # weekly
[[bridge.rule]]
system = "M1"
ts = 1

[[bridge]]
name = "Club"

[[cross_bridge]]
name = "Club-net-XC"
members = ["bridge:Club net:3100", "XRF:E"] # all modes

[[cross_bridge]]
name = "W0ABC Link"
members = ["bridge:Club:3101", "XRF:D"]
"#;

    #[test]
    fn a_talkgroup_takes_its_cross_bridge_and_mark_along() {
        let mut d: toml_edit::DocumentMut = BRIDGES.parse().unwrap();
        assert_eq!(rename_bridge(&mut d, "bridge", "Club net", " Sunday net ").unwrap(), "Sunday net");
        let t = d.to_string();
        assert!(t.contains("name = \"Sunday net\" # weekly"), "{t}");
        assert!(t.contains("name = \"Sunday-net-XC\""), "{t}");
        assert!(t.contains("[\"bridge:Sunday net:3100\", \"XRF:E\"] # all modes"), "{t}");
        assert!(t.contains("\"bridge:Club:3101\""), "another talkgroup is left alone: {t}");
        let marks = crate::api::mcp::read_marks(&d);
        assert!(marks.contains("bridge/Sunday net") && !marks.contains("bridge/Club net"), "{marks:?}");
        // A cross bridge with a name of its own keeps it.
        rename_bridge(&mut d, "bridge", "Club", "Friends").unwrap();
        let t = d.to_string();
        assert!(t.contains("name = \"W0ABC Link\"\nmembers = [\"bridge:Friends:3101\""), "{t}");
    }

    #[test]
    fn a_cross_bridge_is_renamed_alone() {
        let mut d: toml_edit::DocumentMut = BRIDGES.parse().unwrap();
        rename_bridge(&mut d, "cross_bridge", "W0ABC Link", "New Link").unwrap();
        let want = BRIDGES.replace("name = \"W0ABC Link\"", "name = \"New Link\"");
        let marks = crate::api::mcp::read_marks(&d);
        assert!(marks.contains("cross_bridge/New Link") && !marks.contains("cross_bridge/W0ABC Link"), "{marks:?}");
        let rest = |t: &str| t[t.find("[[bridge]]").unwrap()..].to_string();
        assert_eq!(rest(&d.to_string()), rest(&want));
    }

    #[test]
    fn bad_bridge_names_change_nothing() {
        let mut d: toml_edit::DocumentMut = BRIDGES.parse().unwrap();
        for bad in ["", "  ", "a:b", "a\nb", &"x".repeat(65), "Club"] {
            assert!(rename_bridge(&mut d, "bridge", "Club net", bad).is_err(), "{bad:?}");
        }
        assert!(rename_bridge(&mut d, "bridge", "nope", "x").unwrap_err().contains("no talkgroup bridge"));
        assert!(rename_bridge(&mut d, "m17_bridge", "nope", "x").is_err());
        assert_eq!(rename_bridge(&mut d, "bridge", "Club", "Club").unwrap(), "Club");
        assert_eq!(d.to_string(), BRIDGES);
    }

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
