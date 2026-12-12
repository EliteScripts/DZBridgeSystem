//! Server name: `hostname = "…";` line of serverDZ.cfg, identical on all maps.
//!
//! Only the quoted value of the single `hostname` line changes; the rest of the file
//! (passwords included) is kept byte for byte and never displayed.
//! A symbolic link is resolved to the real file. Write: backup, then atomic replacement.

use crate::fsops::{self, FsError, RelPath};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ServerCfgError {
    #[error("serverDZ.cfg: {0}")]
    Format(String),
    #[error("serverDZ.cfg not found: {0}")]
    Missing(String),
    #[error(transparent)]
    Fs(#[from] FsError),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Changed { from: String, written: bool, backup: Option<String> },
}

/// Replaces the value of the single `hostname` line. Returns (text, old value).
pub fn render(cfg: &str, name: &str) -> Result<(String, String), ServerCfgError> {
    let mut hits = Vec::new();
    let mut start = 0;
    for line in cfg.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("hostname") && t["hostname".len()..].trim_start().starts_with('=') {
            hits.push((start, line));
        }
        start += line.len();
    }
    let [(at, line)] = hits.as_slice() else {
        return Err(ServerCfgError::Format(format!("{} hostname line(s), exactly 1 required", hits.len())));
    };
    let bad = || ServerCfgError::Format("hostname line without a quoted value".into());
    let q0 = line.find('"').ok_or_else(bad)? + 1;
    let len = line[q0..].find('"').ok_or_else(bad)?;
    let old = line[q0..q0 + len].to_owned();
    let pos = at + q0;
    Ok((format!("{}{name}{}", &cfg[..pos], &cfg[pos + len..]), old))
}

pub fn apply(path: &Path, name: &str, write: bool, stamp: u64) -> Result<Outcome, ServerCfgError> {
    let real = std::fs::canonicalize(path).map_err(|e| ServerCfgError::Missing(format!("{} ({e})", path.display())))?;
    let (Some(dir), Some(file)) = (real.parent(), real.file_name().and_then(|f| f.to_str())) else {
        return Err(ServerCfgError::Missing(real.display().to_string()));
    };
    let rel = RelPath::new(file)?;
    let bytes = fsops::read_opt(dir, &rel)?.ok_or_else(|| ServerCfgError::Missing(real.display().to_string()))?;
    let text = String::from_utf8(bytes).map_err(|_| ServerCfgError::Format("not UTF-8".into()))?;
    let (out, from) = render(&text, name)?;
    if out == text {
        return Ok(Outcome::Unchanged);
    }
    if !write {
        return Ok(Outcome::Changed { from, written: false, backup: None });
    }
    let b = format!("{file}.dzbs-{stamp}.bak");
    fsops::write_new(dir, &RelPath::new(&b)?, text.as_bytes())?;
    fsops::write_replace(dir, &rel, out.as_bytes())?;
    Ok(Outcome::Changed { from, written: true, backup: Some(b) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    const CFG: &str = "hostname = \"DZBridge - Chernarus\";  // Server name\r\npassword = \"secret\";\r\nhostnameX = 1;\r\n";

    #[test]
    fn only_the_hostname_value_changes() {
        let (out, old) = render(CFG, "DZBridge").unwrap();
        assert_eq!(old, "DZBridge - Chernarus");
        assert_eq!(out, CFG.replace("DZBridge - Chernarus", "DZBridge"));
        assert!(render("password = \"x\";\n", "a").is_err());
        assert!(render(&format!("{CFG}{CFG}"), "a").is_err());
        assert!(render("hostname = DZ;\n", "a").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn link_resolved_backed_up_and_idempotent() {
        let d = tmpdir("servercfg");
        std::fs::create_dir_all(d.join("vrai")).unwrap();
        std::fs::write(d.join("vrai/serverDZ.cfg"), CFG).unwrap();
        std::os::unix::fs::symlink(d.join("vrai/serverDZ.cfg"), d.join("lien.cfg")).unwrap();
        let Outcome::Changed { backup: Some(b), .. } = apply(&d.join("lien.cfg"), "DZBridge", true, 1).unwrap() else { panic!("not written") };
        assert!(std::fs::symlink_metadata(d.join("lien.cfg")).unwrap().file_type().is_symlink(), "the link stays a link");
        assert_eq!(std::fs::read_to_string(d.join("vrai").join(b)).unwrap(), CFG);
        assert!(std::fs::read_to_string(d.join("vrai/serverDZ.cfg")).unwrap().starts_with("hostname = \"DZBridge\";"));
        assert_eq!(apply(&d.join("lien.cfg"), "DZBridge", true, 2).unwrap(), Outcome::Unchanged);
    }
}
