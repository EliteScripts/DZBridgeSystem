//! Facts of a map for the compliance check: loaded mods,
//! fingerprint of each mod (names, sizes and sha256 of its `.pbo` files), fingerprint of the server executable.
//! Read-only: nothing is ever written here.

use crate::{modsdeploy, servers};
use dzbs_core::config::{MapConfig, ServerControl};
use dzbs_core::protocol::{MapFacts, ModFact};
use dzbs_core::{sha256_hex, MapId};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// Fingerprint of a missing mod folder.
pub const ABSENT: &str = "absent";

/// Splits a command line: spaces separate, double quotes group (and disappear).
pub fn split_cmdline(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Mods of an argument list: `-mod=` then `-servermod=`, in order, without duplicates.
pub fn mods_of_args(args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for prefix in ["-mod=", "-servermod="] {
        for a in args {
            let Some(v) = a.strip_prefix(prefix) else { continue };
            for m in v.trim_matches('"').split(';').map(str::trim).filter(|m| !m.is_empty()) {
                if !out.iter().any(|o| o == m) {
                    out.push(m.to_owned());
                }
            }
        }
    }
    out
}

/// Fingerprint of a mod: sha256 of the sorted list "name\tsize\tsha256" of `addons/*.pbo`.
/// Relative folder: resolved from `instance`. Links are followed (read-only).
pub fn fingerprint(instance: &Path, name: &str) -> String {
    let p = Path::new(name);
    let dir = if p.is_absolute() { p.to_path_buf() } else { instance.join(p) };
    if !dir.is_dir() {
        return ABSENT.to_owned();
    }
    let mut lines: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir.join("addons")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !n.to_lowercase().ends_with(".pbo") {
                continue;
            }
            // metadata() follows links; unreadable: size unknown, the fingerprint reflects it.
            let path = e.path();
            let size = path.metadata().map(|m| m.len().to_string()).unwrap_or_else(|_| "?".into());
            // Content: sha256 cached by (path, size, mtime), never recomputed if unchanged.
            let sha = file_hash_cached(&path, &mut 0).unwrap_or_else(|| "?".into());
            lines.push(format!("{n}\t{size}\t{sha}\n"));
        }
    }
    lines.sort();
    sha256_hex(lines.concat().as_bytes())
}

type HashKey = (PathBuf, u64, Option<SystemTime>);

fn cache() -> &'static Mutex<HashMap<HashKey, String>> {
    static C: OnceLock<Mutex<HashMap<HashKey, String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hash_file(p: &Path) -> Option<String> {
    let mut f = fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// sha256 of the file, cached by (path, size, mtime). Counter of real computations for tests.
pub fn file_hash_cached(p: &Path, computed: &mut u32) -> Option<String> {
    let md = fs::metadata(p).ok()?;
    let key = (p.to_path_buf(), md.len(), md.modified().ok());
    if let Ok(c) = cache().lock() {
        if let Some(h) = c.get(&key) {
            return Some(h.clone());
        }
    }
    let h = hash_file(p)?;
    *computed += 1;
    if let Ok(mut c) = cache().lock() {
        c.insert(key, h.clone());
    }
    Some(h)
}

/// Mods and origin: running server first, otherwise configured command + `dzbs-mods.list`.
fn loaded_mods(ctl: &ServerControl) -> (Vec<String>, &'static str) {
    if let Ok(Some(args)) = servers::running_cmdline(ctl) {
        return (mods_of_args(&args), "running");
    }
    let cmd = modsdeploy::with_mods(&ctl.command, &modsdeploy::read_list(&ctl.dir));
    (mods_of_args(&cmd), "config")
}

pub fn collect(id: &MapId, m: &MapConfig) -> MapFacts {
    let Some(ctl) = &m.server else {
        return MapFacts { map: id.clone(), mods: None, game: None, origin: "config".into() };
    };
    let (names, origin) = loaded_mods(ctl);
    let mods = names.iter().map(|n| ModFact { name: n.clone(), fingerprint: fingerprint(&ctl.dir, n) }).collect();
    let game = servers::identity(ctl).ok().and_then(|(exe, _)| file_hash_cached(&exe, &mut 0));
    MapFacts { map: id.clone(), mods: Some(mods), game, origin: origin.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn cmdline_mod_and_servermod_with_quotes() {
        let a = split_cmdline(r#""C:\DayZ\DayZServer.exe" "-mod=@A;@B C" -port=2302 -servermod=@S"#);
        assert_eq!(a[0], r"C:\DayZ\DayZServer.exe");
        assert_eq!(mods_of_args(&a), s(&["@A", "@B C", "@S"]));
        assert_eq!(mods_of_args(&s(&["./x", "-mod=@A;@B;", "-servermod=@B;@C"])), s(&["@A", "@B", "@C"]));
        assert!(mods_of_args(&s(&["./x"])).is_empty());
    }

    fn mk_mod(root: &Path, name: &str, pbos: &[(&str, usize)]) {
        fs::create_dir_all(root.join(name).join("addons")).unwrap();
        for (n, len) in pbos {
            fs::write(root.join(name).join("addons").join(n), vec![7u8; *len]).unwrap();
        }
    }

    #[test]
    fn fingerprint_stable_sensitive_and_absent() {
        let d = tmpdir("facts_fp");
        mk_mod(&d, "@A", &[("a.pbo", 10), ("b.pbo", 20)]);
        mk_mod(&d, "@B", &[("b.pbo", 20), ("a.pbo", 10)]);
        mk_mod(&d, "@C", &[("a.pbo", 10), ("b.pbo", 21)]);
        let fa = fingerprint(&d, "@A");
        assert_eq!(fa, fingerprint(&d, "@A"));
        assert_eq!(fa, fingerprint(&d, "@B"), "independent of creation order");
        assert_ne!(fa, fingerprint(&d, "@C"), "a size changes");
        assert_eq!(fingerprint(&d, "@Nope"), ABSENT);
        // absolute path accepted
        assert_eq!(fingerprint(Path::new("/nonexistent"), d.join("@A").to_str().unwrap()), fa);
    }

    #[test]
    fn fingerprint_covers_pbo_content() {
        let d = tmpdir("facts_content");
        mk_mod(&d, "@A", &[("a.pbo", 10)]);
        let f1 = fingerprint(&d, "@A");
        let pbo = d.join("@A/addons/a.pbo");
        let mtime = fs::metadata(&pbo).unwrap().modified().unwrap();
        fs::write(&pbo, vec![8u8; 10]).unwrap(); // same size, different content
        fs::File::options().write(true).open(&pbo).unwrap().set_modified(mtime + std::time::Duration::from_secs(5)).unwrap(); // distinct mtime (the cache is per path, size, mtime)
        let f2 = fingerprint(&d, "@A");
        assert_ne!(f1, f2, "content changed at equal size");
        // cache: the second call on an unchanged file recomputes nothing
        let mut n = 0;
        file_hash_cached(&pbo, &mut n).unwrap();
        assert_eq!(n, 0, "already cached after fingerprint");
        assert_eq!(fingerprint(&d, "@A"), f2);
    }

    #[test]
    fn executable_hash_cached() {
        let d = tmpdir("facts_hash");
        let f = d.join("exe");
        fs::write(&f, b"abc").unwrap();
        let mut n = 0;
        let h1 = file_hash_cached(&f, &mut n).unwrap();
        let h2 = file_hash_cached(&f, &mut n).unwrap();
        assert_eq!((h1.clone(), n), (h2, 1), "second appel servi par le cache");
        assert_eq!(h1, sha256_hex(b"abc"));
        fs::write(&f, b"abcd").unwrap();
        assert_ne!(file_hash_cached(&f, &mut n).unwrap(), h1);
        assert_eq!(n, 2);
        assert!(file_hash_cached(&d.join("absent"), &mut n).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn running_server_cmdline_read_from_proc() {
        use std::os::unix::fs::symlink;
        let d = tmpdir("facts_proc");
        let (inst, proc_root) = (d.join("inst"), d.join("proc"));
        fs::create_dir_all(&inst).unwrap();
        fs::create_dir_all(proc_root.join("100")).unwrap();
        let bin = d.join("DayZServer");
        fs::write(&bin, b"x").unwrap();
        symlink(&bin, proc_root.join("100/exe")).unwrap();
        symlink(&inst, proc_root.join("100/cwd")).unwrap();
        fs::write(proc_root.join("100/cmdline"), b"/x/DayZServer\0-mod=@A;@B\0-servermod=@S\0").unwrap();
        let ctl = ServerControl { dir: inst, command: vec![bin.to_string_lossy().into_owned()], log: "l".into() };
        let a = servers::cmdline_in(&proc_root, &ctl).unwrap().unwrap();
        assert_eq!(mods_of_args(&a), s(&["@A", "@B", "@S"]));
        fs::remove_dir_all(proc_root.join("100")).unwrap();
        assert_eq!(servers::cmdline_in(&proc_root, &ctl).unwrap(), None);
    }

    #[test]
    fn stopped_server_mods_from_command_and_list() {
        let d = tmpdir("facts_cfg");
        fs::write(d.join("dzbs-mods.list"), "@CF\n@B\n").unwrap();
        let ctl = ServerControl { dir: d.clone(), command: vec!["./absent".into(), "-mod=@B;@C".into(), "-servermod=@S".into()], log: "l".into() };
        let (mods, origin) = loaded_mods(&ctl);
        assert_eq!(origin, "config");
        assert!(mods.starts_with(&s(&["@CF", "@B"])) && mods.contains(&"@C".to_owned()) && mods.contains(&"@S".to_owned()), "{mods:?}");
    }

    #[test]
    fn refusal_written_idempotently() {
        let d = tmpdir("facts_refuse");
        let uid = dzbs_core::Uid::new("abc=").unwrap();
        assert_eq!(crate::modfiles::write_refused(&d, &uid, "Livonia: mod @X absent").unwrap(), crate::fsops::FsOutcome::Done);
        assert_eq!(crate::modfiles::write_refused(&d, &uid, "Livonia: mod @X absent").unwrap(), crate::fsops::FsOutcome::AlreadyDone);
        let j = fs::read_to_string(d.join("dzbs/state/refused/abc=.json")).unwrap();
        assert_eq!(j, r#"{"reason":"Livonia: mod @X absent"}"#);
    }
}
