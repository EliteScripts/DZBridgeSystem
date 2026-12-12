//! Deployment of the Pi's mods to each server instance.
//!
//! The relay copies `Mods/` and `Keys/` into `[mods] host_dir` (rsync); here, for each instance:
//! - a link `<instance>/@Mod` → `host_dir/Mods/@Mod` per mod in the list;
//! - `<instance>/keys` becomes a real folder (if it was a link, the keys it showed are
//!   linked into it one by one: the original folder is never modified), plus one link per Pi key;
//! - `<instance>/dzbs-mods.list`: the list, read at startup to build `-mod=`.
//!
//! Rule: we only delete or replace links that point into `host_dir` (ours).
//! A foreign file, folder or link of the same name is left in place and reported.

use dzbs_core::config::{valid_key_name, valid_mod_name};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Marker of a copy placed by the node (Windows without link rights): in each copied
/// folder, and as a neighbouring file `<name>.dzbs-managed` for a file. Line 1: the source; line 2:
/// the source's fingerprint (relative paths, sizes, mtime) at copy time.
/// The node only removes what carries its marker (same rule as "link into host_dir").
const MARKER: &str = ".dzbs-managed";

#[cfg(unix)]
fn place(target: &Path, link: &Path) -> io::Result<Vec<String>> {
    std::os::unix::fs::symlink(target, link).map(|()| Vec::new())
}

/// Windows: symbolic link if the right exists, otherwise marked copy (recursive folder or file),
/// refreshed by `refresh_copy` when the source changes.
#[cfg(windows)]
fn place(target: &Path, link: &Path) -> io::Result<Vec<String>> {
    let r = if target.is_dir() { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) };
    if r.is_ok() {
        return Ok(Vec::new());
    }
    place_copy(target, link)
}

/// Marked copy of `target` at `link` (no-symlink branch).
#[cfg_attr(unix, allow(dead_code))]
/// Returns the warnings (symbolic links ignored).
fn place_copy(target: &Path, link: &Path) -> io::Result<Vec<String>> {
    let note = marker_text(target)?;
    let mut skipped = Vec::new();
    if target.is_dir() {
        copy_dir(target, link, &mut skipped)?;
        fs::write(link.join(MARKER), note)?;
    } else {
        fs::copy(target, link)?;
        fs::write(sidecar(link), note)?;
    }
    Ok(skipped)
}

fn marker_text(target: &Path) -> io::Result<String> {
    Ok(format!("{}\n{}", target.to_string_lossy(), fingerprint(target)?))
}

fn sidecar(p: &Path) -> PathBuf {
    let mut n = p.as_os_str().to_owned();
    n.push(MARKER);
    PathBuf::from(n)
}

/// Recursive copy. A symbolic link (at any level) is never followed: ignored, reported in `skipped`.
fn copy_dir(src: &Path, dst: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
    fs::create_dir(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        let ft = fs::symlink_metadata(e.path())?.file_type();
        if ft.is_symlink() {
            skipped.push(format!("{}: symbolic link ignored (not copied)", e.path().display()));
        } else if ft.is_dir() {
            copy_dir(&e.path(), &to, skipped)?;
        } else {
            fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

fn fp_collect(base: &Path, dir: &Path, lines: &mut Vec<String>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let ft = fs::symlink_metadata(&p)?.file_type();
        if ft.is_symlink() {
            continue; // never followed nor copied: outside the fingerprint
        }
        if ft.is_dir() {
            fp_collect(base, &p, lines)?;
        } else {
            lines.push(fp_line(&p.strip_prefix(base).unwrap_or(&p).to_string_lossy(), &e.metadata()?));
        }
    }
    Ok(())
}

fn fp_line(rel: &str, m: &fs::Metadata) -> String {
    let secs = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    format!("{rel}\t{}\t{secs}", m.len())
}

/// Fingerprint of the source: sorted list (relative path, size, mtime in seconds), condensed (FNV-1a 64).
fn fingerprint(src: &Path) -> io::Result<String> {
    let mut lines = Vec::new();
    if src.is_dir() {
        fp_collect(src, src, &mut lines)?;
    } else {
        lines.push(fp_line("", &fs::metadata(src)?));
    }
    lines.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in lines.iter().flat_map(|l| l.bytes().chain(std::iter::once(b'\n'))) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    Ok(format!("{h:016x}:{}", lines.len()))
}

/// Marker of a copy of ours: (source, recorded fingerprint).
fn read_marker(p: &Path) -> Option<(String, String)> {
    let m = if fs::symlink_metadata(p).ok()?.is_dir() { p.join(MARKER) } else { sidecar(p) };
    let t = fs::read_to_string(m).ok()?;
    let mut l = t.lines();
    let src = l.next()?.trim();
    (!src.is_empty()).then(|| (src.to_owned(), l.next().unwrap_or("").trim().to_owned()))
}

const LOCKED: &str = "update impossible (files locked?): stop the server then rerun mods sync";

/// Replaces the copy `link` with a fresh copy of `target`: full copy alongside
/// (`.<name>.dzbs-new`), swap by renames, old one removed. On failure: the old one stays in place.
fn swap_copy(target: &Path, link: &Path) -> io::Result<Vec<String>> {
    let name = link.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = link.parent().unwrap_or(Path::new("."));
    let (new, old) = (dir.join(format!(".{name}.dzbs-new")), dir.join(format!(".{name}.dzbs-old")));
    for p in [&new, &old] {
        if fs::symlink_metadata(p).is_ok() {
            if p.is_dir() { fs::remove_dir_all(p)? } else { fs::remove_file(p)? } // leftover of an interrupted attempt
        }
    }
    let is_dir = target.is_dir();
    let mut skipped = Vec::new();
    let built = if is_dir {
        copy_dir(target, &new, &mut skipped).and_then(|()| fs::write(new.join(MARKER), marker_text(target)?))
    } else {
        fs::copy(target, &new).map(|_| ())
    };
    if let Err(e) = built {
        let _ = if is_dir { fs::remove_dir_all(&new) } else { fs::remove_file(&new) };
        return Err(e);
    }
    let fail = |e: io::Error| io::Error::new(e.kind(), format!("{LOCKED} ({e})"));
    if let Err(e) = fs::rename(link, &old) {
        let _ = if is_dir { fs::remove_dir_all(&new) } else { fs::remove_file(&new) };
        return Err(fail(e));
    }
    if let Err(e) = fs::rename(&new, link) {
        let _ = fs::rename(&old, link);
        return Err(fail(e));
    }
    if !is_dir {
        let (side, tmp) = (sidecar(link), dir.join(format!(".{name}.dzbs-managed.tmp")));
        fs::write(&tmp, marker_text(target)?)?;
        fs::rename(&tmp, side)?;
    }
    let _ = if old.is_dir() { fs::remove_dir_all(&old) } else { fs::remove_file(&old) }; // retried on the next pass
    Ok(skipped)
}

/// Copy of ours whose source changed: refreshes it (or announces it in dry run).
fn refresh_copy(c: &mut Ctx, link: &Path, target: &Path) -> Result<(), DeployError> {
    let Some((_, noted)) = read_marker(link) else { return Ok(()) };
    if fingerprint(target).map_err(io_err(target))? == noted {
        return Ok(());
    }
    let name = link.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    c.say(format!("{name}: update (source modified)"));
    if c.write {
        for w in swap_copy(target, link).map_err(io_err(link))? {
            c.say(w);
        }
    }
    Ok(())
}

/// Removes a link, or a marked copy (Windows). Only called for what is ours.
fn remove_owned(p: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        if fs::symlink_metadata(p)?.file_type().is_symlink() {
            return fs::remove_file(p).or_else(|_| fs::remove_dir(p));
        }
        if p.is_dir() {
            return fs::remove_dir_all(p);
        }
        fs::remove_file(sidecar(p)).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
    }
    fs::remove_file(p)
}

/// List of the instance's mods, read by `servers::start`.
pub const LIST_FILE: &str = "dzbs-mods.list";

#[derive(Debug, thiserror::Error)]
pub enum DeployError {
    #[error("name refused: {0}")]
    BadName(String),
    #[error("{0}: {1}")]
    Io(String, io::Error),
}

fn io_err(p: &Path) -> impl FnOnce(io::Error) -> DeployError + '_ {
    move |e| DeployError::Io(p.display().to_string(), e)
}

/// What is at a path, without following a link. `Link` also covers, on Windows, a copy
/// carrying our marker (the target is then the source noted inside it).
enum Entry {
    Absent,
    Link(PathBuf),
    Other,
}

fn entry(p: &Path) -> Result<Entry, DeployError> {
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Entry::Absent),
        Err(e) => Err(DeployError::Io(p.display().to_string(), e)),
        Ok(m) if m.file_type().is_symlink() => Ok(Entry::Link(fs::read_link(p).map_err(io_err(p))?)),
        Ok(m) => Ok(copy_entry(p, m.is_dir())),
    }
}

fn copy_entry(p: &Path, _dir: bool) -> Entry {
    match read_marker(p) {
        Some((src, _)) => Entry::Link(PathBuf::from(src)),
        None => Entry::Other,
    }
}

struct Ctx<'a> {
    write: bool,
    out: &'a mut Vec<String>,
    tag: String,
}

impl Ctx<'_> {
    fn say(&mut self, msg: String) {
        let prefix = if self.write { "" } else { "(dry run) " };
        self.out.push(format!("{prefix}{}: {msg}", self.tag));
    }
}

/// Places `link` → `target`. Only replaces a link of ours (in `owned`); otherwise reports.
fn ensure_link(c: &mut Ctx, link: &Path, target: &Path, owned: &Path) -> Result<(), DeployError> {
    let name = link.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match entry(link)? {
        Entry::Link(t) if t == target => return refresh_copy(c, link, target),
        Entry::Link(t) if t.starts_with(owned) => {
            c.say(format!("{name}: link replaced"));
            if c.write {
                remove_owned(link).map_err(io_err(link))?;
            }
        }
        Entry::Link(t) => {
            c.say(format!("{name}: already present (link to {}), left as is", t.display()));
            return Ok(());
        }
        Entry::Other => {
            c.say(format!("{name}: already present (file or folder), left as is"));
            return Ok(());
        }
        Entry::Absent => c.say(format!("{name}: link added")),
    }
    if c.write {
        for w in place(target, link).map_err(io_err(link))? {
            c.say(w);
        }
    }
    Ok(())
}

/// Removes our links (pointing into `owned`) whose name is no longer expected.
fn remove_stale(c: &mut Ctx, dir: &Path, owned: &Path, keep: &[String], is_ours: impl Fn(&str) -> bool) -> Result<(), DeployError> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(DeployError::Io(dir.display().to_string(), e)),
    };
    for e in rd {
        let e = e.map_err(io_err(dir))?;
        let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
        if !is_ours(&name) || keep.contains(&name) {
            continue;
        }
        let p = e.path();
        if let Entry::Link(t) = entry(&p)? {
            if t.starts_with(owned) {
                c.say(format!("{name}: link removed (no longer in the list)"));
                if c.write {
                    remove_owned(&p).map_err(io_err(&p))?;
                }
            }
        }
    }
    Ok(())
}

/// `keys` link → real folder where each original key is linked. The original folder stays intact.
fn materialize_keys(c: &mut Ctx, keys: &Path) -> Result<(), DeployError> {
    match entry(keys)? {
        Entry::Other => Ok(()),
        Entry::Absent => {
            c.say("keys: folder created".into());
            if c.write {
                fs::create_dir(keys).map_err(io_err(keys))?;
            }
            Ok(())
        }
        Entry::Link(t) => {
            let parent = keys.parent().unwrap_or(Path::new("."));
            let origin = if t.is_absolute() { t } else { parent.join(t) };
            let mut names: Vec<String> = Vec::new();
            for e in fs::read_dir(&origin).map_err(io_err(&origin))? {
                let e = e.map_err(io_err(&origin))?;
                if let Some(n) = e.file_name().to_str() {
                    names.push(n.to_owned());
                }
            }
            names.sort();
            c.say(format!("keys: link to {} replaced by a folder ({} original key(s) linked)", origin.display(), names.len()));
            if !c.write {
                return Ok(());
            }
            let tmp = parent.join("keys.dzbs-new");
            if let Entry::Other = entry(&tmp)? {
                fs::remove_dir_all(&tmp).map_err(io_err(&tmp))?; // leftover of an interrupted attempt
            }
            fs::create_dir(&tmp).map_err(io_err(&tmp))?;
            for n in &names {
                let l = tmp.join(n);
                place(&origin.join(n), &l).map_err(io_err(&l))?;
            }
            // Folder link: `remove_file` on Linux; Windows goes through `remove_owned`.
            remove_owned(keys).map_err(io_err(keys))?;
            fs::rename(&tmp, keys).map_err(io_err(keys))
        }
    }
}

fn write_list(c: &mut Ctx, path: &Path, mods: &[String]) -> Result<(), DeployError> {
    let body: String = mods.iter().map(|m| format!("{m}\n")).collect();
    match fs::read_to_string(path) {
        Ok(cur) if cur == body => return Ok(()),
        Ok(_) | Err(_) => {}
    }
    c.say(format!("{LIST_FILE}: {}", if mods.is_empty() { "empty".to_owned() } else { mods.join(";") }));
    if c.write {
        let tmp = path.with_extension("list.tmp");
        fs::write(&tmp, body).map_err(io_err(&tmp))?;
        fs::rename(&tmp, path).map_err(io_err(path))?;
    }
    Ok(())
}

/// Deploys to an instance. Idempotent; `write = false` writes nothing.
pub fn deploy(host_dir: &Path, instance: &Path, tag: &str, mods: &[String], keys: &[String], write: bool, out: &mut Vec<String>) -> Result<(), DeployError> {
    if let Some(bad) = mods.iter().find(|m| !valid_mod_name(m)) {
        return Err(DeployError::BadName(bad.clone()));
    }
    if let Some(bad) = keys.iter().find(|k| !valid_key_name(k)) {
        return Err(DeployError::BadName(bad.clone()));
    }
    let mut c = Ctx { write, out, tag: tag.to_owned() };
    let (mods_dir, keys_dir) = (host_dir.join("Mods"), host_dir.join("Keys"));
    for m in mods {
        ensure_link(&mut c, &instance.join(m), &mods_dir.join(m), host_dir)?;
    }
    remove_stale(&mut c, instance, host_dir, mods, |n| n.starts_with('@'))?;
    let kd = instance.join("keys");
    materialize_keys(&mut c, &kd)?;
    for k in keys {
        ensure_link(&mut c, &kd.join(k), &keys_dir.join(k), host_dir)?;
    }
    remove_stale(&mut c, &kd, host_dir, keys, |n| n.ends_with(".bikey"))?;
    write_list(&mut c, &instance.join(LIST_FILE), mods)
}

/// The instance's list (absent: none).
pub fn read_list(instance: &Path) -> Vec<String> {
    fs::read_to_string(instance.join(LIST_FILE))
        .map(|s| s.lines().map(str::trim).filter(|l| valid_mod_name(l)).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Command with `-mod=` = the Pi's mods first (load order), then those already present.
pub fn with_mods(command: &[String], extra: &[String]) -> Vec<String> {
    if extra.is_empty() {
        return command.to_vec();
    }
    let mut cmd = command.to_vec();
    let pos = cmd.iter().position(|a| a.starts_with("-mod="));
    let mut all: Vec<String> = extra.to_vec();
    if let Some(i) = pos {
        for m in cmd[i]["-mod=".len()..].split(';').filter(|m| !m.is_empty()) {
            if !all.iter().any(|a| a == m) {
                all.push(m.to_owned());
            }
        }
    }
    let arg = format!("-mod={}", all.join(";"));
    match pos {
        Some(i) => cmd[i] = arg,
        None => cmd.push(arg),
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_argument_built() {
        let cmd = s(&["./DayZServer", "-config=serverDZ.cfg", "-mod=@DZBridgeSystem"]);
        assert_eq!(with_mods(&cmd, &[]), cmd);
        assert_eq!(with_mods(&cmd, &s(&["@CF", "@DZBridgeSystem"]))[2], "-mod=@CF;@DZBridgeSystem");
        assert_eq!(with_mods(&cmd, &s(&["@CF"]))[2], "-mod=@CF;@DZBridgeSystem");
        assert_eq!(with_mods(&s(&["./DayZServer"]), &s(&["@CF"]))[1], "-mod=@CF");
    }

    pub fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests_copy {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    fn ctx(out: &mut Vec<String>, write: bool) -> Ctx<'_> {
        Ctx { write, out, tag: "t".into() }
    }

    fn banc(tag: &str) -> (PathBuf, PathBuf) {
        let b = tmpdir(tag);
        let (src, inst) = (b.join("Mods/@M"), b.join("inst"));
        fs::create_dir_all(src.join("addons")).unwrap();
        fs::create_dir_all(&inst).unwrap();
        fs::write(src.join("addons/a.pbo"), b"v1").unwrap();
        (src, inst)
    }

    #[test]
    fn initial_copy_then_unchanged() {
        let (src, inst) = banc("cp_init");
        let link = inst.join("@M");
        place_copy(&src, &link).unwrap();
        assert_eq!(fs::read(link.join("addons/a.pbo")).unwrap(), b"v1");
        assert!(matches!(entry(&link).unwrap(), Entry::Link(t) if t == src));
        let mut out = Vec::new();
        refresh_copy(&mut ctx(&mut out, true), &link, &src).unwrap();
        assert!(out.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_link_never_followed() {
        let (src, inst) = banc("cp_symlink");
        let secret = inst.join("secret.txt");
        fs::write(&secret, b"hors mod").unwrap();
        std::os::unix::fs::symlink(&secret, src.join("addons/fuite.pbo")).unwrap();
        let fp0 = fingerprint(&src).unwrap();
        let link = inst.join("@M");
        let w = place_copy(&src, &link).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("symbolic link"));
        assert!(link.join("addons/a.pbo").exists());
        assert!(fs::symlink_metadata(link.join("addons/fuite.pbo")).is_err(), "link not copied");
        // the link is outside the fingerprint: adding it changes nothing
        fs::remove_file(src.join("addons/fuite.pbo")).unwrap();
        assert_eq!(fingerprint(&src).unwrap(), fp0);
    }

    #[test]
    fn refreshed_after_modification() {
        let (src, inst) = banc("cp_maj");
        let link = inst.join("@M");
        place_copy(&src, &link).unwrap();
        fs::write(src.join("addons/a.pbo"), b"version-2").unwrap();
        fs::write(src.join("nouveau.txt"), b"x").unwrap();
        let mut out = Vec::new();
        refresh_copy(&mut ctx(&mut out, true), &link, &src).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(fs::read(link.join("addons/a.pbo")).unwrap(), b"version-2");
        assert!(link.join("nouveau.txt").exists());
        assert!(!inst.join(".@M.dzbs-new").exists() && !inst.join(".@M.dzbs-old").exists());
        let mut out2 = Vec::new();
        refresh_copy(&mut ctx(&mut out2, true), &link, &src).unwrap();
        assert!(out2.is_empty());
    }

    #[test]
    fn file_refreshed() {
        let b = tmpdir("cp_fic");
        let (src, link) = (b.join("cf.bikey"), b.join("k.bikey"));
        fs::write(&src, b"a").unwrap();
        place_copy(&src, &link).unwrap();
        fs::write(&src, b"bb").unwrap();
        let mut out = Vec::new();
        refresh_copy(&mut ctx(&mut out, true), &link, &src).unwrap();
        assert_eq!(fs::read(&link).unwrap(), b"bb");
        let mut out2 = Vec::new();
        refresh_copy(&mut ctx(&mut out2, true), &link, &src).unwrap();
        assert!(out2.is_empty());
    }

    #[test]
    fn copy_without_marker_untouched() {
        let (src, inst) = banc("cp_etr");
        let link = inst.join("@M");
        fs::create_dir_all(&link).unwrap();
        fs::write(link.join("perso.txt"), b"mien").unwrap();
        let mut out = Vec::new();
        refresh_copy(&mut ctx(&mut out, true), &link, &src).unwrap();
        assert!(out.is_empty());
        assert_eq!(fs::read(link.join("perso.txt")).unwrap(), b"mien");
        assert!(matches!(entry(&link).unwrap(), Entry::Other));
    }

    #[test]
    fn dry_run_without_write() {
        let (src, inst) = banc("cp_sim");
        let link = inst.join("@M");
        place_copy(&src, &link).unwrap();
        fs::write(src.join("addons/a.pbo"), b"version-2").unwrap();
        let mut out = Vec::new();
        refresh_copy(&mut ctx(&mut out, false), &link, &src).unwrap();
        assert!(out[0].contains("dry run") && out[0].contains("update"));
        assert_eq!(fs::read(link.join("addons/a.pbo")).unwrap(), b"v1");
        assert!(!inst.join(".@M.dzbs-new").exists());
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests_unix {
    use super::tests::s;
    use super::*;
    use crate::playersdb::tests::tmpdir;
    use std::os::unix::fs::symlink;

    /// Host: origin (read-only in practice), Pi copy, instance as on the dev bench.
    fn banc(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let b = tmpdir(tag);
        let (origin, host, inst, foreign) = (b.join("dayz/keys"), b.join("mods-pi"), b.join("inst"), b.join("dev-mods/@DZBridgeSystem"));
        for d in [&origin, &host.join("Mods/@CF"), &host.join("Mods/@Trader"), &host.join("Keys"), &inst, &foreign] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(origin.join("dayz.bikey"), b"vanilla").unwrap();
        fs::write(host.join("Keys/cf.bikey"), b"cf").unwrap();
        fs::write(host.join("Keys/trader.bikey"), b"tr").unwrap();
        symlink(&origin, inst.join("keys")).unwrap();
        symlink(&foreign, inst.join("@DZBridgeSystem")).unwrap();
        (origin, host, inst, foreign)
    }

    #[test]
    fn dry_run_writes_nothing() {
        let (_, host, inst, _) = banc("mods-sim");
        let mut out = Vec::new();
        deploy(&host, &inst, "chernarus", &s(&["@CF"]), &s(&["cf.bikey"]), false, &mut out).unwrap();
        assert!(!out.is_empty() && out.iter().all(|l| l.starts_with("(dry run)")));
        assert!(fs::symlink_metadata(inst.join("keys")).unwrap().file_type().is_symlink());
        assert!(!inst.join("@CF").exists() && !inst.join(LIST_FILE).exists());
    }

    #[test]
    fn deploy_then_remove_without_touching_origin_or_foreign() {
        let (origin, host, inst, foreign) = banc("mods-ok");
        let mut out = Vec::new();
        deploy(&host, &inst, "c", &s(&["@CF", "@Trader"]), &s(&["cf.bikey", "trader.bikey"]), true, &mut out).unwrap();
        assert_eq!(fs::read_link(inst.join("@CF")).unwrap(), host.join("Mods/@CF"));
        let kd = inst.join("keys");
        assert!(fs::symlink_metadata(&kd).unwrap().is_dir(), "keys became a real folder");
        assert_eq!(fs::read_link(kd.join("dayz.bikey")).unwrap(), origin.join("dayz.bikey"));
        assert_eq!(fs::read_link(kd.join("cf.bikey")).unwrap(), host.join("Keys/cf.bikey"));
        assert_eq!(read_list(&inst), s(&["@CF", "@Trader"]));
        // Idempotent.
        let mut again = Vec::new();
        deploy(&host, &inst, "c", &s(&["@CF", "@Trader"]), &s(&["cf.bikey", "trader.bikey"]), true, &mut again).unwrap();
        assert!(again.is_empty(), "{again:?}");
        // @Trader removed from the list: only our link goes.
        deploy(&host, &inst, "c", &s(&["@CF"]), &s(&["cf.bikey"]), true, &mut Vec::new()).unwrap();
        assert!(fs::symlink_metadata(inst.join("@Trader")).is_err());
        assert!(fs::symlink_metadata(kd.join("trader.bikey")).is_err());
        assert_eq!(fs::read_link(inst.join("@DZBridgeSystem")).unwrap(), foreign, "foreign link intact");
        assert!(kd.join("dayz.bikey").exists(), "original key kept");
        assert_eq!(fs::read(origin.join("dayz.bikey")).unwrap(), b"vanilla");
        assert_eq!(fs::read_dir(&origin).unwrap().count(), 1, "origin never modified");
    }

    #[test]
    fn foreign_namesake_never_replaced() {
        let (_, host, inst, foreign) = banc("mods-homonyme");
        fs::create_dir_all(host.join("Mods/@DZBridgeSystem")).unwrap();
        let mut out = Vec::new();
        deploy(&host, &inst, "c", &s(&["@DZBridgeSystem"]), &[], true, &mut out).unwrap();
        assert_eq!(fs::read_link(inst.join("@DZBridgeSystem")).unwrap(), foreign);
        assert!(out.iter().any(|l| l.contains("left as is")));
    }

    #[test]
    fn trapped_names_refused() {
        let (_, host, inst, _) = banc("mods-noms");
        for (m, k) in [("@../x", "a.bikey"), ("CF", "a.bikey"), ("@CF", "../a.bikey"), ("@CF", "a.txt"), ("@a/b", "a.bikey")] {
            let r = deploy(&host, &inst, "c", &s(&[m]), &s(&[k]), true, &mut Vec::new());
            assert!(matches!(r, Err(DeployError::BadName(_))), "{m} {k}");
        }
    }
}
