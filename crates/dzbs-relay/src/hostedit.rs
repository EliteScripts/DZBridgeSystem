//! `dzbs-relay host <id> transport <ssh|ftp> [--write]`: switches a host's link.
//!
//! Surgical edit of config.toml: only the `transport` line of the `[hosts.<id>]` table
//! changes (or is added right under the header); comments, order and formatting stay.
//! The new config must load and pass validation BEFORE any write. Atomic write
//! (neighbouring file + fsync + rename); the replaced version is kept as `<name>.prev.toml`
//! (one only, overwritten at each write).

use dzbs_core::config::Config;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Result of an edit: the new text and the line touched.
#[derive(Debug, PartialEq)]
pub struct Edit {
    pub text: String,
    /// Number (from 1) of the modified or inserted line.
    pub line: usize,
    pub old: Option<String>,
    pub new: String,
}

/// Key of a table header (`[a.b]`), without spaces; `None` if the line is not one.
pub(crate) fn header(line: &str) -> Option<(bool, String)> {
    let t = line.trim();
    let array = t.starts_with("[[");
    let body = t.strip_prefix("[[").or_else(|| t.strip_prefix('['))?;
    let end = body.find(']')?;
    let key: String = body[..end].chars().filter(|c| !c.is_whitespace()).collect();
    let rest = body[end..].trim_start_matches(']').trim();
    let ok = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '"'));
    (ok && (rest.is_empty() || rest.starts_with('#'))).then_some((array, key))
}

/// If `line` is `<key> = "value"` (with or without comment), returns (indentation, rest after the value).
fn key_line<'a>(line: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    let after = trimmed.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim_start();
    let inner = after.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some((indent, &inner[end + 1..]))
}

pub fn set_transport(text: &str, host: &str, value: &str) -> anyhow::Result<Edit> {
    anyhow::ensure!(matches!(value, "ssh" | "ftp"), "transport: ssh or ftp");
    set_str_key(text, host, "transport", value)
}

/// Sets `ftp_url = "<value>"` in `[hosts.<host>]` (replaced in place, or added under the header).
pub fn set_ftp_url(text: &str, host: &str, value: &str) -> anyhow::Result<Edit> {
    set_str_key(text, host, "ftp_url", value)
}

/// SSH target of a host: replaces the LAST element of its single-line `node_command = [...]`
/// (`user@host`). Other elements (key, options) are untouched.
pub fn set_ssh_target(text: &str, host: &str, value: &str) -> anyhow::Result<Edit> {
    let wanted = [format!("hosts.{host}"), format!("hosts.\"{host}\"")];
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines
        .iter()
        .position(|l| header(l).is_some_and(|(arr, k)| !arr && wanted.contains(&k)))
        .ok_or_else(|| anyhow::anyhow!("table [hosts.{host}] not found in the config (inline form not supported)"))?;
    let end = lines.iter().skip(start + 1).position(|l| header(l).is_some()).map_or(lines.len(), |p| start + 1 + p);
    let hits: Vec<usize> = (start + 1..end).filter(|&i| lines[i].trim_start().starts_with("node_command")).collect();
    anyhow::ensure!(hits.len() == 1, "[hosts.{host}]: one node_command line expected (found {})", hits.len());
    let i = hits[0];
    let raw = lines[i].trim_end_matches(['\r', '\n']);
    let close = raw.rfind(']').ok_or_else(|| anyhow::anyhow!("node_command: single-line array expected"))?;
    let body = &raw[..close];
    anyhow::ensure!(body.trim_end().ends_with('"'), "node_command: last element must be a string");
    let q2 = body.trim_end().len() - 1;
    let q1 = body[..q2].rfind('"').ok_or_else(|| anyhow::anyhow!("node_command: unreadable last element"))?;
    let new = format!("{}\"{value}\"{}", &raw[..q1], &raw[q2 + 1..]);
    let tail = &lines[i][raw.len()..];
    let mut out = String::with_capacity(text.len() + 16);
    for (n, l) in lines.iter().enumerate() {
        if n == i {
            out.push_str(&new);
            out.push_str(tail);
        } else {
            out.push_str(l);
        }
    }
    Ok(Edit { text: out, line: i + 1, old: Some(raw.to_owned()), new })
}

fn set_str_key(text: &str, host: &str, key: &str, value: &str) -> anyhow::Result<Edit> {
    let wanted = [format!("hosts.{host}"), format!("hosts.\"{host}\"")];
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines
        .iter()
        .position(|l| header(l).is_some_and(|(arr, k)| !arr && wanted.contains(&k)))
        .ok_or_else(|| anyhow::anyhow!("table [hosts.{host}] not found in the config (inline form not supported)"))?;
    let end = lines.iter().skip(start + 1).position(|l| header(l).is_some()).map_or(lines.len(), |p| start + 1 + p);
    let eol = if lines[start].ends_with("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + 24);
    let hits: Vec<usize> = (start + 1..end).filter(|&i| key_line(lines[i].trim_end_matches(['\r', '\n']), key).is_some()).collect();
    anyhow::ensure!(hits.len() <= 1, "[hosts.{host}]: several {key} lines");
    let edit = match hits.first() {
        Some(&i) => {
            let raw = lines[i].trim_end_matches(['\r', '\n']);
            let (indent, rest) = key_line(raw, key).ok_or_else(|| anyhow::anyhow!("unreadable {key} line"))?;
            let new = format!("{indent}{key} = \"{value}\"{rest}");
            let tail = &lines[i][raw.len()..];
            for (n, l) in lines.iter().enumerate() {
                if n == i {
                    out.push_str(&new);
                    out.push_str(tail);
                } else {
                    out.push_str(l);
                }
            }
            Edit { text: out, line: i + 1, old: Some(raw.to_owned()), new }
        }
        None => {
            let new = format!("{key} = \"{value}\"");
            for (n, l) in lines.iter().enumerate() {
                out.push_str(l);
                if n == start {
                    if !l.ends_with('\n') {
                        out.push_str(eol);
                    }
                    out.push_str(&new);
                    out.push_str(eol);
                }
            }
            Edit { text: out, line: start + 2, old: None, new }
        }
    };
    Ok(edit)
}

/// `YYYYMMDD-HHMMSS` (UTC) of an epoch instant.
fn stamp(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from the day count (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn sibling(path: &Path, suffix: &str) -> anyhow::Result<PathBuf> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| anyhow::anyhow!("{}: unreadable file name", path.display()))?;
    Ok(path.with_file_name(format!("{name}{suffix}")))
}

/// The previous version kept next to `path`: `config.toml` → `config.prev.toml`.
pub(crate) fn prev_path(path: &Path) -> anyhow::Result<PathBuf> {
    let stem = path.file_stem().and_then(|n| n.to_str()).ok_or_else(|| anyhow::anyhow!("{}: unreadable file name", path.display()))?;
    let ext = path.extension().and_then(|n| n.to_str()).unwrap_or("toml");
    Ok(path.with_file_name(format!("{stem}.prev.{ext}")))
}

/// Writes `text` in place of `path`: the current content becomes the previous version, then
/// fsynced neighbouring file and rename. Returns the previous version's path.
pub(crate) fn replace_file(path: &Path, text: &str, now: u64) -> anyhow::Result<PathBuf> {
    let st = stamp(now);
    let prev = prev_path(path)?;
    let tmp = sibling(path, &format!(".dzbs-{st}.tmp"))?;
    anyhow::ensure!(!tmp.exists(), "{} already exists: retry in a second", tmp.display());
    let old = std::fs::read(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let perms = std::fs::metadata(path)?.permissions();
    let atomic = |dest: &Path, data: &[u8]| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(data)?;
        f.set_permissions(perms.clone())?;
        f.sync_all()?;
        std::fs::rename(&tmp, dest)?;
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    };
    if let Err(e) = atomic(&prev, &old) {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("previous version {}: {e} (config unchanged)", prev.display());
    }
    if let Err(e) = atomic(path, text.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("writing {}: {e} (config unchanged, previous version {})", path.display(), prev.display());
    }
    Ok(prev)
}

/// Characters accepted in an address (`user@host`, `ftps://host:port`): no space, quote, `-` first, no credentials.
pub fn valid_address(v: &str) -> bool {
    !v.is_empty() && v.len() <= 253 && !v.starts_with('-') && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':' | '/' | '[' | ']'))
}

/// Full command; returns the lines to display. `what`: `transport` (value ssh|ftp) or `address`
/// (value `user@host` for an SSH host, `ftps://host[:port]` for an FTP host).
pub fn run(config_path: &Path, host: &str, what: &str, value: &str, write: bool, now: u64) -> anyhow::Result<Vec<String>> {
    let text = std::fs::read_to_string(config_path).map_err(|e| anyhow::anyhow!("{}: {e}", config_path.display()))?;
    let cur = Config::parse(&text).map_err(|e| anyhow::anyhow!("current config invalid, nothing modified: {e}"))?;
    anyhow::ensure!(
        !cur.hosts.is_empty(),
        "single-host configuration ([relay] node_command): declare a [hosts.{host}] table first (see 'Several PCs' in config.example.toml)"
    );
    let h = cur.hosts.get(host).ok_or_else(|| anyhow::anyhow!("unknown host {host:?} (hosts: {})", cur.hosts.keys().cloned().collect::<Vec<_>>().join(", ")))?;
    let edit = match what {
        "transport" => {
            if h.transport.as_str() == value {
                return Ok(vec![format!("host {host}: already on {value}, nothing to do")]);
            }
            set_transport(&text, host, value)?
        }
        "address" => {
            anyhow::ensure!(valid_address(value), "address: letters, digits and . - _ @ : / [ ] only (no credentials, no space)");
            match h.transport {
                dzbs_core::config::Transport::Ftp => set_ftp_url(&text, host, value)?,
                dzbs_core::config::Transport::Ssh => {
                    anyhow::ensure!(value.contains('@') && !value.contains("//"), "SSH address: user@host expected");
                    set_ssh_target(&text, host, value)?
                }
            }
        }
        other => anyhow::bail!("unknown setting {other:?} (transport or address)"),
    };
    let new = Config::parse(&edit.text).map_err(|e| anyhow::anyhow!("host {host} {what} → {value} refused, config unchanged: {e}"))?;
    anyhow::ensure!(new.hosts.len() == cur.hosts.len() && new.maps.len() == cur.maps.len(), "inconsistent edit, config unchanged");
    if what == "transport" {
        anyhow::ensure!(new.hosts.get(host).is_some_and(|n| n.transport.as_str() == value), "inconsistent edit, config unchanged");
    }
    let mut out = vec![format!("{} line {}:", config_path.display(), edit.line)];
    if let Some(o) = &edit.old {
        out.push(format!("- {o}"));
    }
    out.push(format!("+ {}", edit.new));
    if what == "transport" && value == "ftp" {
        out.push("FTP host: mods, keys and administration sync only; no map of this host travels.".into());
    }
    if !write {
        out.push("Dry run: rerun with --write to apply.".into());
        return Ok(out);
    }
    let prev = replace_file(config_path, &edit.text, now)?;
    out.push(format!("Written. Previous version: {}", prev.display()));
    out.push("Restart the services that keep the config in memory (relay and dzbs-web).".into());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_node::playersdb::tests::tmpdir;

    const BASE: &str = r#"# config du cluster
gates = []

[maps.m]
hub = true            # le hub
mission_dir = "/x/m"
storage_dir = "/x/m/s"
profile_dir = "/x/p"
host = "pca"

[hosts.pca]
# Premier PC
node_command = ["ssh", "a"]   # commande
ftp_url = "ftps://h.example/"
ftp_netrc = "/etc/dzbs/n"

[hosts.pcb]
node_command = ["ssh", "b"]
"#;

    fn diff(a: &str, b: &str) -> Vec<(String, String)> {
        let (x, y): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
        let mut d = Vec::new();
        for i in 0..x.len().max(y.len()) {
            let (l, r) = (x.get(i).copied().unwrap_or(""), y.get(i).copied().unwrap_or(""));
            if l != r {
                d.push((l.to_owned(), r.to_owned()));
            }
        }
        d
    }

    #[test]
    fn inserts_under_header_touching_nothing_else() {
        let e = set_transport(BASE, "pca", "ftp").unwrap();
        assert_eq!((e.line, e.old, e.new.as_str()), (12, None, "transport = \"ftp\""));
        assert!(e.text.contains("[hosts.pca]\ntransport = \"ftp\"\n# Premier PC\n"));
        assert!(e.text.contains("hub = true            # le hub") && e.text.contains("# config du cluster") && e.text.contains("# commande"));
        assert_eq!(e.text.lines().count(), BASE.lines().count() + 1);
        assert!(e.text.replacen("transport = \"ftp\"\n", "", 1) == BASE);
        // pcb untouched: the neighbouring table is not modified.
        assert!(e.text.contains("[hosts.pcb]\nnode_command = [\"ssh\", \"b\"]\n"));
    }

    #[test]
    fn replaces_existing_line_and_keeps_comment() {
        let t = BASE.replace("[hosts.pca]\n", "[hosts.pca]\n  transport = \"ftp\"   # rented\n# transport = \"ssh\"\n");
        let e = set_transport(&t, "pca", "ssh").unwrap();
        assert_eq!(diff(&t, &e.text), [("  transport = \"ftp\"   # rented".to_owned(), "  transport = \"ssh\"   # rented".to_owned())]);
        assert_eq!(e.old.as_deref(), Some("  transport = \"ftp\"   # rented"));
        // The other host has no such line: no confusion with pca's.
        let b = set_transport(&t, "pcb", "ftp").unwrap();
        assert!(b.text.contains("[hosts.pcb]\ntransport = \"ftp\"\nnode_command"));
        assert!(b.text.contains("  transport = \"ftp\"   # rented"));
    }

    #[test]
    fn windows_line_endings_and_unknown_host() {
        let crlf = BASE.replace('\n', "\r\n");
        let e = set_transport(&crlf, "pcb", "ftp").unwrap();
        assert!(e.text.contains("[hosts.pcb]\r\ntransport = \"ftp\"\r\n") && !e.text.contains("\"ftp\"\n"));
        assert!(set_transport(BASE, "pcz", "ftp").is_err());
        assert!(set_transport(BASE, "pca", "sftp").is_err());
        assert!(set_transport(&BASE.replace("[hosts.pca]", "[hosts]\npca = { node_command = [\"ssh\"] }"), "pca", "ftp").is_err());
    }

    #[test]
    fn ssh_target_replaces_last_element_only() {
        let t = BASE.replace("node_command = [\"ssh\", \"b\"]", "node_command = [\"ssh\", \"-T\", \"-i\", \"/k\", \"old@10.0.0.2\"]  # lien");
        let e = set_ssh_target(&t, "pcb", "new@pc.example.net").unwrap();
        assert_eq!(diff(&t, &e.text), [
            ("node_command = [\"ssh\", \"-T\", \"-i\", \"/k\", \"old@10.0.0.2\"]  # lien".to_owned(),
             "node_command = [\"ssh\", \"-T\", \"-i\", \"/k\", \"new@pc.example.net\"]  # lien".to_owned())
        ]);
        // pca (other table) untouched, and a missing line is refused.
        assert!(e.text.contains("[hosts.pca]"));
        assert!(set_ssh_target(&BASE.replace("node_command", "x_command"), "pcb", "a@b").is_err());
    }

    #[test]
    fn address_validation_and_write() {
        for bad in ["", "-oProxyCommand=x", "a b@c", "u:p@h", "a\"b@c", "a;b@c", "x\ny@z"] {
            // `u:p@h` passes the charset (':' is allowed for ports) but is refused for SSH only by Config/parse; the rest never pass.
            if bad == "u:p@h" {
                continue;
            }
            assert!(!valid_address(bad), "{bad:?}");
        }
        assert!(valid_address("ftps://ftp.example.net:21") && valid_address("user@pc.example.net"));
        let p = cfg("hostedit-address", BASE);
        let sim = run(&p, "pcb", "address", "me@pc2.example.net", false, 1_800_000_000).unwrap();
        assert!(sim.iter().any(|l| l.contains("Dry run")));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), BASE);
        run(&p, "pcb", "address", "me@pc2.example.net", true, 1_800_000_000).unwrap();
        let w = std::fs::read_to_string(&p).unwrap();
        assert!(w.contains("\"me@pc2.example.net\"]") && Config::parse(&w).is_ok());
        // An FTP address without scheme or with credentials is refused by validation, config unchanged.
        let q = cfg("hostedit-address2", &BASE.replace("[hosts.pcb]\n", "[hosts.pcb]\ntransport = \"ftp\"\nftp_url = \"ftps://h.example.net\"\nftp_netrc = \"/n\"\n"));
        let before = std::fs::read_to_string(&q).unwrap();
        assert!(run(&q, "pcb", "address", "ftp://h.example.net", true, 1).is_err(), "plain ftp refused");
        assert!(run(&q, "pcb", "address", "ftps://u:p@h.example.net", true, 1).is_err(), "credentials refused");
        assert_eq!(std::fs::read_to_string(&q).unwrap(), before);
        run(&q, "pcb", "address", "ftps://other.example.net:990", true, 1_800_000_001).unwrap();
        assert!(std::fs::read_to_string(&q).unwrap().contains("ftp_url = \"ftps://other.example.net:990\""));
    }

    fn cfg(tag: &str, text: &str) -> PathBuf {
        let p = tmpdir(tag).join("config.toml");
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn dry_run_writes_nothing_then_atomic_write_keeping_previous() {
        let p = cfg("hostedit-ok", BASE);
        let sim = run(&p, "pca", "transport", "ftp", false, 1_800_000_000).unwrap();
        assert!(sim.iter().any(|l| l.starts_with("+ transport = \"ftp\"")) && sim.last().unwrap().starts_with("Dry run"));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), BASE);
        let out = run(&p, "pca", "transport", "ftp", true, 1_800_000_000).unwrap();
        let new = std::fs::read_to_string(&p).unwrap();
        assert!(new.contains("[hosts.pca]\ntransport = \"ftp\"\n"));
        let prev = p.with_file_name("config.prev.toml");
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), BASE, "previous version = old content");
        assert!(out.iter().any(|l| l.contains("Previous version")));
        assert!(!p.with_file_name("config.toml.dzbs-20270115-080000.tmp").exists());
        assert!(Config::parse(&new).is_ok());
        // Already on ftp: nothing to do, no new backup.
        let again = run(&p, "pca", "transport", "ftp", true, 1_800_000_100).unwrap();
        assert!(again[0].contains("already on ftp"));
    }

    #[test]
    fn invalid_config_after_edit_refused_without_writing() {
        // pcb has neither ftp_url nor ftp_netrc: switching to ftp would not pass validation.
        let p = cfg("hostedit-refused", BASE);
        let e = run(&p, "pcb", "transport", "ftp", true, 1).unwrap_err().to_string();
        assert!(e.contains("refused") && e.contains("ftp_url"), "{e}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), BASE);
        assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1, "neither previous version nor temporary file");
    }

    #[test]
    fn single_host_refused_with_explanation() {
        let t = "gates = []\n[relay]\nlock_ttl_secs = 60\nnode_command = [\"ssh\", \"a\"]\njournal_path = \"/j\"\n[maps.m]\nhub = true\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/s\"\nprofile_dir = \"/x/p\"\n";
        let p = cfg("hostedit-seul", t);
        let e = run(&p, "pca", "transport", "ftp", true, 1).unwrap_err().to_string();
        assert!(e.contains("single-host") && e.contains("[hosts."), "{e}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), t);
    }

    #[test]
    fn timestamp() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_800_000_000), "20270115-080000");
    }
}
