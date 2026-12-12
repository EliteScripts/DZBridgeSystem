//! Safe file writes: validated relative paths, symlinks refused,
//! durable atomic write (tmp + fsync + rename + folder fsync) then read-back.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("path refused: {0}")]
    BadPath(String),
    #[error("symbolic link or special file refused: {0}")]
    NotRegular(String),
    #[error("conflict: {0} exists with different content")]
    Conflict(String),
    #[error("read-back differs after write: {0}")]
    Verify(String),
    #[error("file too large: {0}")]
    TooBig(String),
    #[error("I/O {0}: {1}")]
    Io(String, std::io::Error),
}

/// Max size of a player file (real files are a few KB).
pub const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsOutcome {
    Done,
    AlreadyDone,
}

/// Safe relative path: 1 to 4 components `[A-Za-z0-9._=-]`, without `..`, without a hidden component.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RelPath(PathBuf);

impl RelPath {
    pub fn new(s: &str) -> Result<Self, FsError> {
        let p = Path::new(s);
        let comps: Vec<Component<'_>> = p.components().collect();
        let ok = (1..=4).contains(&comps.len())
            && comps.iter().all(|c| match c {
                Component::Normal(n) => n.to_str().is_some_and(|n| {
                    !n.is_empty()
                        && n.len() <= 128
                        && !n.starts_with('.')
                        && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'=' | b'-'))
                }),
                _ => false,
            });
        if ok {
            Ok(RelPath(p.to_path_buf()))
        } else {
            Err(FsError::BadPath(s.to_owned()))
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn display(&self) -> String {
        self.0.display().to_string()
    }
}

fn io(p: &Path) -> impl Fn(std::io::Error) -> FsError + '_ {
    move |e| FsError::Io(p.display().to_string(), e)
}

/// Checks that no component between `root` and `rel` is a symbolic link.
fn check_no_symlink(root: &Path, rel: &RelPath) -> Result<(), FsError> {
    let mut cur = root.to_path_buf();
    for c in rel.as_path().components() {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Err(FsError::NotRegular(cur.display().to_string())),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io(&cur)(e)),
        }
    }
    Ok(())
}

/// Reads a file if it exists (regular file only, bounded size).
pub fn read_opt(root: &Path, rel: &RelPath) -> Result<Option<Vec<u8>>, FsError> {
    check_no_symlink(root, rel)?;
    let p = root.join(rel.as_path());
    let meta = match fs::symlink_metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(&p)(e)),
    };
    if !meta.file_type().is_file() {
        return Err(FsError::NotRegular(p.display().to_string()));
    }
    if meta.len() > MAX_FILE {
        return Err(FsError::TooBig(p.display().to_string()));
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    File::open(&p).map_err(io(&p))?.take(MAX_FILE + 1).read_to_end(&mut buf).map_err(io(&p))?;
    if buf.len() as u64 > MAX_FILE {
        return Err(FsError::TooBig(p.display().to_string()));
    }
    Ok(Some(buf))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), FsError> {
    File::open(dir).map_err(io(dir))?.sync_all().map_err(io(dir))
}

/// Windows: a folder cannot be opened like a file, so no folder fsync. Documented
/// limit: `rename` (MoveFileEx) is atomic, but its durability after a power cut
/// is not forced as on Linux; the temporary file, though, is fsynced before the rename.
#[cfg(windows)]
fn sync_dir(_dir: &Path) -> Result<(), FsError> {
    Ok(())
}

/// Writes `data` to `root/rel` atomically and durably, only if the file is absent.
/// Already present and identical → `AlreadyDone`; present and different → `Conflict` (never overwritten).
pub fn write_new(root: &Path, rel: &RelPath, data: &[u8]) -> Result<FsOutcome, FsError> {
    write_impl(root, rel, data, false)
}

/// Like `write_new`, but replaces different content (mod exchange files only).
pub fn write_replace(root: &Path, rel: &RelPath, data: &[u8]) -> Result<FsOutcome, FsError> {
    write_impl(root, rel, data, true)
}

fn write_impl(root: &Path, rel: &RelPath, data: &[u8], replace: bool) -> Result<FsOutcome, FsError> {
    if data.len() as u64 > MAX_FILE {
        return Err(FsError::TooBig(rel.display()));
    }
    match read_opt(root, rel)? {
        Some(cur) if cur == data => return Ok(FsOutcome::AlreadyDone),
        Some(_) if !replace => return Err(FsError::Conflict(rel.display())),
        _ => {}
    }
    let target = root.join(rel.as_path());
    let dir = target.parent().ok_or_else(|| FsError::BadPath(rel.display()))?.to_path_buf();
    if !dir.is_dir() {
        fs::create_dir_all(&dir).map_err(io(&dir))?;
        if let Some(parent) = dir.parent() {
            sync_dir(parent)?;
        }
    }
    check_no_symlink(root, rel)?;
    let name = target.file_name().and_then(|n| n.to_str()).ok_or_else(|| FsError::BadPath(rel.display()))?;
    let tmp = dir.join(format!(".{name}.dzbs-tmp"));
    // A leftover .tmp (previous crash) is ours: we replace it.
    match fs::symlink_metadata(&tmp) {
        Ok(m) if m.file_type().is_file() => fs::remove_file(&tmp).map_err(io(&tmp))?,
        Ok(_) => return Err(FsError::NotRegular(tmp.display().to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io(&tmp)(e)),
    }
    {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(io(&tmp))?;
        f.write_all(data).map_err(io(&tmp))?;
        f.sync_all().map_err(io(&tmp))?;
    }
    fs::rename(&tmp, &target).map_err(io(&target))?;
    sync_dir(&dir)?;
    match read_opt(root, rel)? {
        Some(back) if back == data => Ok(FsOutcome::Done),
        _ => Err(FsError::Verify(rel.display())),
    }
}

/// Deletes `root/rel` only if its content is exactly `expected`.
/// Absent → `AlreadyDone`; different content → `Conflict`.
pub fn remove_if_same(root: &Path, rel: &RelPath, expected: &[u8]) -> Result<FsOutcome, FsError> {
    match read_opt(root, rel)? {
        None => Ok(FsOutcome::AlreadyDone),
        Some(cur) if cur != expected => Err(FsError::Conflict(rel.display())),
        Some(_) => {
            let p = root.join(rel.as_path());
            fs::remove_file(&p).map_err(io(&p))?;
            if let Some(dir) = p.parent() {
                sync_dir(dir)?;
            }
            Ok(FsOutcome::Done)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    fn rel(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn strict_relative_paths() {
        for ok in ["profiles/abc=.dat", "inedia/inediastamina/playerstorage/abc.bin", "a"] {
            assert!(RelPath::new(ok).is_ok(), "{ok}");
        }
        for bad in ["", "/etc/passwd", "../x", "a/../b", ".cache", "a/.b", "a b", "a/b/c/d/e", "\u{e9}"] {
            assert!(RelPath::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn atomic_idempotent_write_without_overwrite() {
        let d = tmpdir("fs-write");
        let r = rel("profiles/joueur=.dat");
        assert_eq!(write_new(&d, &r, b"v1").unwrap(), FsOutcome::Done);
        assert_eq!(write_new(&d, &r, b"v1").unwrap(), FsOutcome::AlreadyDone);
        assert!(matches!(write_new(&d, &r, b"v2"), Err(FsError::Conflict(_))));
        assert_eq!(read_opt(&d, &r).unwrap(), Some(b"v1".to_vec()));
        assert_eq!(write_replace(&d, &r, b"v2").unwrap(), FsOutcome::Done);
        assert_eq!(read_opt(&d, &r).unwrap(), Some(b"v2".to_vec()));
        assert!(!d.join("profiles/.joueur=.dat.dzbs-tmp").exists());
    }

    #[test]
    fn leftover_tmp_replaced() {
        let d = tmpdir("fs-tmp");
        fs::create_dir_all(d.join("p")).unwrap();
        fs::write(d.join("p/.f.dzbs-tmp"), b"debris").unwrap();
        assert_eq!(write_new(&d, &rel("p/f"), b"ok").unwrap(), FsOutcome::Done);
        assert_eq!(fs::read(d.join("p/f")).unwrap(), b"ok");
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_refused() {
        let d = tmpdir("fs-link");
        let elsewhere = tmpdir("fs-link-cible");
        std::os::unix::fs::symlink(&elsewhere, d.join("profiles")).unwrap();
        assert!(matches!(write_new(&d, &rel("profiles/x"), b"x"), Err(FsError::NotRegular(_))));
        assert!(!elsewhere.join("x").exists());
        std::os::unix::fs::symlink("/etc/hostname", d.join("f")).unwrap();
        assert!(matches!(read_opt(&d, &rel("f")), Err(FsError::NotRegular(_))));
    }

    #[test]
    fn conditional_deletion() {
        let d = tmpdir("fs-rm");
        let r = rel("f.bin");
        write_new(&d, &r, b"capture").unwrap();
        assert!(matches!(remove_if_same(&d, &r, b"autre"), Err(FsError::Conflict(_))));
        assert!(d.join("f.bin").exists());
        assert_eq!(remove_if_same(&d, &r, b"capture").unwrap(), FsOutcome::Done);
        assert_eq!(remove_if_same(&d, &r, b"capture").unwrap(), FsOutcome::AlreadyDone);
    }
}
