//! Pi → FTP host synchronisation (mods, keys, administration): incremental, dry run by default.
//!
//! Safety:
//! - never delete a file absent from the `dzbs-manifest*.json` manifest that WE
//!   uploaded during a previous sync (the rest of the rented server is untouchable);
//! - a manifest file is only deleted if its path is valid AND accepted by `allow`
//!   (a tampered manifest cannot target `serverDZ.cfg` or `players.db`);
//! - `players.db*` and `storage_*`: never sent, never deleted;
//! - the manifest is first extended (old ∪ new), then uploads, then deletions, then
//!   the final manifest: a cut never leaves a file of ours outside the manifest.

use crate::ftp::{Entry, Ftp, Kind, Remote};
use dzbs_core::config::{valid_key_name, valid_mod_name, valid_remote_path, AdminConfig, HostConfig};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "dzbs-manifest.json";

/// A local file to upload.
#[derive(Debug, Clone, PartialEq)]
pub struct Local {
    /// Absolute remote path.
    pub path: String,
    pub file: PathBuf,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    path: String,
    size: u64,
    mtime: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    files: Vec<Item>,
}

/// Scope of a sync: where its manifest is, and what it may delete.
pub struct Scope {
    pub manifest: String,
    pub allow: Box<dyn Fn(&str) -> bool>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<String>,
    pub uploaded: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub errors: Vec<String>,
}

pub fn join(root: &str, rel: &str) -> String {
    format!("{}/{}", root.trim_end_matches('/'), rel.trim_start_matches('/'))
}

fn under<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    path.strip_prefix(root.trim_end_matches('/'))?.strip_prefix('/')
}

/// Regular files of `src` (recursive), under `remote_root`. Links ignored (warning);
/// `skip(name, is_dir)` drops what never goes out. An invalid name on the FTP side is an error.
pub fn collect(src: &Path, remote_root: &str, skip: &dyn Fn(&str, bool) -> bool) -> anyhow::Result<(Vec<Local>, Vec<String>)> {
    let (mut out, mut warn) = (Vec::new(), Vec::new());
    let mut stack = vec![(src.to_path_buf(), remote_root.to_owned())];
    while let Some((d, rd)) = stack.pop() {
        let mut names: Vec<_> = std::fs::read_dir(&d).map_err(|e| anyhow::anyhow!("{}: {e}", d.display()))?.collect::<Result<_, _>>()?;
        names.sort_by_key(|e| e.file_name());
        for e in names {
            let name = e.file_name().to_string_lossy().into_owned();
            let ft = e.file_type()?;
            if ft.is_symlink() {
                warn.push(format!("{}: link ignored", e.path().display()));
                continue;
            }
            if skip(&name, ft.is_dir()) {
                continue;
            }
            let remote = join(&rd, &name);
            anyhow::ensure!(valid_remote_path(&remote), "{}: invalid name for FTP ({remote:?})", e.path().display());
            if ft.is_dir() {
                stack.push((e.path(), remote));
            } else if ft.is_file() {
                let meta = e.metadata()?;
                let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
                out.push(Local { path: remote, file: e.path(), size: meta.len(), mtime });
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((out, warn))
}

fn parent(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((d, _)) => d,
    }
}

fn read_manifest(r: &mut dyn Remote, scope: &Scope, rep: &mut Report) -> Result<Vec<Item>, crate::ftp::FtpError> {
    let Some(bytes) = r.get(&scope.manifest)? else { return Ok(Vec::new()) };
    match serde_json::from_slice::<Manifest>(&bytes) {
        Ok(m) => Ok(m.files),
        Err(e) => {
            rep.lines.push(format!("warning: {} unreadable ({e}): no deletion this time", scope.manifest));
            Ok(Vec::new())
        }
    }
}

fn manifest_bytes(items: &[Item]) -> Vec<u8> {
    let mut v: Vec<Item> = items.to_vec();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    serde_json::to_vec_pretty(&Manifest { version: 1, files: v }).unwrap_or_default()
}

/// Syncs `locals` to the remote. `write = false`: list only (listings are reads).
pub fn sync(r: &mut dyn Remote, locals: &[Local], scope: &Scope, write: bool) -> anyhow::Result<Report> {
    let mut rep = Report::default();
    let old = read_manifest(r, scope, &mut rep).map_err(|e| anyhow::anyhow!("manifest: {e}"))?;
    let old_by: BTreeMap<&str, &Item> = old.iter().map(|i| (i.path.as_str(), i)).collect();

    // Remote listing, one folder at a time (the only folders we upload to).
    let mut remote: BTreeMap<String, BTreeMap<String, Entry>> = BTreeMap::new();
    for l in locals {
        let d = parent(&l.path).to_owned();
        if !remote.contains_key(&d) {
            let list = r.list(&d).map_err(|e| anyhow::anyhow!("listing of {d}: {e}"))?;
            remote.insert(d.clone(), list.into_iter().filter(|e| e.kind == Kind::File).map(|e| (e.name.clone(), e)).collect());
        }
    }

    let mut todo: Vec<&Local> = Vec::new();
    for l in locals {
        let name = l.path.rsplit('/').next().unwrap_or_default();
        let r_entry = remote.get(parent(&l.path)).and_then(|m| m.get(name));
        let same = match r_entry {
            None => false,
            Some(e) if e.size != l.size => false,
            // Uploaded by us with this same local size and date: up to date.
            Some(_) if old_by.get(l.path.as_str()).is_some_and(|i| i.size == l.size && i.mtime == l.mtime) => true,
            // Known but modified since: to resend.
            Some(_) if old_by.contains_key(l.path.as_str()) => false,
            // Unknown to us: same size and remote at least as recent.
            Some(e) => e.modify.is_some_and(|m| m >= l.mtime),
        };
        if same {
            rep.unchanged += 1;
        } else {
            rep.lines.push(format!("{} {}", if r_entry.is_some() { "updated      " } else { "new          " }, l.path));
            todo.push(l);
        }
    }

    let keep: BTreeSet<&str> = locals.iter().map(|l| l.path.as_str()).collect();
    let mut stale: Vec<&Item> = Vec::new();
    for i in &old {
        if keep.contains(i.path.as_str()) {
            continue;
        }
        if !valid_remote_path(&i.path) || i.path == scope.manifest || !(scope.allow)(&i.path) {
            rep.lines.push(format!("warning: {} in the manifest outside scope: kept", i.path));
            continue;
        }
        rep.lines.push(format!("deleted      {}", i.path));
        stale.push(i);
    }

    if !write {
        return Ok(rep);
    }
    if todo.is_empty() && stale.is_empty() && old.len() == locals.len() {
        // nothing to do, manifest already up to date
    }

    let item = |l: &Local| Item { path: l.path.clone(), size: l.size, mtime: l.mtime };
    // 1. Extended manifest: everything we are about to upload is already listed.
    let mut union: BTreeMap<String, Item> = old.iter().map(|i| (i.path.clone(), i.clone())).collect();
    for l in &todo {
        union.entry(l.path.clone()).or_insert_with(|| item(l));
    }
    let union: Vec<Item> = union.into_values().collect();
    r.put_bytes(&manifest_bytes(&union), &scope.manifest).map_err(|e| anyhow::anyhow!("manifest: {e}"))?;

    // 2. Uploads.
    let mut failed: BTreeSet<&str> = BTreeSet::new();
    for l in &todo {
        match r.put_file(&l.file, l.size, &l.path) {
            Ok(()) => rep.uploaded += 1,
            Err(e) => {
                rep.errors.push(format!("upload of {}: {e}", l.path));
                failed.insert(l.path.as_str());
            }
        }
    }
    // 3. Deletions (manifest only, already filtered). Skipped if any upload failed: the host
    // must never lose a file before the whole new set is in place (e.g. a renamed mod or key).
    // The stale entries stay in the manifest, so the next sync retries them.
    let mut kept: Vec<Item> = Vec::new();
    if !failed.is_empty() {
        for i in stale {
            rep.lines.push(format!("deletion postponed (failed upload): {}", i.path));
            kept.push(i.clone());
        }
        stale = Vec::new();
    }
    for i in stale {
        match r.delete(&i.path) {
            Ok(()) => rep.deleted += 1,
            Err(e) => {
                rep.errors.push(format!("deletion of {}: {e}", i.path));
                kept.push(i.clone());
            }
        }
    }
    // 4. Final manifest: what is in place on our side, plus what we could not remove.
    let mut fin: Vec<Item> = locals
        .iter()
        .filter_map(|l| if failed.contains(l.path.as_str()) { old_by.get(l.path.as_str()).map(|i| (*i).clone()) } else { Some(item(l)) })
        .collect();
    fin.extend(kept);
    r.put_bytes(&manifest_bytes(&fin), &scope.manifest).map_err(|e| anyhow::anyhow!("final manifest: {e}"))?;
    Ok(rep)
}

// ── Mods and keys ──

/// Pi mods (`Mods/@X`) under `mods_dir`, keys (`Keys/*.bikey`) under `keys_dir`.
pub fn sync_mods_with(r: &mut dyn Remote, pi_dir: &Path, mods_dir: &str, keys_dir: &str, write: bool) -> anyhow::Result<Report> {
    let (mut locals, mut warn) = (Vec::new(), Vec::new());
    for e in std::fs::read_dir(pi_dir.join("Mods")).map_err(|e| anyhow::anyhow!("{}/Mods: {e}", pi_dir.display()))? {
        let e = e?;
        let n = e.file_name().to_string_lossy().into_owned();
        if !valid_mod_name(&n) || !e.file_type()?.is_dir() {
            warn.push(format!("Mods/{n}: ignored (expected: @Name folder)"));
            continue;
        }
        let (l, w) = collect(&e.path(), &join(mods_dir, &n), &|_, _| false)?;
        locals.extend(l);
        warn.extend(w);
    }
    let (l, w) = collect(&pi_dir.join("Keys"), keys_dir, &|n, d| d || !valid_key_name(n))?;
    locals.extend(l);
    warn.extend(w);
    let (md, kd) = (mods_dir.to_owned(), keys_dir.to_owned());
    let scope = Scope {
        manifest: join(mods_dir, MANIFEST),
        allow: Box::new(move |p| {
            under(&md, p).is_some_and(|rel| rel.split('/').next().is_some_and(valid_mod_name) && rel.contains('/'))
                || under(&kd, p).is_some_and(valid_key_name)
        }),
    };
    let mut rep = sync(r, &locals, &scope, write)?;
    rep.lines.splice(0..0, warn.into_iter().map(|w| format!("warning: {w}")));
    Ok(rep)
}

pub fn sync_mods(host: &HostConfig, pi_dir: &Path, write: bool) -> anyhow::Result<Report> {
    let mut f = Ftp::new(host).map_err(|e| anyhow::anyhow!("{e}"))?;
    sync_mods_with(&mut f, pi_dir, host.ftp_mods_dir(), host.ftp_keys_dir(), write)
}

// ── Administration ──

/// Files that never go out (nor are deleted): player data and Pi backups.
fn admin_excluded(name: &str) -> bool {
    name.starts_with("storage_") || name.starts_with("players.db") || (name.contains(".dzbs-") && name.ends_with(".bak"))
}

/// An administration subfolder of the Pi to `<admin_dir>/<dir>/`.
pub fn sync_admin_with(r: &mut dyn Remote, src: &Path, admin_dir: &str, dir: &str, write: bool) -> anyhow::Result<Report> {
    crate::admin::check_no_storage(src)?;
    let root = join(admin_dir, dir);
    let (locals, warn) = collect(src, &root, &|n, _| admin_excluded(n))?;
    let r2 = root.clone();
    let scope = Scope {
        manifest: join(admin_dir, &format!("dzbs-manifest-{dir}.json")),
        allow: Box::new(move |p| under(&r2, p).is_some_and(|rel| !rel.split('/').any(admin_excluded))),
    };
    anyhow::ensure!(valid_remote_path(&scope.manifest), "invalid folder {dir:?} for FTP");
    let mut rep = sync(r, &locals, &scope, write)?;
    rep.lines.splice(0..0, warn.into_iter().map(|w| format!("warning: {w}")));
    Ok(rep)
}

pub fn sync_admin(host: &HostConfig, a: &AdminConfig, dir: &str, write: bool) -> anyhow::Result<Report> {
    let admin_dir = host.ftp_admin_dir.as_deref().ok_or_else(|| anyhow::anyhow!("ftp_admin_dir missing from the host"))?;
    let mut f = Ftp::new(host).map_err(|e| anyhow::anyhow!("{e}"))?;
    sync_admin_with(&mut f, &a.pi_dir.join(dir), admin_dir, dir, write)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ftp::FtpError;
    use dzbs_node::playersdb::tests::tmpdir;
    use std::fs;

    pub const NOW: i64 = 2_000_000_000;

    /// In-memory FTP server: path → (content, date). Deletion log.
    #[derive(Default)]
    pub struct Mem {
        pub files: BTreeMap<String, (Vec<u8>, i64)>,
        pub deleted: Vec<String>,
        pub puts: Vec<String>,
        pub fail_put: Option<String>,
    }

    impl Remote for Mem {
        fn list(&mut self, dir: &str) -> Result<Vec<Entry>, FtpError> {
            let pre = if dir == "/" { "/".to_owned() } else { format!("{dir}/") };
            let mut out: BTreeMap<String, Entry> = BTreeMap::new();
            for (p, (d, m)) in &self.files {
                let Some(rest) = p.strip_prefix(&pre) else { continue };
                match rest.split_once('/') {
                    None => {
                        out.insert(rest.to_owned(), Entry { name: rest.to_owned(), kind: Kind::File, size: d.len() as u64, modify: Some(*m) });
                    }
                    Some((sub, _)) => {
                        out.insert(sub.to_owned(), Entry { name: sub.to_owned(), kind: Kind::Dir, size: 0, modify: None });
                    }
                }
            }
            Ok(out.into_values().collect())
        }
        fn get(&mut self, path: &str) -> Result<Option<Vec<u8>>, FtpError> {
            Ok(self.files.get(path).map(|(d, _)| d.clone()))
        }
        fn put_file(&mut self, local: &Path, _size: u64, path: &str) -> Result<(), FtpError> {
            if self.fail_put.as_deref() == Some(path) {
                return Err(FtpError::Other("coupure".into()));
            }
            self.puts.push(path.to_owned());
            self.files.insert(path.to_owned(), (fs::read(local).map_err(|e| FtpError::Other(e.to_string()))?, NOW));
            Ok(())
        }
        fn put_bytes(&mut self, data: &[u8], path: &str) -> Result<(), FtpError> {
            self.files.insert(path.to_owned(), (data.to_vec(), NOW));
            Ok(())
        }
        fn delete(&mut self, path: &str) -> Result<(), FtpError> {
            self.deleted.push(path.to_owned());
            self.files.remove(path);
            Ok(())
        }
    }

    fn pi(tag: &str) -> PathBuf {
        let d = tmpdir(tag);
        fs::create_dir_all(d.join("Mods/@CF/addons")).unwrap();
        fs::create_dir_all(d.join("Mods/@Trader")).unwrap();
        fs::create_dir_all(d.join("Keys")).unwrap();
        fs::write(d.join("Mods/@CF/addons/a.pbo"), b"pbo").unwrap();
        fs::write(d.join("Mods/@Trader/t.pbo"), b"trader").unwrap();
        fs::write(d.join("Keys/cf.bikey"), b"k").unwrap();
        fs::write(d.join("Keys/lisezmoi.txt"), b"x").unwrap();
        d
    }

    #[test]
    fn mods_dry_run_then_write_then_incremental() {
        let p = pi("ftp-mods");
        let mut m = Mem::default();
        m.files.insert("/serverDZ.cfg".into(), (b"loue".to_vec(), 1));
        m.files.insert("/mpmissions/x/storage_1/players.db".into(), (b"JOUEURS".to_vec(), 1));
        // Dry run: no write.
        let r = sync_mods_with(&mut m, &p, "/", "/keys", false).unwrap();
        assert!(r.lines.iter().any(|l| l.contains("/@CF/addons/a.pbo")));
        assert_eq!(m.files.len(), 2);
        // Write.
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.uploaded, r.deleted, r.errors.len()), (3, 0, 0));
        assert_eq!(m.files["/@CF/addons/a.pbo"].0, b"pbo");
        assert!(m.files.contains_key("/keys/cf.bikey") && !m.files.contains_key("/keys/lisezmoi.txt"));
        assert!(m.files.contains_key("/dzbs-manifest.json"));
        // Second pass: nothing to resend.
        m.puts.clear();
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.uploaded, r.unchanged), (0, 3));
        assert!(m.puts.is_empty());
        // Modified file (same size, local date changed): resent.
        let f = p.join("Mods/@CF/addons/a.pbo");
        fs::write(&f, b"PBO").unwrap();
        filetime_bump(&f);
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!(r.uploaded, 1);
        assert_eq!(m.files["/@CF/addons/a.pbo"].0, b"PBO");
    }

    fn filetime_bump(f: &Path) {
        let t = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
        fs::File::options().write(true).open(f).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn deletes_only_manifest_files() {
        let p = pi("ftp-manif");
        let mut m = Mem::default();
        m.files.insert("/serverDZ.cfg".into(), (b"loue".to_vec(), 1));
        m.files.insert("/@Autre/perso.pbo".into(), (b"hote".to_vec(), 1)); // mod placed by the host
        m.files.insert("/mpmissions/x/storage_1/players.db".into(), (b"JOUEURS".to_vec(), 1));
        sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        // A mod removed from the Pi: only ITS files (listed in the manifest) disappear.
        fs::remove_dir_all(p.join("Mods/@Trader")).unwrap();
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.deleted, r.errors.len()), (1, 0));
        assert_eq!(m.deleted, ["/@Trader/t.pbo"]);
        for intact in ["/serverDZ.cfg", "/@Autre/perso.pbo", "/mpmissions/x/storage_1/players.db"] {
            assert!(m.files.contains_key(intact), "{intact} must remain");
        }
    }

    #[test]
    fn tampered_or_unreadable_manifest_deletes_nothing_else() {
        let p = pi("ftp-trafic");
        let mut m = Mem::default();
        m.files.insert("/serverDZ.cfg".into(), (b"loue".to_vec(), 1));
        m.files.insert("/keys/autre.txt".into(), (b"x".to_vec(), 1));
        let mal = br#"{"version":1,"files":[{"path":"/serverDZ.cfg","size":4,"mtime":1},{"path":"/keys/autre.txt","size":1,"mtime":1},{"path":"/@CF/../serverDZ.cfg","size":1,"mtime":1},{"path":"/a\nDELE /b","size":1,"mtime":1}]}"#;
        m.files.insert("/dzbs-manifest.json".into(), (mal.to_vec(), 1));
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert!(m.deleted.is_empty(), "{:?}", m.deleted);
        assert!(r.lines.iter().filter(|l| l.contains("outside scope")).count() >= 3);
        // Unreadable manifest: no deletion either.
        m.files.insert("/dzbs-manifest.json".into(), (b"pas du json".to_vec(), 1));
        sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert!(m.deleted.is_empty());
    }

    #[test]
    fn failed_upload_keeps_tracking() {
        let p = pi("ftp-echec");
        let mut m = Mem { fail_put: Some("/@Trader/t.pbo".into()), ..Mem::default() };
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.uploaded, r.errors.len()), (2, 1));
        let man: Manifest = serde_json::from_slice(&m.files["/dzbs-manifest.json"].0).unwrap();
        assert!(!man.files.iter().any(|i| i.path == "/@Trader/t.pbo"), "not uploaded: not in the final manifest");
        m.fail_put = None;
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.uploaded, r.errors.len()), (1, 0));
    }

    #[test]
    fn failed_upload_postpones_deletions() {
        let p = pi("ftp-echec-suppr");
        let mut m = Mem::default();
        sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        // Mod replaced on the Pi (@Trader → @Trader2), and the new upload fails.
        fs::remove_dir_all(p.join("Mods/@Trader")).unwrap();
        fs::create_dir_all(p.join("Mods/@Trader2")).unwrap();
        fs::write(p.join("Mods/@Trader2/t.pbo"), b"trader2").unwrap();
        m.fail_put = Some("/@Trader2/t.pbo".into());
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.deleted, r.errors.len()), (0, 1));
        assert!(m.deleted.is_empty() && m.files.contains_key("/@Trader/t.pbo"), "old mod kept");
        let man: Manifest = serde_json::from_slice(&m.files["/dzbs-manifest.json"].0).unwrap();
        assert!(man.files.iter().any(|i| i.path == "/@Trader/t.pbo"), "still tracked for the next pass");
        // Upload back: the new one arrives, the old one is removed.
        m.fail_put = None;
        let r = sync_mods_with(&mut m, &p, "/", "/keys", true).unwrap();
        assert_eq!((r.uploaded, r.deleted, r.errors.len()), (1, 1, 0));
        assert!(m.files.contains_key("/@Trader2/t.pbo") && !m.files.contains_key("/@Trader/t.pbo"));
    }

    #[test]
    fn administration_without_players_db_or_storage() {
        let pi = tmpdir("ftp-admin");
        fs::create_dir_all(pi.join("Chernarus/mpmissions/m/db")).unwrap();
        fs::write(pi.join("Chernarus/serverDZ.cfg"), b"hostname=\"x\";\n").unwrap();
        fs::write(pi.join("Chernarus/mpmissions/m/db/globals.xml"), b"<v/>").unwrap();
        fs::write(pi.join("Chernarus/serverDZ.cfg.dzbs-1.bak"), b"vieux").unwrap();
        let mut m = Mem::default();
        m.files.insert("/adm/Chernarus/mpmissions/m/storage_1/players.db".into(), (b"JOUEURS".to_vec(), 1));
        m.files.insert("/adm/Chernarus/ancien.xml".into(), (b"hote".to_vec(), 1));
        let r = sync_admin_with(&mut m, &pi.join("Chernarus"), "/adm", "Chernarus", true).unwrap();
        assert_eq!(r.uploaded, 2);
        assert!(!m.files.keys().any(|k| k.ends_with(".bak")));
        assert!(m.files.contains_key("/adm/dzbs-manifest-Chernarus.json"));
        // Tampered manifest targeting players.db: kept.
        let mal = br#"{"version":1,"files":[{"path":"/adm/Chernarus/mpmissions/m/storage_1/players.db","size":7,"mtime":1},{"path":"/adm/Chernarus/players.db.bak","size":7,"mtime":1}]}"#;
        m.files.insert("/adm/dzbs-manifest-Chernarus.json".into(), (mal.to_vec(), 1));
        sync_admin_with(&mut m, &pi.join("Chernarus"), "/adm", "Chernarus", true).unwrap();
        assert!(m.deleted.is_empty());
        assert_eq!(m.files["/adm/Chernarus/mpmissions/m/storage_1/players.db"].0, b"JOUEURS");
        assert!(m.files.contains_key("/adm/Chernarus/ancien.xml"), "not listed in the manifest: intact");
        // players.db on the Pi: total refusal.
        fs::create_dir_all(pi.join("Chernarus/mpmissions/m/storage_1")).unwrap();
        fs::write(pi.join("Chernarus/mpmissions/m/storage_1/players.db"), b"x").unwrap();
        assert!(sync_admin_with(&mut m, &pi.join("Chernarus"), "/adm", "Chernarus", true).is_err());
    }
}
