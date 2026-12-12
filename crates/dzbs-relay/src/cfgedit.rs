//! `dzbs-relay set <key=value>… [--write]` and `dzbs-relay set --undo [--write]`: settings panel.
//!
//! Only whitelisted keys (see `spec`), each with a strict value format, are edited in place:
//! the value of the `key = …` line changes, its comment and the rest of the file stay. A
//! missing `[game]`, `[travel]` or `[missile]` table is appended. The new config must load and
//! pass validation BEFORE any write; the replaced version is kept as `config.prev.toml`, and
//! `--undo` swaps it back (validated too).

use crate::hostedit::{header, prev_path, replace_file};
use dzbs_core::config::Config;
use dzbs_core::MapId;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Int(u32, u32),
    Float(f64, f64),
    Bool,
    Name,
    Geo,
}

/// Editable key → (table, field, value format). Anything else is refused.
fn spec(key: &str) -> Option<(String, String, Kind)> {
    let (table, field) = key.rsplit_once('.')?;
    let kind = match (table, field) {
        ("game", "combat_window_secs" | "cooldown_secs" | "lock_notice_secs" | "relay_alive_secs" | "refuse_timeout_secs") => Kind::Int(0, 86_400),
        ("game", "retry_secs" | "retry_max") => Kind::Int(1, 10_000),
        ("game", "action_radius_m") => Kind::Float(0.5, 10.0),
        ("travel", "base_secs" | "max_secs" | "login_min_secs") => Kind::Int(0, 86_400),
        ("travel", "secs_per_1000km") => Kind::Float(0.0, 86_400.0),
        ("missile", "enabled") => Kind::Bool,
        ("missile", "countdown_secs" | "reload_secs") => Kind::Int(0, 86_400),
        (t, "name" | "port" | "geo") if t.starts_with("maps.") => {
            MapId::new(&t["maps.".len()..]).ok()?;
            match field {
                "name" => Kind::Name,
                "port" => Kind::Int(1, 65_535),
                _ => Kind::Geo,
            }
        }
        _ => return None,
    };
    Some((table.to_owned(), field.to_owned(), kind))
}

/// The TOML literal for `value`, or why it is refused. Never anything that could close the line.
fn literal(kind: Kind, value: &str) -> Result<String, String> {
    let v = value.trim();
    match kind {
        Kind::Int(lo, hi) => match v.parse::<u32>() {
            Ok(n) if (lo..=hi).contains(&n) => Ok(n.to_string()),
            _ => Err(format!("whole number within [{lo}, {hi}] expected")),
        },
        Kind::Float(lo, hi) => match v.parse::<f64>() {
            Ok(f) if f.is_finite() && (lo..=hi).contains(&f) => Ok(if v.contains('.') { v.to_owned() } else { format!("{v}.0") }),
            _ => Err(format!("number within [{lo}, {hi}] expected")),
        },
        Kind::Bool => match v {
            "true" | "false" => Ok(v.to_owned()),
            _ => Err("true or false expected".into()),
        },
        Kind::Name => {
            let ok = !v.is_empty()
                && v.chars().count() <= 48
                && v.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\'' | '(' | ')' | '&' | ','));
            if ok {
                Ok(format!("\"{v}\""))
            } else {
                Err("name: 1–48 letters, digits, spaces and - _ . ' ( ) & , only".into())
            }
        }
        Kind::Geo => {
            let parts: Vec<&str> = v.trim_matches(['[', ']']).split(',').map(str::trim).collect();
            let nums: Vec<f64> = parts.iter().filter_map(|p| p.parse::<f64>().ok()).filter(|f| f.is_finite()).collect();
            match nums[..] {
                [lat, lon] if parts.len() == 2 && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) => Ok(format!("[{lat:?}, {lon:?}]")),
                _ => Err("geo: \"latitude, longitude\" expected (−90…90, −180…180)".into()),
            }
        }
    }
}

/// Splits the text after `=` into (value, rest): rest = spaces and comment kept as they are.
fn split_value(after: &str) -> (&str, &str) {
    let b = after.as_bytes();
    let end = match b.first() {
        Some(b'"') => after[1..].find('"').map_or(after.len(), |i| i + 2),
        Some(b'[') => after.find(']').map_or(after.len(), |i| i + 1),
        _ => after.find('#').map_or(after.len(), |i| after[..i].trim_end().len()),
    };
    (&after[..end], &after[end..])
}

/// Sets `field = lit` in table `table` of `text`. Returns the new text and a diff line.
fn set_in(text: &str, table: &str, field: &str, lit: &str) -> anyhow::Result<(String, String)> {
    let wanted = match table.split_once('.') {
        Some((a, b)) => vec![table.to_owned(), format!("{a}.\"{b}\"")],
        None => vec![table.to_owned()],
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let Some(start) = lines.iter().position(|l| header(l).is_some_and(|(arr, k)| !arr && wanted.contains(&k))) else {
        anyhow::ensure!(!table.starts_with("maps."), "table [{table}] not found (inline form not supported)");
        let sep = if text.ends_with('\n') || text.is_empty() { "" } else { eol };
        return Ok((format!("{text}{sep}{eol}[{table}]{eol}{field} = {lit}{eol}"), format!("+ [{table}] {field} = {lit}")));
    };
    let end = lines.iter().skip(start + 1).position(|l| header(l).is_some()).map_or(lines.len(), |p| start + 1 + p);
    let is_key = |l: &str| l.trim_start().strip_prefix(field).is_some_and(|r| r.trim_start().starts_with('='));
    let hits: Vec<usize> = (start + 1..end).filter(|&i| is_key(lines[i])).collect();
    anyhow::ensure!(hits.len() <= 1, "[{table}]: several {field} lines");
    let mut out = String::with_capacity(text.len() + 32);
    let diff = match hits.first() {
        Some(&i) => {
            let raw = lines[i].trim_end_matches(['\r', '\n']);
            let indent = &raw[..raw.len() - raw.trim_start().len()];
            let eq = raw.find('=').ok_or_else(|| anyhow::anyhow!("unreadable {field} line"))?;
            let after = raw[eq + 1..].trim_start();
            let (old, rest) = split_value(after);
            let new = format!("{indent}{field} = {lit}{rest}");
            for (n, l) in lines.iter().enumerate() {
                if n == i {
                    out.push_str(&new);
                    out.push_str(&l[raw.len()..]);
                } else {
                    out.push_str(l);
                }
            }
            format!("[{table}] {field}: {old} → {lit}")
        }
        None => {
            for (n, l) in lines.iter().enumerate() {
                out.push_str(l);
                if n == start {
                    if !l.ends_with('\n') {
                        out.push_str(eol);
                    }
                    out.push_str(&format!("{field} = {lit}{eol}"));
                }
            }
            format!("+ [{table}] {field} = {lit}")
        }
    };
    Ok((out, diff))
}

/// Checks one `key=value` pair (editable key, value format) without touching any file.
pub fn check_pair(p: &str) -> Result<(), String> {
    let (key, value) = p.split_once('=').ok_or_else(|| format!("{p:?}: key=value expected"))?;
    let (_, _, kind) = spec(key.trim()).ok_or_else(|| format!("{key:?}: not editable from the panel"))?;
    literal(kind, value).map(|_| ()).map_err(|e| format!("{key}: {e}"))
}

/// Applies `key=value` pairs to the text: (new text, diff lines). Nothing is written here.
pub fn edit(text: &str, pairs: &[String]) -> anyhow::Result<(String, Vec<String>)> {
    anyhow::ensure!(!pairs.is_empty(), "nothing to set: key=value expected");
    let mut cur = text.to_owned();
    let mut diff = Vec::new();
    for p in pairs {
        let (key, value) = p.split_once('=').ok_or_else(|| anyhow::anyhow!("{p:?}: key=value expected"))?;
        let (table, field, kind) = spec(key.trim()).ok_or_else(|| anyhow::anyhow!("{key:?}: not editable from the panel"))?;
        let lit = literal(kind, value).map_err(|e| anyhow::anyhow!("{key}: {e}"))?;
        let (next, d) = set_in(&cur, &table, &field, &lit)?;
        cur = next;
        diff.push(d);
    }
    Ok((cur, diff))
}

/// The editable values of a config, for the panel (`key` → TOML literal as written).
pub fn values(c: &Config) -> serde_json::Value {
    let g = &c.game;
    let t = &c.travel;
    let m = &c.missile;
    let mut maps = serde_json::Map::new();
    for (id, mc) in &c.maps {
        maps.insert(
            id.to_string(),
            serde_json::json!({
                "name": mc.name, "port": mc.port, "geo": mc.geo,
                "server_dir": mc.server.as_ref().map(|s| s.dir.display().to_string()),
                "server_exe": mc.server.as_ref().and_then(|s| s.command.first().cloned()),
            }),
        );
    }
    serde_json::json!({
        "game": { "combat_window_secs": g.combat_window_secs, "cooldown_secs": g.cooldown_secs, "lock_notice_secs": g.lock_notice_secs,
                  "action_radius_m": g.action_radius_m, "retry_secs": g.retry_secs, "retry_max": g.retry_max,
                  "refuse_timeout_secs": g.refuse_timeout_secs, "relay_alive_secs": g.relay_alive_secs },
        "travel": { "base_secs": t.base_secs, "secs_per_1000km": t.secs_per_1000km, "max_secs": t.max_secs, "login_min_secs": t.login_min_secs },
        "missile": { "enabled": m.enabled, "countdown_secs": m.countdown_secs, "reload_secs": m.reload_secs,
                     "sites": m.sites.iter().map(|st| serde_json::json!({ "map": st.map.as_str(), "name": st.name, "position": st.position, "heading": st.heading })).collect::<Vec<_>>() },
        "maps": maps,
    })
}

/// `set` command: dry run (diff) or validated write keeping the previous version.
pub fn run(config_path: &Path, pairs: &[String], undo: bool, write: bool, now: u64) -> anyhow::Result<Vec<String>> {
    let text = std::fs::read_to_string(config_path).map_err(|e| anyhow::anyhow!("{}: {e}", config_path.display()))?;
    let (new, mut out) = if undo {
        anyhow::ensure!(pairs.is_empty(), "--undo takes no key=value");
        let prev = prev_path(config_path)?;
        let p = std::fs::read_to_string(&prev).map_err(|e| anyhow::anyhow!("no previous version to restore ({}: {e})", prev.display()))?;
        (p, vec![format!("restore {} (the current version becomes the previous one)", prev.display())])
    } else {
        Config::parse(&text).map_err(|e| anyhow::anyhow!("current config invalid, nothing modified: {e}"))?;
        edit(&text, pairs)?
    };
    if new == text {
        return Ok(vec!["no change".into()]);
    }
    Config::parse(&new).map_err(|e| anyhow::anyhow!("refused, config unchanged: {e}"))?;
    if !write {
        out.push("Dry run: rerun with --write to apply.".into());
        return Ok(out);
    }
    let prev = replace_file(config_path, &new, now)?;
    out.push(format!("Written. Previous version: {}", prev.display()));
    out.push("Game settings reach the servers with `game sync --write` (effective at their next start); the relay service keeps its config in memory: restart it for map names and ports.".into());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_node::playersdb::tests::tmpdir;

    const BASE: &str = "# cluster\ngates = []\n\n[maps.m]\nhub = true   # the hub\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/s\"\nprofile_dir = \"/x/p\"\n";

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn whitelist_and_formats() {
        assert!(spec("relay.journal_path").is_none() && spec("hosts.pc.node_command").is_none() && spec("maps.Bad Id.name").is_none());
        assert_eq!(literal(Kind::Int(1, 10), "5"), Ok("5".into()));
        assert!(literal(Kind::Int(1, 10), "5\nx = 1").is_err());
        assert_eq!(literal(Kind::Float(0.5, 10.0), "3"), Ok("3.0".into()));
        assert_eq!(literal(Kind::Geo, "41, 44.5"), Ok("[41.0, 44.5]".into()));
        assert!(literal(Kind::Geo, "91, 0").is_err() && literal(Kind::Geo, "1,2,3").is_err());
        assert!(literal(Kind::Name, "a\"b").is_err() && literal(Kind::Name, "Île (Nord)").is_ok());
        assert!(literal(Kind::Bool, "yes").is_err());
    }

    #[test]
    fn edits_value_keeps_comment_and_appends_table() -> anyhow::Result<()> {
        let text = format!("{BASE}\n[game]\ncooldown_secs = 60   # keep me\n");
        let (new, diff) = edit(&text, &s(&["game.cooldown_secs=90", "missile.enabled=true"]))?;
        assert!(new.contains("cooldown_secs = 90   # keep me\n"), "{new}");
        assert!(new.ends_with("[missile]\nenabled = true\n"), "{new}");
        assert_eq!(diff[0], "[game] cooldown_secs: 60 → 90");
        assert!(Config::parse(&new).is_ok());
        assert!(edit(&text, &s(&["relay.lock_ttl_secs=1"])).is_err());
        Ok(())
    }

    #[test]
    fn dry_run_write_and_undo() -> anyhow::Result<()> {
        let dir = tmpdir("cfgedit");
        let p = dir.join("config.toml");
        std::fs::write(&p, BASE)?;
        let sim = run(&p, &s(&["missile.countdown_secs=30"]), false, false, 1)?;
        assert!(sim.last().is_some_and(|l| l.starts_with("Dry run")));
        assert_eq!(std::fs::read_to_string(&p)?, BASE);
        assert!(run(&p, &s(&["missile.countdown_secs=1"]), false, true, 1).is_err(), "validation refuses 1 s");
        assert_eq!(std::fs::read_to_string(&p)?, BASE);
        run(&p, &s(&["missile.countdown_secs=30"]), false, true, 1)?;
        assert!(std::fs::read_to_string(&p)?.contains("countdown_secs = 30"));
        assert_eq!(std::fs::read_to_string(dir.join("config.prev.toml"))?, BASE);
        run(&p, &[], true, true, 2)?;
        assert_eq!(std::fs::read_to_string(&p)?, BASE, "undo restores");
        assert!(std::fs::read_to_string(dir.join("config.prev.toml"))?.contains("countdown_secs = 30"), "undo is reversible");
        Ok(())
    }
}
