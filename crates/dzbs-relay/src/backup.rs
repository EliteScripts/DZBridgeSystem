//! `dzbs-relay backup`: consistent hot copy of the journal (snapshots of characters in transfer).
//!
//! `VACUUM INTO` to a `.tmp`, `integrity_check` on the copy, fsync, atomic rename, fsync of the
//! folder, rotation. Rotation only touches files in the exact format
//! `journal-YYYYMMDD-HHMMSS.db`: partial `.tmp` files and any other file are ignored.

use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// UTC timestamp `YYYYMMDD-HHMMSS` (Hinnant's civil algorithm, no dependency).
pub fn stamp(now: i64) -> String {
    let days = now.div_euclid(86_400);
    let secs = now.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// Exact `journal-YYYYMMDD-HHMMSS.db` (ASCII, 8 digits, dash, 6 digits).
pub fn is_backup_name(n: &str) -> bool {
    let Some(mid) = n.strip_prefix("journal-").and_then(|r| r.strip_suffix(".db")) else {
        return false;
    };
    let b = mid.as_bytes();
    b.len() == 15 && b[8] == b'-' && b.iter().enumerate().all(|(i, c)| i == 8 || c.is_ascii_digit())
}

fn fsync_dir(dir: &Path) -> anyhow::Result<()> {
    File::open(dir).and_then(|d| d.sync_all()).with_context(|| format!("fsync {}", dir.display()))
}

/// Copies present, oldest to newest (the name sorts by date).
fn copies(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir).with_context(|| format!("lecture {}", dir.display()))? {
        let e = e?;
        if e.file_name().to_str().is_some_and(is_backup_name) && e.file_type()?.is_file() {
            v.push(e.path());
        }
    }
    v.sort();
    Ok(v)
}

/// Latest copy and its age in seconds (modification date).
pub fn latest(dir: &Path, now: i64) -> anyhow::Result<Option<(PathBuf, i64)>> {
    let Some(p) = copies(dir)?.pop() else { return Ok(None) };
    let m = fs::metadata(&p)?.modified()?;
    let t = m.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    Ok(Some((p, now - i64::try_from(t).unwrap_or(0))))
}

/// Deletes the oldest copies beyond `keep` (at least 1 kept).
fn rotate(dir: &Path, keep: usize) -> anyhow::Result<usize> {
    let all = copies(dir)?;
    let extra = all.len().saturating_sub(keep.max(1));
    for p in &all[..extra] {
        fs::remove_file(p).with_context(|| format!("suppression {}", p.display()))?;
    }
    Ok(extra)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Backs up the `journal` into `dir`. Returns the path of the final copy.
pub fn run(journal: &Path, dir: &Path, keep: usize, now: i64) -> anyhow::Result<PathBuf> {
    let jdir = match journal.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !dir.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    anyhow::ensure!(!same_dir(dir, jdir), "the backup folder ({}) must differ from the journal folder", dir.display());
    let st = stamp(now);
    let tmp = dir.join(format!(".journal-{st}.db.tmp"));
    let fin = dir.join(format!("journal-{st}.db"));
    anyhow::ensure!(!fin.exists(), "{} already exists", fin.display());
    let r = copy_checked(journal, &tmp).and_then(|()| {
        File::open(&tmp).and_then(|f| f.sync_all()).context("fsync de la copie")?;
        fs::rename(&tmp, &fin).context("rename")?;
        fsync_dir(dir)
    });
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = rotate(dir, keep) {
        tracing::warn!(%e, "backup rotation incomplete");
    }
    Ok(fin)
}

/// `VACUUM INTO` (path as a bound parameter) then `integrity_check` on the copy opened read-only.
fn copy_checked(journal: &Path, tmp: &Path) -> anyhow::Result<()> {
    // leftover of an interrupted attempt: VACUUM INTO refuses an existing file
    {
        let conn = Connection::open(journal).with_context(|| format!("ouverture {}", journal.display()))?;
        conn.busy_timeout(Duration::from_secs(30))?;
        let t = tmp.to_str().context("chemin de sauvegarde non UTF-8")?;
        conn.execute("VACUUM INTO ?1", [t]).context("VACUUM INTO")?;
    }
    fs::set_permissions(tmp, fs::Permissions::from_mode(0o600)).context("chmod 0600")?;
    let ro = Connection::open_with_flags(tmp, OpenFlags::SQLITE_OPEN_READ_ONLY).context("ouverture de la copie")?;
    let res: String = ro.query_row("PRAGMA integrity_check", [], |r| r.get(0)).context("integrity_check")?;
    anyhow::ensure!(res == "ok", "integrity_check of the copy: {res}");
    Ok(())
}

/// Sends the copy via rsync (no shell). The destination folder is the one `rrsync` fixes on the host.
pub fn rsync(file: &Path, dest: &str, ssh: &[String]) -> anyhow::Result<()> {
    let mut cmd = Command::new("rsync");
    cmd.args(["-t", "--timeout=120", "--chmod=F600"]);
    if let Some(e) = dzbs_core::config::rsync_ssh_cmd(ssh, dest) {
        cmd.arg("-e").arg(e);
    }
    cmd.arg("--").arg(file).arg(dest);
    let out = cmd.output().map_err(|e| anyhow::anyhow!("rsync: {e} (installed?)"))?;
    anyhow::ensure!(out.status.success(), "rsync failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// Human-readable age text.
pub fn age_text(secs: i64) -> String {
    let s = secs.max(0);
    format!("{} h {:02} min", s / 3600, s % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_node::playersdb::tests::tmpdir;

    fn make_journal(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let p = dir.join("journal.db");
        let c = Connection::open(&p).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.execute_batch("CREATE TABLE t(tid TEXT PRIMARY KEY, snap BLOB); INSERT INTO t VALUES('a', x'0102'),('b', x'ff');").unwrap();
        p
    }

    fn dump(p: &Path) -> Vec<(String, Vec<u8>)> {
        let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut s = c.prepare("SELECT tid, snap FROM t ORDER BY tid").unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn timestamp_and_name() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_796_601_600 + 3661), "20261207-010101");
        assert!(is_backup_name("journal-20261207-010101.db"));
        for n in ["journal-20261207-010101.db.tmp", ".journal-20261207-010101.db.tmp", "journal-2026-010101.db", "journal-20261207-01010x.db", "autre.db"] {
            assert!(!is_backup_name(n), "{n}");
        }
    }

    #[test]
    fn restorable_copy_identical_mode_0600() {
        let d = tmpdir("bk-copie");
        let j = make_journal(&d.join("a"));
        let out = run(&j, &d.join("sauv"), 5, 1_796_601_600).unwrap();
        assert_eq!(out.file_name().unwrap(), "journal-20261207-000000.db");
        assert_eq!(dump(&out), dump(&j));
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!d.join("sauv/.journal-20261207-000000.db.tmp").exists());
    }

    #[test]
    fn refused_if_same_folder_as_journal() {
        let d = tmpdir("bk-meme");
        let j = make_journal(&d);
        assert!(run(&j, &d, 5, 1_796_601_600).is_err());
        assert!(run(&j, &d.join("."), 5, 1_796_601_600).is_err());
        assert_eq!(fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_str().unwrap().starts_with("journal-")).count(), 0);
    }

    #[test]
    fn rotation_keeps_most_recent_and_ignores_the_rest() {
        let d = tmpdir("bk-rot");
        let j = make_journal(&d.join("a"));
        let s = d.join("sauv");
        fs::create_dir_all(&s).unwrap();
        fs::write(s.join(".journal-20200101-000000.db.tmp"), b"partiel").unwrap();
        fs::write(s.join("journal-20200101-000000.db.tmp"), b"partiel").unwrap();
        fs::write(s.join("notes.db"), b"autre").unwrap();
        for i in 0..4 {
            run(&j, &s, 2, 1_796_601_600 + i * 10).unwrap();
        }
        let mut noms: Vec<String> = copies(&s).unwrap().iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_owned()).collect();
        noms.sort();
        assert_eq!(noms, ["journal-20261207-000020.db", "journal-20261207-000030.db"]);
        for f in [".journal-20200101-000000.db.tmp", "journal-20200101-000000.db.tmp", "notes.db"] {
            assert!(s.join(f).exists(), "{f} must remain");
        }
        let (p, age) = latest(&s, i64::MAX / 2).unwrap().unwrap();
        assert!(p.ends_with("journal-20261207-000030.db") && age > 0);
    }
}
