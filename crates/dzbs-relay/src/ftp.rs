//! The relay's FTP client, for rented hosts (`[hosts.<id>] transport = "ftp"`).
//!
//! Drives the system `curl` binary the way the relay drives `ssh`: `Command` without a shell, arguments
//! as a list. Credentials live in a netrc file (mode 0600, `--netrc-file`): never as an
//! argument, never in the config, never logged.
//!
//! All remote paths go through `valid_remote_path` (no `..`, no control
//! character): a newline in a name would inject an FTP command. Paths are relative
//! to the FTP user's login folder.
//!
//! "Atomic" write: upload to `.name.dzbs-tmp` then `RNFR`/`RNTO`. This avoids a
//! truncated file visible under its real name; if the server refuses to rename over an existing file
//! (IIS), the target is deleted then renamed (brief absence of the file, reported by the caller).

use dzbs_core::config::{parse_ftp_url, valid_remote_path, FtpScheme, HostConfig};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum FtpError {
    #[error("remote path refused: {0}")]
    Path(String),
    #[error("netrc: {0}")]
    Netrc(String),
    #[error("curl: {0} (installed?)")]
    Spawn(String),
    #[error("curl (code {code}): {msg}")]
    Curl { code: i32, msg: String },
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

/// An MLSD listing line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Modification date (epoch, UTC) if the server provides it.
    pub modify: Option<i64>,
}

/// What the synchroniser expects from a remote server (curl in production, memory in tests).
pub trait Remote {
    /// Content of a folder; missing folder: empty list.
    fn list(&mut self, dir: &str) -> Result<Vec<Entry>, FtpError>;
    /// Content of a file; missing: `None`.
    fn get(&mut self, path: &str) -> Result<Option<Vec<u8>>, FtpError>;
    /// Uploads a local file (folders created as needed), replacing the existing one.
    fn put_file(&mut self, local: &Path, size: u64, path: &str) -> Result<(), FtpError>;
    /// Uploads in-memory content.
    fn put_bytes(&mut self, data: &[u8], path: &str) -> Result<(), FtpError>;
    /// Deletes ONE file.
    fn delete(&mut self, path: &str) -> Result<(), FtpError>;
}

// ── MLSD ──

/// `YYYYMMDDHHMMSS[.sss]` (UTC) → epoch.
fn parse_modify(v: &str) -> Option<i64> {
    let main = v.split('.').next()?;
    if main.len() != 14 || !main.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |a: usize, b: usize| main.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0, 4)?, n(4, 6)?, n(6, 8)?, n(8, 10)?, n(10, 12)?, n(12, 14)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // Days since 1970 (H. Hinnant's civil algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// Acceptable name coming from a server: no path, no control character.
fn safe_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && n.len() <= 255 && !n.chars().any(|c| c.is_control() || c == '/' || c == '\\')
}

/// Parses an MLSD reply (RFC 3659): `fact=value;fact=value; name`. Case-insensitive on
/// facts (IIS, Pure-FTPd: `Type=`, `Size=`), tolerates CRLF. Ignores `cdir`, `pdir`, links and dubious
/// names. A missing `size` fact counts as 0 (folders).
pub fn parse_mlsd(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        // Facts contain no space: the first space separates the name.
        let (facts, name) = match line.split_once(' ') {
            Some((f, n)) => (f, n),
            None => continue,
        };
        if !safe_name(name) {
            continue;
        }
        let (mut kind, mut size, mut modify) = (None, 0u64, None);
        for f in facts.split(';').filter(|f| !f.is_empty()) {
            let Some((k, v)) = f.split_once('=') else { continue };
            match k.to_ascii_lowercase().as_str() {
                "type" => {
                    kind = match v.to_ascii_lowercase().as_str() {
                        "file" => Some(Kind::File),
                        "dir" => Some(Kind::Dir),
                        _ => None, // cdir, pdir, OS.unix=slink:…
                    }
                }
                "size" => size = v.parse().unwrap_or(0),
                "modify" => modify = parse_modify(v),
                _ => {}
            }
        }
        if let Some(kind) = kind {
            out.push(Entry { name: name.to_owned(), kind, size, modify });
        }
    }
    out
}

// ── Paths and curl arguments ──

fn check_path(p: &str) -> Result<(), FtpError> {
    if valid_remote_path(p) {
        Ok(())
    } else {
        Err(FtpError::Path(format!("{p:?}")))
    }
}

/// Encodes a relative path for a URL: `/` kept, everything outside unreserved characters as `%XX`.
fn encode_path(rel: &str) -> String {
    let mut s = String::with_capacity(rel.len());
    for b in rel.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            s.push(char::from(b));
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `(parent folder, name)` of a validated remote path (the parent of `/a` is `/`).
pub fn split_path(p: &str) -> Result<(String, String), FtpError> {
    check_path(p)?;
    let (dir, name) = p.rsplit_once('/').ok_or_else(|| FtpError::Path(format!("{p:?}")))?;
    if name.is_empty() {
        return Err(FtpError::Path(format!("{p:?}: file name expected")));
    }
    Ok((if dir.is_empty() { "/".to_owned() } else { dir.to_owned() }, name.to_owned()))
}

pub fn tmp_name(name: &str) -> String {
    format!(".{name}.dzbs-tmp")
}

pub struct Ftp {
    scheme: FtpScheme,
    authority: String,
    netrc: PathBuf,
}

impl Ftp {
    /// Prepares a host's client; refuses a netrc readable by anyone but the owner.
    pub fn new(host: &HostConfig) -> Result<Ftp, FtpError> {
        let url = host.ftp_url.as_deref().ok_or_else(|| FtpError::Other("ftp_url missing".into()))?;
        let (scheme, authority) = parse_ftp_url(url).map_err(FtpError::Other)?;
        if scheme == FtpScheme::Plain && !host.ftp_insecure {
            return Err(FtpError::Other("plain ftp:// refused without ftp_insecure".into()));
        }
        let netrc = host.ftp_netrc.clone().ok_or_else(|| FtpError::Other("ftp_netrc missing".into()))?;
        check_netrc(&netrc)?;
        Ok(Ftp { scheme, authority, netrc })
    }

    fn url(&self, path: &str, dir: bool) -> Result<String, FtpError> {
        check_path(path)?;
        let rel = path.trim_start_matches('/');
        let proto = if self.scheme == FtpScheme::Ftps { "ftps" } else { "ftp" };
        let slash = if dir && !rel.is_empty() { "/" } else { "" };
        Ok(format!("{proto}://{}/{}{slash}", self.authority, encode_path(rel)))
    }

    /// Common options. `-q` first: no `.curlrc` is read.
    fn common(&self, max_time: u64) -> Vec<String> {
        let mut a: Vec<String> = ["-q", "--silent", "--show-error", "--netrc-file"].map(str::to_owned).into();
        a.push(self.netrc.display().to_string());
        a.extend(["--connect-timeout", "10", "--max-time"].map(str::to_owned));
        a.push(max_time.to_string());
        a.extend(["--proto", "=ftp,ftps", "--ftp-skip-pasv-ip"].map(str::to_owned));
        if self.scheme != FtpScheme::Plain {
            a.push("--ssl-reqd".into());
        }
        a
    }

    pub fn list_args(&self, dir: &str) -> Result<Vec<String>, FtpError> {
        let mut a = self.common(60);
        a.extend(["-X", "MLSD"].map(str::to_owned));
        a.push(self.url(dir, true)?);
        Ok(a)
    }

    pub fn get_args(&self, path: &str) -> Result<Vec<String>, FtpError> {
        split_path(path)?;
        let mut a = self.common(120);
        a.push(self.url(path, false)?);
        Ok(a)
    }

    /// `src`: `-T -` (standard input) or the local file. `replace`: deletes the target first.
    pub fn put_args(&self, src: &str, size: u64, path: &str, replace: bool) -> Result<Vec<String>, FtpError> {
        let (dir, name) = split_path(path)?;
        let tmp = tmp_name(&name);
        // 60 s + 1 s per 50 KB (≈ 400 kbit/s), capped at 2 h.
        let mut a = self.common((60 + size / 50_000).min(7200));
        a.extend(["--ftp-create-dirs", "-T"].map(str::to_owned));
        a.push(src.to_owned());
        // `-` prefix: run after the upload, in the URL's folder; bare names only.
        if replace {
            a.extend(["-Q".to_owned(), format!("-DELE {name}")]);
        }
        a.extend(["-Q".to_owned(), format!("-RNFR {tmp}"), "-Q".to_owned(), format!("-RNTO {name}")]);
        a.push(self.url(&format!("{}{}{tmp}", dir.trim_end_matches('/'), "/"), false)?);
        Ok(a)
    }

    pub fn delete_args(&self, path: &str) -> Result<Vec<String>, FtpError> {
        split_path(path)?;
        let mut a = self.common(60);
        // No prefix: before any CWD, path relative to the login folder. `-l`: minimal
        // listing of the root afterwards (curl requires a transfer).
        a.extend(["-l", "-Q"].map(str::to_owned));
        a.push(format!("DELE {}", path.trim_start_matches('/')));
        a.push(self.url("/", true)?);
        Ok(a)
    }

    fn run(&self, args: &[String], stdin: Option<&[u8]>) -> Result<Vec<u8>, FtpError> {
        let mut child = Command::new("curl")
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| FtpError::Spawn(e.to_string()))?;
        if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
            // A write error (curl failed before reading) will show in its return code.
            let _ = si.write_all(data);
        }
        let out = child.wait_with_output().map_err(|e| FtpError::Spawn(e.to_string()))?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let msg: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect();
        Err(FtpError::Curl { code: out.status.code().unwrap_or(-1), msg })
    }

    fn put(&self, src: &str, stdin: Option<&[u8]>, size: u64, path: &str) -> Result<(), FtpError> {
        match self.run(&self.put_args(src, size, path, false)?, stdin) {
            Ok(_) => Ok(()),
            // 21: command refused (RNTO over an existing file on IIS) → delete then rename.
            Err(FtpError::Curl { code: 21, .. }) => self.run(&self.put_args(src, size, path, true)?, stdin).map(|_| ()),
            Err(e) => Err(e),
        }
    }
}

/// The netrc must be a regular file, unreadable by group and others.
fn check_netrc(p: &Path) -> Result<(), FtpError> {
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(p).map_err(|e| FtpError::Netrc(format!("{}: {e}", p.display())))?;
    if !m.is_file() {
        return Err(FtpError::Netrc(format!("{}: not a file", p.display())));
    }
    if m.permissions().mode() & 0o077 != 0 {
        return Err(FtpError::Netrc(format!("{}: permissions too wide, expected 0600 (chmod 600)", p.display())));
    }
    Ok(())
}

impl Remote for Ftp {
    fn list(&mut self, dir: &str) -> Result<Vec<Entry>, FtpError> {
        match self.run(&self.list_args(dir)?, None) {
            Ok(o) => Ok(parse_mlsd(&String::from_utf8_lossy(&o))),
            // 9: CWD refused = folder missing (it will be created at upload).
            Err(FtpError::Curl { code: 9, .. }) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn get(&mut self, path: &str) -> Result<Option<Vec<u8>>, FtpError> {
        match self.run(&self.get_args(path)?, None) {
            Ok(o) => Ok(Some(o)),
            // 78 / 19: file not found; 9: folder missing.
            Err(FtpError::Curl { code: 78 | 19 | 9, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn put_file(&mut self, local: &Path, size: u64, path: &str) -> Result<(), FtpError> {
        let l = local.to_str().ok_or_else(|| FtpError::Other(format!("{}: path not UTF-8", local.display())))?;
        self.put(l, None, size, path)
    }

    fn put_bytes(&mut self, data: &[u8], path: &str) -> Result<(), FtpError> {
        self.put("-", Some(data), data.len() as u64, path)
    }

    fn delete(&mut self, path: &str) -> Result<(), FtpError> {
        self.run(&self.delete_args(path)?, None).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dzbs_core::config::Config;
    use dzbs_node::playersdb::tests::tmpdir;

    fn ftp(url: &str, netrc: &Path) -> Ftp {
        let toml = format!(
            "gates = []\n[maps.m]\nhub = true\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/s\"\nprofile_dir = \"/x/p\"\n[hosts.h]\nnode_command = [\"ssh\", \"a\"]\ntransport = \"ftp\"\nftp_url = \"{url}\"\nftp_netrc = \"{}\"\n",
            netrc.display()
        );
        let c = Config::parse(&toml).unwrap();
        Ftp::new(&c.hosts["h"]).unwrap()
    }

    fn netrc(tag: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = tmpdir(tag).join("netrc");
        std::fs::write(&p, "machine h login u password SECRET-NE-DOIT-JAMAIS-SORTIR\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn mlsd_vsftpd_proftpd() {
        let t = "type=cdir;modify=20240102030405; /dir\r\ntype=pdir;modify=20240102030405; ..\r\n\
                 type=file;size=1234;modify=20240102030405;perm=adfr;unique=801U1; a.pbo\r\n\
                 type=dir;modify=20231231235959;perm=flcdmpe; @CF\r\n\
                 type=OS.unix=slink:/x;size=4;modify=20240102030405; lien\r\n";
        let e = parse_mlsd(t);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0], Entry { name: "a.pbo".into(), kind: Kind::File, size: 1234, modify: Some(1_704_164_645) });
        assert_eq!((e[1].name.as_str(), e[1].kind, e[1].modify), ("@CF", Kind::Dir, Some(1_704_067_199)));
    }

    #[test]
    fn mlsd_windows_iis_et_filezilla() {
        // IIS: fractional seconds, names with spaces; Pure-FTPd/FileZilla: facts in capitals.
        let t = "type=file;modify=20240102030405.123;size=5; Mon Mod v2.pbo\r\n\
                 Type=dir;Modify=20240102030405;Perm=el; Mes Docs\r\n\
                 Type=file;Size=7;Modify=20240102030405;Perm=rw; a;b=c.txt\r\n\
                 type=file;size=9; sans-date.txt\r\n";
        let e = parse_mlsd(t);
        assert_eq!(e.len(), 4);
        assert_eq!((e[0].name.as_str(), e[0].size, e[0].modify), ("Mon Mod v2.pbo", 5, Some(1_704_164_645)));
        assert_eq!((e[1].name.as_str(), e[1].kind), ("Mes Docs", Kind::Dir));
        assert_eq!((e[2].name.as_str(), e[2].size), ("a;b=c.txt", 7));
        assert_eq!(e[3].modify, None);
    }

    #[test]
    fn mlsd_hostile_names_and_broken_lines_ignored() {
        let t = "type=file;size=1; ../../etc/passwd\ntype=file;size=1; a/b\ntype=file;size=1; ..\ntype=file;size=1; \ntout-colle\n\ntype=file;size=x;modify=2024; ok.txt\n";
        let e = parse_mlsd(t);
        assert_eq!(e.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["ok.txt"]);
        assert_eq!(e[0].size, 0);
        assert_eq!(parse_modify("19700101000000"), Some(0));
        assert_eq!(parse_modify("20241301000000"), None);
    }

    #[test]
    fn curl_commands_without_secret_or_injection() {
        let n = netrc("ftp-args", 0o600);
        let f = ftp("ftps://h.example:990/", &n);
        let a = f.put_args("/pi/Mods/@CF/a b.pbo", 10, "/@CF/a b.pbo", false).unwrap();
        assert_eq!(a[0], "-q");
        assert!(a.iter().any(|x| x == "--ssl-reqd") && a.iter().any(|x| x == "--netrc-file"));
        assert!(a.contains(&"-RNFR .a b.pbo.dzbs-tmp".to_owned()) && a.contains(&"-RNTO a b.pbo".to_owned()));
        assert_eq!(a.last().unwrap(), "ftps://h.example:990/%40CF/.a%20b.pbo.dzbs-tmp");
        assert!(a.iter().all(|x| !x.contains("SECRET") && !x.contains("password")));
        let d = f.delete_args("/@CF/x.pbo").unwrap();
        assert!(d.contains(&"DELE @CF/x.pbo".to_owned()));
        assert_eq!(f.list_args("/@CF").unwrap().last().unwrap(), "ftps://h.example:990/%40CF/");
        assert_eq!(f.list_args("/").unwrap().last().unwrap(), "ftps://h.example:990/");
        // FTP command injection or leaving the folder: refused before any launch.
        for bad in ["/a\r\nDELE /b", "/a\nDELE x", "/../x", "/a/../b", "rel", "/a\0b", "/a//b"] {
            assert!(f.put_args("x", 1, bad, false).is_err(), "{bad:?}");
            assert!(f.delete_args(bad).is_err(), "{bad:?}");
            assert!(f.list_args(bad).is_err(), "{bad:?}");
            assert!(f.get_args(bad).is_err(), "{bad:?}");
        }
        // Replacement (IIS): DELE of the target before the rename.
        let r = f.put_args("-", 1, "/k/x.bikey", true).unwrap();
        let (i, j) = (r.iter().position(|x| x == "-DELE x.bikey"), r.iter().position(|x| x == "-RNFR .x.bikey.dzbs-tmp"));
        assert!(i.is_some() && i < j);
        // Plain: no --ssl-reqd; explicit: ftp:// + --ssl-reqd.
        let e = ftp("ftpes://h:21/", &n);
        assert!(e.common(5).contains(&"--ssl-reqd".to_owned()) && e.url("/a", false).unwrap() == "ftp://h:21/a");
    }

    #[test]
    fn netrc_too_open_refused() {
        let ok = netrc("ftp-netrc-ok", 0o600);
        assert!(check_netrc(&ok).is_ok());
        let ouvert = netrc("ftp-netrc-ouvert", 0o644);
        let e = check_netrc(&ouvert).unwrap_err().to_string();
        assert!(e.contains("0600") && !e.contains("SECRET"));
        assert!(check_netrc(Path::new("/inexistant/netrc")).is_err());
    }
}
