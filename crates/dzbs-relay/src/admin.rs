//! `dzbs-relay config sync`: server configuration kept on the Pi, pushed to each host.
//!
//! The Pi (`[admin] pi_dir`) mirrors the host's administration root (`host_dir`):
//! one subfolder per map (`Chernarus/serverDZ.cfg`, `Chernarus/mpmissions/…`). Before copying,
//! the Pi itself applies what `generate` sets on the host (hostname, TimeLogin): otherwise
//! every synchronisation would undo them.
//!
//! `players.db`: NEVER copied. The Pi refuses a tree containing `storage_*` or `players.db*`,
//! and rsync excludes these paths (which also protects them from `--delete` on the host).

use dzbs_core::config::{AdminConfig, Config};
use dzbs_core::MapId;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Excluded from every copy (and therefore protected from `--delete` on the host).
const EXCLUDES: [&str; 3] = ["storage_*/", "players.db*", "*.dzbs-*.bak"];

/// An administration subfolder to push to a host.
#[derive(Debug, PartialEq)]
pub struct Unit {
    pub host: String,
    pub dir: String,
    pub maps: Vec<MapId>,
}

/// First-level subfolder of `path` under `root`, or None if `path` is not in it.
fn top_dir(root: &Path, path: &Path) -> Option<String> {
    match path.strip_prefix(root).ok()?.components().next()? {
        Component::Normal(n) => n.to_str().map(str::to_owned),
        _ => None,
    }
}

/// Units to push, per host. A map outside `host_dir` is not managed (warning).
pub fn plan(config: &Config) -> anyhow::Result<(Vec<Unit>, Vec<String>)> {
    anyhow::ensure!(config.admin.is_some(), "nothing to sync: no [admin] section in the config (administration is kept on the Pi in /srv/dzbs/Admin)");
    let mut units: Vec<Unit> = Vec::new();
    let mut warnings = Vec::new();
    for (id, map) in &config.maps {
        let host = config.host_of(id);
        let a = config.admin_for(&host).ok_or_else(|| anyhow::anyhow!("[admin] absente"))?;
        let Some(dir) = top_dir(&a.host_dir, &map.mission_dir) else {
            warnings.push(format!("{id}: mission outside {}: not managed by the Pi", a.host_dir.display()));
            continue;
        };
        anyhow::ensure!(!dir.starts_with('.') && !dir.starts_with('-'), "{id}: invalid folder {dir:?}");
        if let Some(cfg) = &map.server_cfg {
            if top_dir(&a.host_dir, cfg).as_deref() != Some(dir.as_str()) {
                warnings.push(format!("{id}: server_cfg outside {dir}/: not synchronised"));
            }
        }
        let src = a.pi_dir.join(&dir);
        anyhow::ensure!(src.is_dir(), "{id}: {} missing on the Pi (import the host folder first)", src.display());
        check_no_storage(&src)?;
        match units.iter_mut().find(|u| u.host == host && u.dir == dir) {
            Some(u) => u.maps.push(id.clone()),
            None => units.push(Unit { host, dir, maps: vec![id.clone()] }),
        }
    }
    Ok((units, warnings))
}

/// Refuses any Pi tree containing player data.
pub fn check_no_storage(dir: &Path) -> anyhow::Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| anyhow::anyhow!("{}: {e}", d.display()))? {
            let e = e?;
            let name = e.file_name();
            let n = name.to_string_lossy();
            anyhow::ensure!(
                !n.starts_with("storage_") && !n.starts_with("players.db"),
                "{}: player data on the Pi, copy refused (players.db stays on the host)",
                e.path().display()
            );
            if e.file_type()?.is_dir() {
                stack.push(e.path());
            }
        }
    }
    Ok(())
}

/// Pi path matching a host path.
fn on_pi(a: &AdminConfig, host_path: &Path) -> Option<PathBuf> {
    host_path.strip_prefix(&a.host_dir).ok().map(|r| a.pi_dir.join(r))
}

/// A file modified by `prepare` must be a real file INSIDE `pi_dir/<dir>`: neither a link,
/// nor a path leaving the mirror through a linked folder (otherwise the write would land elsewhere).
fn confined(a: &AdminConfig, file: &Path) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(file).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
    anyhow::ensure!(meta.file_type().is_file(), "{}: not a regular file (link refused)", file.display());
    let dir = top_dir(&a.pi_dir, file).ok_or_else(|| anyhow::anyhow!("{}: outside the Pi", file.display()))?;
    let root = a.pi_dir.join(dir).canonicalize()?;
    let real = file.canonicalize()?;
    anyhow::ensure!(real.starts_with(&root), "{}: leaves {} through a link, refused", file.display(), root.display());
    Ok(())
}

/// Applies on the Pi's copy the settings derived from the config (hostname, TimeLogin).
pub fn prepare(config: &Config, write: bool, stamp: u64) -> anyhow::Result<Vec<String>> {
    use dzbs_node::{globals, servercfg};
    let mut out = Vec::new();
    for (id, map) in &config.maps {
        let Some(a) = config.admin_for(&config.host_of(id)) else { continue };
        let Some(mission) = on_pi(&a, &map.mission_dir) else { continue };
        confined(&a, &mission.join("db").join("globals.xml"))?;
        let mut pm = map.clone();
        pm.mission_dir = mission;
        let login = config.login_secs(id);
        match globals::apply(&pm, login, write, stamp).map_err(|e| anyhow::anyhow!("{id}: TimeLogin: {e}"))? {
            globals::Outcome::Unchanged => {}
            globals::Outcome::Changed { from, .. } => out.push(format!("{id}: TimeLogin {from} → {login} s")),
        }
        if let (Some(name), Some(cfg)) = (&config.cluster.hostname, map.server_cfg.as_ref().and_then(|c| on_pi(&a, c))) {
            confined(&a, &cfg)?;
            match servercfg::apply(&cfg, name, write, stamp).map_err(|e| anyhow::anyhow!("{id}: hostname: {e}"))? {
                servercfg::Outcome::Unchanged => {}
                servercfg::Outcome::Changed { from, .. } => out.push(format!("{id}: hostname {from:?} → {name:?}")),
            }
        }
    }
    Ok(out)
}

/// Pushes a subfolder to the host. `--delete` only acts in this subfolder, outside exclusions.
pub fn rsync(a: &AdminConfig, dir: &str, write: bool) -> anyhow::Result<Vec<String>> {
    let src = a.pi_dir.join(dir);
    check_no_storage(&src)?;
    let mut cmd = Command::new("rsync");
    cmd.args(["-rlt", "--delete", "--safe-links", "--partial", "--itemize-changes"]);
    for x in EXCLUDES {
        cmd.arg(format!("--exclude={x}"));
    }
    if !write {
        cmd.arg("--dry-run");
    }
    if let Some(e) = dzbs_core::config::rsync_ssh_cmd(&a.rsync_ssh, &a.rsync_dest) {
        cmd.arg("-e").arg(e);
    }
    let sep = if a.rsync_dest.ends_with(':') || a.rsync_dest.ends_with('/') { "" } else { "/" };
    cmd.arg(format!("{}/", src.display())).arg(format!("{}{sep}{dir}/", a.rsync_dest));
    let out = cmd.output().map_err(|e| anyhow::anyhow!("rsync: {e} (installed?)"))?;
    anyhow::ensure!(out.status.success(), "rsync failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_node::playersdb::tests::tmpdir;
    use std::fs;

    const GLOBALS: &str = "<variables>\n    <var name=\"TimeLogin\" type=\"0\" value=\"15\"/>\n</variables>\n";

    /// Local Pi and host: Chernarus managed, and a player database on the host.
    fn setup(tag: &str) -> (Config, PathBuf, PathBuf) {
        let pi = tmpdir(&format!("{tag}-pi"));
        let host = tmpdir(&format!("{tag}-host"));
        for root in [&pi, &host] {
            fs::create_dir_all(root.join("Chernarus/mpmissions/m/db")).unwrap();
            fs::write(root.join("Chernarus/mpmissions/m/db/globals.xml"), GLOBALS).unwrap();
            fs::write(root.join("Chernarus/serverDZ.cfg"), "hostname = \"ancien\";\n").unwrap();
        }
        fs::create_dir_all(host.join("Chernarus/mpmissions/m/storage_1")).unwrap();
        fs::write(host.join("Chernarus/mpmissions/m/storage_1/players.db"), b"JOUEURS").unwrap();
        fs::write(host.join("Chernarus/ancien.xml"), b"retire").unwrap();
        fs::write(pi.join("Chernarus/ban.txt"), b"tricheur\n").unwrap();
        let toml = format!(
            r#"
[cluster]
hostname = "DZBridge"

[admin]
pi_dir = "{p}"
host_dir = "{h}"
rsync_dest = "{h}/"

[maps.chernarus]
hub = true
mission_dir = "{h}/Chernarus/mpmissions/m"
storage_dir = "{h}/Chernarus/mpmissions/m/storage_1"
profile_dir = "{h}/profiles"
server_cfg = "{h}/Chernarus/serverDZ.cfg"

[maps.livonia]
mission_dir = "/ailleurs/l"
storage_dir = "/ailleurs/l/storage_1"
profile_dir = "/ailleurs/p"

[[gates]]
id = "c_to_l"
map = "chernarus"
links_to = "livonia"
position = [1.0, 2.0, 3.0]

[[gates]]
id = "l_to_c"
map = "livonia"
links_to = "chernarus"
position = [4.0, 5.0, 6.0]
"#,
            p = pi.display(),
            h = host.display()
        );
        (Config::parse(&toml).unwrap(), pi, host)
    }

    #[test]
    fn pushes_config_never_touching_players_db() {
        let (c, pi, host) = setup("admin-ok");
        let (units, warnings) = plan(&c).unwrap();
        assert_eq!(units.len(), 1);
        assert_eq!((units[0].dir.as_str(), units[0].maps.len()), ("Chernarus", 1));
        assert!(warnings.iter().any(|w| w.contains("livonia")), "map outside root reported");
        // Dry run: nothing written anywhere.
        assert!(!prepare(&c, false, 1).unwrap().is_empty());
        assert!(!rsync(c.admin.as_ref().unwrap(), "Chernarus", false).unwrap().is_empty());
        assert_eq!(fs::read_to_string(host.join("Chernarus/serverDZ.cfg")).unwrap(), "hostname = \"ancien\";\n");
        // Write.
        prepare(&c, true, 1).unwrap();
        rsync(c.admin.as_ref().unwrap(), "Chernarus", true).unwrap();
        assert!(fs::read_to_string(host.join("Chernarus/serverDZ.cfg")).unwrap().contains("DZBridge"));
        assert_eq!(fs::read(host.join("Chernarus/ban.txt")).unwrap(), b"tricheur\n");
        assert!(!host.join("Chernarus/ancien.xml").exists(), "removed from the Pi → removed from the host");
        assert_eq!(fs::read(host.join("Chernarus/mpmissions/m/storage_1/players.db")).unwrap(), b"JOUEURS", "players.db intact");
        assert!(!host.join("Chernarus/serverDZ.cfg.dzbs-1.bak").exists(), "Pi backups not copied");
        assert!(pi.join("Chernarus/serverDZ.cfg").exists());
    }

    #[test]
    fn link_to_outside_never_modified() {
        let (c, pi, _host) = setup("admin-link");
        let dehors = tmpdir("admin-link-outside").join("serverDZ.cfg");
        fs::write(&dehors, "hostname = \"intact\";\n").unwrap();
        fs::remove_file(pi.join("Chernarus/serverDZ.cfg")).unwrap();
        std::os::unix::fs::symlink(&dehors, pi.join("Chernarus/serverDZ.cfg")).unwrap();
        assert!(prepare(&c, true, 1).is_err());
        assert_eq!(fs::read_to_string(&dehors).unwrap(), "hostname = \"intact\";\n");
        // Mission folder linked outside the mirror: refused too.
        let (c, pi, _host) = setup("admin-link-folder");
        let ext = tmpdir("admin-link-folder-ext");
        fs::create_dir_all(ext.join("db")).unwrap();
        fs::write(ext.join("db/globals.xml"), GLOBALS).unwrap();
        fs::remove_dir_all(pi.join("Chernarus/mpmissions/m")).unwrap();
        std::os::unix::fs::symlink(&ext, pi.join("Chernarus/mpmissions/m")).unwrap();
        assert!(prepare(&c, true, 1).is_err());
        assert_eq!(fs::read_to_string(ext.join("db/globals.xml")).unwrap(), GLOBALS);
    }

    #[test]
    fn player_data_on_the_pi_refused() {
        let (c, pi, host) = setup("admin-storage");
        fs::create_dir_all(pi.join("Chernarus/mpmissions/m/storage_1")).unwrap();
        fs::write(pi.join("Chernarus/mpmissions/m/storage_1/players.db"), b"VIEUX").unwrap();
        assert!(plan(&c).is_err());
        assert!(rsync(c.admin.as_ref().unwrap(), "Chernarus", true).is_err());
        assert_eq!(fs::read(host.join("Chernarus/mpmissions/m/storage_1/players.db")).unwrap(), b"JOUEURS");
    }
}
