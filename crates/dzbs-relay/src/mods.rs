//! `dzbs-relay mods sync`: mods kept on the Pi, copied to the host, linked into each instance.
//!
//! Pi (`[mods] pi_dir`): `Mods/@X/…`, `Keys/*.bikey`, `Mods.list` (one mod per line, load
//! order, `#` = comment). Dry run by default; `--write` to apply.

use dzbs_core::config::{valid_key_name, valid_mod_name, ModsConfig};
use std::path::Path;
use std::process::Command;

pub const LIST: &str = "Mods.list";

#[derive(Debug, PartialEq)]
pub struct Plan {
    pub mods: Vec<String>,
    pub keys: Vec<String>,
    pub warnings: Vec<String>,
}

/// Reads and validates the Pi's content. Any invalid line or missing mod is an error:
/// a half-understood list is never deployed.
pub fn plan(pi_dir: &Path) -> anyhow::Result<Plan> {
    let list = pi_dir.join(LIST);
    let text = std::fs::read_to_string(&list).map_err(|e| anyhow::anyhow!("{}: {e}", list.display()))?;
    let mut mods: Vec<String> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        anyhow::ensure!(valid_mod_name(l), "{LIST} line {}: '{l}' is not a mod name (@Name)", n + 1);
        anyhow::ensure!(!mods.iter().any(|m| m == l), "{LIST} line {}: {l} duplicated", n + 1);
        anyhow::ensure!(pi_dir.join("Mods").join(l).is_dir(), "{LIST} line {}: Mods/{l} missing from the Pi", n + 1);
        mods.push(l.to_owned());
    }
    let mut warnings = Vec::new();
    let mut names = |dir: &str| -> anyhow::Result<Vec<String>> {
        let d = pi_dir.join(dir);
        let mut v = Vec::new();
        for e in std::fs::read_dir(&d).map_err(|e| anyhow::anyhow!("{}: {e}", d.display()))? {
            let e = e?;
            match e.file_name().to_str() {
                Some(n) => v.push(n.to_owned()),
                None => warnings.push(format!("{dir}/: non-UTF-8 name ignored")),
            }
        }
        v.sort();
        Ok(v)
    };
    let present = names("Mods")?;
    let mut keys = Vec::new();
    for k in names("Keys")? {
        if valid_key_name(&k) {
            keys.push(k);
        } else {
            warnings.push(format!("Keys/{k}: ignored (expected: name.bikey)"));
        }
    }
    for m in present.iter().filter(|m| !mods.contains(m)) {
        warnings.push(format!("Mods/{m}: copied but not loaded (absent from {LIST})"));
    }
    if keys.is_empty() && !mods.is_empty() {
        warnings.push("Keys/ empty: players will be refused if verifySignatures is on".into());
    }
    Ok(Plan { mods, keys, warnings })
}

/// Copies `Mods/` and `Keys/` to the host. `--delete` only acts in these two folders.
pub fn rsync(cfg: &ModsConfig, write: bool) -> anyhow::Result<Vec<String>> {
    let mut cmd = Command::new("rsync");
    cmd.args(["-rlt", "--delete", "--safe-links", "--partial", "--itemize-changes"]);
    if !write {
        cmd.arg("--dry-run");
    }
    if let Some(e) = dzbs_core::config::rsync_ssh_cmd(&cfg.rsync_ssh, &cfg.rsync_dest) {
        cmd.arg("-e").arg(e);
    }
    cmd.arg(cfg.pi_dir.join("Mods")).arg(cfg.pi_dir.join("Keys")).arg(&cfg.rsync_dest);
    let out = cmd.output().map_err(|e| anyhow::anyhow!("rsync: {e} (installed?)"))?;
    anyhow::ensure!(out.status.success(), "rsync failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_node::playersdb::tests::tmpdir;
    use std::fs;

    fn pi(tag: &str, list: &str) -> std::path::PathBuf {
        let d = tmpdir(tag);
        for m in ["Mods/@CF", "Mods/@Trader", "Keys"] {
            fs::create_dir_all(d.join(m)).unwrap();
        }
        fs::write(d.join("Keys/cf.bikey"), b"k").unwrap();
        fs::write(d.join("Keys/lisezmoi.txt"), b"x").unwrap();
        fs::write(d.join(LIST), list).unwrap();
        d
    }

    #[test]
    fn list_read_in_order_with_warnings() {
        let p = plan(&pi("plan-ok", "# ordre de chargement\n@CF\n\n")).unwrap();
        assert_eq!(p.mods, ["@CF"]);
        assert_eq!(p.keys, ["cf.bikey"]);
        assert!(p.warnings.iter().any(|w| w.contains("Mods/@Trader")));
        assert!(p.warnings.iter().any(|w| w.contains("lisezmoi.txt")));
    }

    #[test]
    fn invalid_list_refused() {
        for (tag, l) in [("plan-absent", "@Inconnu\n"), ("plan-double", "@CF\n@CF\n"), ("plan-nom", "../etc\n"), ("plan-sans-arobase", "CF\n")] {
            assert!(plan(&pi(tag, l)).is_err(), "{l:?}");
        }
    }

    #[test]
    fn rsync_local_dry_run_then_copy() {
        let src = pi("rsync-src", "@CF\n");
        fs::write(src.join("Mods/@CF/a.pbo"), b"pbo").unwrap();
        let dest = tmpdir("rsync-dest");
        fs::create_dir_all(dest.join("Mods/@Ancien")).unwrap();
        fs::write(dest.join("autre.txt"), b"garde").unwrap();
        let cfg = ModsConfig { pi_dir: src.clone(), host_dir: dest.clone(), rsync_dest: format!("{}/", dest.display()), rsync_ssh: vec![] };
        assert!(!rsync(&cfg, false).unwrap().is_empty());
        assert!(!dest.join("Mods/@CF").exists(), "dry run: nothing copied");
        rsync(&cfg, true).unwrap();
        assert_eq!(fs::read(dest.join("Mods/@CF/a.pbo")).unwrap(), b"pbo");
        assert!(dest.join("Keys/cf.bikey").exists());
        assert!(!dest.join("Mods/@Ancien").exists(), "removed from the Pi → removed from the host");
        assert_eq!(fs::read(dest.join("autre.txt")).unwrap(), b"garde", "outside Mods/Keys: intact");
    }
}
