//! Mod files specific to a player, transferred with their `players.db` blob.
//!
//! Layout observed on real servers:
//! - Terje: `<terje_storage>/profiles/<uid>.dat` (mandatory if it exists);
//! - Terje: `<terje_storage>/names_index/<hex nickname>` whose content is the uid (index, soft);
//! - Inedia: `<storage_N>/inedia/<module>/playerstorage/<uid without trailing '='>.bin`.
//!
//! Terje and Inedia are built in; other mods (Expansion…) are declared in
//! `[[player_files]]` (config). The file name is always built from the uid: no
//! other file is read, `*` only walks folders.

use crate::fsops::{self, FsError, FsOutcome, RelPath};
use dzbs_core::config::{MapConfig, PlayerFile, PlayerFileRoot};
use dzbs_core::protocol::{File as ExtraFile, FileRoot as Root};
use dzbs_core::Uid;
use std::path::{Path, PathBuf};

// `ExtraFile.soft`: index file; a conflict on the target does not prevent the transfer
// (reported, never overwritten).

/// Install report: soft files not installed (conflict on the target).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub soft_skipped: Vec<String>,
}

fn root_dir(map: &MapConfig, root: Root) -> Option<PathBuf> {
    match root {
        Root::Terje => map.terje_dir.clone(),
        Root::Storage => Some(map.storage_dir.clone()),
        Root::Profile => Some(map.profile_dir.clone()),
    }
}

fn list_dir(dir: &Path) -> Result<Vec<String>, FsError> {
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(FsError::Io(dir.display().to_string(), e)),
    };
    let mut out = Vec::new();
    for e in rd {
        let e = e.map_err(|e| FsError::Io(dir.display().to_string(), e))?;
        if let Some(n) = e.file_name().to_str() {
            out.push(n.to_owned());
        }
    }
    out.sort();
    Ok(out)
}

/// Does the folder `root/rel` exist, without a symbolic link on any component?
fn real_dir(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    for c in rel.split('/').filter(|c| !c.is_empty()) {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            _ => return false,
        }
    }
    true
}

/// Expands a `[[player_files]]` template into the player's relative paths. Only the last segment
/// (built from the uid) designates a file; `*` only covers existing folders.
fn expand(root: &Path, pf: &PlayerFile, uid: &Uid) -> Result<Vec<RelPath>, FsError> {
    pf.check().map_err(FsError::BadPath)?;
    let segs: Vec<&str> = pf.path.split('/').collect();
    let (last, dirs) = segs.split_last().ok_or_else(|| FsError::BadPath(pf.path.clone()))?;
    let mut prefixes = vec![String::new()];
    for seg in dirs {
        let mut next = Vec::new();
        for p in &prefixes {
            if *seg == "*" {
                if !real_dir(root, p) {
                    continue;
                }
                for name in list_dir(&root.join(p))? {
                    let rel = if p.is_empty() { name.clone() } else { format!("{p}/{name}") };
                    if RelPath::new(&rel).is_ok() && real_dir(root, &rel) {
                        next.push(rel);
                    }
                }
            } else if p.is_empty() {
                next.push((*seg).to_owned());
            } else {
                next.push(format!("{p}/{seg}"));
            }
        }
        prefixes = next;
    }
    let file = last.replace("{uid_trim}", uid.as_str().trim_end_matches('=')).replace("{uid}", uid.as_str());
    prefixes.iter().map(|p| RelPath::new(&if p.is_empty() { file.clone() } else { format!("{p}/{file}") })).collect()
}

/// Collects all of the player's mod files on a map (read-only): built-in Terje and Inedia,
/// then the `[[player_files]]` entries (without duplicates).
pub fn collect(map: &MapConfig, player_files: &[PlayerFile], uid: &Uid) -> Result<Vec<ExtraFile>, FsError> {
    let mut out = Vec::new();
    if let Some(t) = &map.terje_dir {
        let rel = RelPath::new(&format!("profiles/{uid}.dat"))?;
        if let Some(data) = fsops::read_opt(t, &rel)? {
            out.push(ExtraFile { root: Root::Terje, rel: rel.display(), data, soft: false });
        }
        for name in list_dir(&t.join("names_index"))? {
            let Ok(rel) = RelPath::new(&format!("names_index/{name}")) else { continue };
            if let Some(data) = fsops::read_opt(t, &rel)? {
                if String::from_utf8_lossy(&data).trim() == uid.as_str() {
                    out.push(ExtraFile { root: Root::Terje, rel: rel.display(), data, soft: true });
                }
            }
        }
    }
    let stem = uid.as_str().trim_end_matches('=');
    for module in list_dir(&map.storage_dir.join("inedia"))? {
        let Ok(rel) = RelPath::new(&format!("inedia/{module}/playerstorage/{stem}.bin")) else { continue };
        if let Some(data) = fsops::read_opt(&map.storage_dir, &rel)? {
            out.push(ExtraFile { root: Root::Storage, rel: rel.display(), data, soft: false });
        }
    }
    for pf in player_files {
        let root_kind = match pf.root {
            PlayerFileRoot::Profile => Root::Profile,
            PlayerFileRoot::Storage => Root::Storage,
            PlayerFileRoot::Terje => Root::Terje,
        };
        let Some(root) = root_dir(map, root_kind) else { continue };
        for rel in expand(&root, pf, uid)? {
            let name = rel.display();
            if out.iter().any(|f| f.root == root_kind && f.rel == name) {
                continue;
            }
            if let Some(data) = fsops::read_opt(&root, &rel)? {
                out.push(ExtraFile { root: root_kind, rel: name, data, soft: pf.is_soft() });
            }
        }
    }
    Ok(out)
}

/// Installs the files on the target, never overwriting different content.
/// A conflict on a mandatory file is an error; on a soft file, it is reported.
pub fn install(map: &MapConfig, files: &[ExtraFile]) -> Result<InstallReport, FsError> {
    let mut rep = InstallReport::default();
    for f in files {
        let root = root_dir(map, f.root).ok_or_else(|| FsError::BadPath(format!("root {:?} missing from the target config", f.root)))?;
        let rel = RelPath::new(&f.rel)?;
        match fsops::write_new(&root, &rel, &f.data) {
            Ok(FsOutcome::Done | FsOutcome::AlreadyDone) => {}
            Err(FsError::Conflict(_)) if f.soft => rep.soft_skipped.push(f.rel.clone()),
            Err(e) => return Err(e),
        }
    }
    Ok(rep)
}

/// Checks, without modifying anything, that each mandatory file is absent or identical to the
/// capture. To call BEFORE deleting the row: otherwise a conflict on a file would leave
/// the row deleted and the files in place.
pub fn check_removable(map: &MapConfig, files: &[ExtraFile]) -> Result<(), FsError> {
    for f in files.iter().filter(|f| !f.soft) {
        let Some(root) = root_dir(map, f.root) else { continue };
        let rel = RelPath::new(&f.rel)?;
        match fsops::read_opt(&root, &rel)? {
            Some(cur) if cur != f.data => return Err(FsError::Conflict(f.rel.clone())),
            _ => {}
        }
    }
    Ok(())
}

/// Deletes a map's files only if they are identical to the capture.
/// A soft file modified in the meantime is left in place (reported).
pub fn remove_if_same(map: &MapConfig, files: &[ExtraFile]) -> Result<InstallReport, FsError> {
    let mut rep = InstallReport::default();
    for f in files {
        let Some(root) = root_dir(map, f.root) else { continue };
        let rel = RelPath::new(&f.rel)?;
        match fsops::remove_if_same(&root, &rel, &f.data) {
            Ok(_) => {}
            Err(FsError::Conflict(_)) if f.soft => rep.soft_skipped.push(f.rel.clone()),
            Err(e) => return Err(e),
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;
    use std::fs;

    fn map(base: &Path) -> MapConfig {
        MapConfig {
            hub: false,
            mission_dir: base.join("mission"),
            storage_dir: base.join("storage_1"),
            profile_dir: base.join("profile"),
            terje_dir: Some(base.join("terje_storage")),
            ..Default::default()
        }
    }

    fn put(p: PathBuf, data: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    const UID: &str = "abcDEF-_123=";

    #[test]
    fn collects_only_the_players_files() {
        let b = tmpdir("extras-collect");
        let m = map(&b);
        put(b.join("terje_storage/profiles/abcDEF-_123=.dat"), b"terje");
        put(b.join("terje_storage/profiles/autre=.dat"), b"autre");
        put(b.join("terje_storage/names_index/4D6F69"), UID.as_bytes());
        put(b.join("terje_storage/names_index/4175747265"), b"autre=");
        put(b.join("storage_1/inedia/inediastamina/playerstorage/abcDEF-_123.bin"), b"stamina");
        put(b.join("storage_1/inedia/inediainfectedai/playerstorage/autre.bin"), b"x");
        let got = collect(&m, &[], &Uid::new(UID).unwrap()).unwrap();
        let rels: Vec<&str> = got.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["profiles/abcDEF-_123=.dat", "names_index/4D6F69", "inedia/inediastamina/playerstorage/abcDEF-_123.bin"]);
        assert_eq!(got.iter().filter(|f| f.soft).count(), 1);
    }

    #[test]
    fn install_without_overwriting_another_player() {
        let src = tmpdir("extras-src");
        let dst = tmpdir("extras-dst");
        put(src.join("terje_storage/profiles/abcDEF-_123=.dat"), b"terje");
        put(src.join("terje_storage/names_index/4D6F69"), UID.as_bytes());
        // On the target, the same nickname is already indexed for another player.
        put(dst.join("terje_storage/names_index/4D6F69"), b"autre=");
        let files = collect(&map(&src), &[], &Uid::new(UID).unwrap()).unwrap();
        let rep = install(&map(&dst), &files).unwrap();
        assert_eq!(rep.soft_skipped, ["names_index/4D6F69"]);
        assert_eq!(fs::read(dst.join("terje_storage/names_index/4D6F69")).unwrap(), b"autre=");
        assert_eq!(fs::read(dst.join("terje_storage/profiles/abcDEF-_123=.dat")).unwrap(), b"terje");
        // Replay: idempotent.
        assert_eq!(install(&map(&dst), &files).unwrap().soft_skipped.len(), 1);
    }

    #[test]
    fn conflict_on_mandatory_file_blocks() {
        let src = tmpdir("extras-src2");
        let dst = tmpdir("extras-dst2");
        put(src.join("terje_storage/profiles/abcDEF-_123=.dat"), b"neuf");
        put(dst.join("terje_storage/profiles/abcDEF-_123=.dat"), b"ancien");
        let files = collect(&map(&src), &[], &Uid::new(UID).unwrap()).unwrap();
        assert!(matches!(install(&map(&dst), &files), Err(FsError::Conflict(_))));
        assert_eq!(fs::read(dst.join("terje_storage/profiles/abcDEF-_123=.dat")).unwrap(), b"ancien");
    }

    #[test]
    fn conditional_source_deletion() {
        let src = tmpdir("extras-rm");
        put(src.join("terje_storage/profiles/abcDEF-_123=.dat"), b"terje");
        let files = collect(&map(&src), &[], &Uid::new(UID).unwrap()).unwrap();
        put(src.join("terje_storage/profiles/abcDEF-_123=.dat"), b"modifie");
        assert!(matches!(remove_if_same(&map(&src), &files), Err(FsError::Conflict(_))));
        put(src.join("terje_storage/profiles/abcDEF-_123=.dat"), b"terje");
        remove_if_same(&map(&src), &files).unwrap();
        assert!(!src.join("terje_storage/profiles/abcDEF-_123=.dat").exists());
    }

    // --- [[player_files]] ---

    fn pf(root: PlayerFileRoot, path: &str, soft: bool) -> PlayerFile {
        PlayerFile { root, path: path.into(), required: true, soft }
    }

    fn uid() -> Uid {
        Uid::new(UID).unwrap()
    }

    /// All files under `dir` (relative path, content), sorted.
    fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(base: &Path, d: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            let Ok(rd) = fs::read_dir(d) else { return };
            for e in rd {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else {
                    out.push((p.strip_prefix(base).unwrap().display().to_string(), fs::read(&p).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// Tree without the tested player's files: must stay identical byte for byte.
    fn others(dir: &Path) -> Vec<(String, Vec<u8>)> {
        tree(dir).into_iter().filter(|(p, _)| !p.contains("abcDEF-_123")).collect()
    }

    /// 3 players (the tested one + 2 others) for Expansion (profile) and two `*` modules.
    fn peuple(b: &Path, mine: bool) {
        for u in ["joueurB=", "joueurC="] {
            put(b.join(format!("profile/ExpansionMod/Quests/PlayerData/{u}.json")), format!("q-{u}").as_bytes());
            put(b.join(format!("profile/ExpansionMod/Hardline/PlayerData/{u}.json")), format!("h-{u}").as_bytes());
            put(b.join(format!("storage_1/modA/data/{}.bin", u.trim_end_matches('='))), b"a-autre");
            put(b.join(format!("storage_1/modB/data/{}.bin", u.trim_end_matches('='))), b"b-autre");
        }
        if mine {
            put(b.join("profile/ExpansionMod/Quests/PlayerData/abcDEF-_123=.json"), b"quetes");
            put(b.join("profile/ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json"), b"hardline");
            put(b.join("storage_1/modA/data/abcDEF-_123.bin"), b"A");
            put(b.join("storage_1/modB/data/abcDEF-_123.bin"), b"B");
        }
    }

    fn entrees() -> Vec<PlayerFile> {
        vec![
            pf(PlayerFileRoot::Profile, "ExpansionMod/Quests/PlayerData/{uid}.json", false),
            pf(PlayerFileRoot::Profile, "ExpansionMod/Hardline/PlayerData/{uid}.json", true),
            pf(PlayerFileRoot::Storage, "*/data/{uid_trim}.bin", false),
        ]
    }

    #[test]
    fn profile_capture_injection_suppression_rollback() {
        let (src, dst) = (tmpdir("pf-src"), tmpdir("pf-dst"));
        peuple(&src, true);
        peuple(&dst, false);
        let (o_src, o_dst) = (others(&src), others(&dst));
        let files = collect(&map(&src), &entrees(), &uid()).unwrap();
        let got: Vec<(Root, &str, bool)> = files.iter().map(|f| (f.root, f.rel.as_str(), f.soft)).collect();
        assert_eq!(
            got,
            [
                (Root::Profile, "ExpansionMod/Quests/PlayerData/abcDEF-_123=.json", false),
                (Root::Profile, "ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json", true),
                (Root::Storage, "modA/data/abcDEF-_123.bin", false),
                (Root::Storage, "modB/data/abcDEF-_123.bin", false),
            ]
        );
        // Injection on the target, then idempotent replay.
        assert_eq!(install(&map(&dst), &files).unwrap(), InstallReport::default());
        assert_eq!(install(&map(&dst), &files).unwrap(), InstallReport::default());
        assert_eq!(fs::read(dst.join("profile/ExpansionMod/Quests/PlayerData/abcDEF-_123=.json")).unwrap(), b"quetes");
        assert_eq!(fs::read(dst.join("storage_1/modB/data/abcDEF-_123.bin")).unwrap(), b"B");
        assert_eq!(others(&dst), o_dst, "autres joueurs de la cible intacts");
        // Rollback on the target: only the player's files go, idempotent replay.
        check_removable(&map(&dst), &files).unwrap();
        remove_if_same(&map(&dst), &files).unwrap();
        remove_if_same(&map(&dst), &files).unwrap();
        assert!(tree(&dst).iter().all(|(p, _)| !p.contains("abcDEF-_123")));
        assert_eq!(others(&dst), o_dst);
        // Deletion at the source after a successful trip.
        install(&map(&dst), &files).unwrap();
        check_removable(&map(&src), &files).unwrap();
        remove_if_same(&map(&src), &files).unwrap();
        assert!(tree(&src).iter().all(|(p, _)| !p.contains("abcDEF-_123")));
        assert_eq!(others(&src), o_src, "autres joueurs de la source intacts");
    }

    #[test]
    fn required_file_absent_at_source_nothing() {
        let src = tmpdir("pf-abs");
        peuple(&src, false);
        let avant = tree(&src);
        assert!(collect(&map(&src), &entrees(), &uid()).unwrap().is_empty());
        assert_eq!(tree(&src), avant);
    }

    #[test]
    fn required_conflict_blocks_soft_reported() {
        let (src, dst) = (tmpdir("pf-csrc"), tmpdir("pf-cdst"));
        peuple(&src, true);
        peuple(&dst, false);
        let files = collect(&map(&src), &entrees(), &uid()).unwrap();
        // Target: Hardline (soft) different, Quests (required) identical.
        put(dst.join("profile/ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json"), b"autre-hardline");
        put(dst.join("profile/ExpansionMod/Quests/PlayerData/abcDEF-_123=.json"), b"quetes");
        let rep = install(&map(&dst), &files).unwrap();
        assert_eq!(rep.soft_skipped, ["ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json"]);
        assert_eq!(fs::read(dst.join("profile/ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json")).unwrap(), b"autre-hardline");
        // Target: a different required file = conflict, nothing overwritten.
        put(dst.join("storage_1/modA/data/abcDEF-_123.bin"), b"different");
        assert!(matches!(install(&map(&dst), &files), Err(FsError::Conflict(_))));
        assert_eq!(fs::read(dst.join("storage_1/modA/data/abcDEF-_123.bin")).unwrap(), b"different");
        assert!(matches!(check_removable(&map(&dst), &files), Err(FsError::Conflict(_))));
        // Deletion: the modified soft file is left in place.
        let (b, _) = (tmpdir("pf-csrc2"), 0);
        peuple(&b, true);
        let f2 = collect(&map(&b), &entrees(), &uid()).unwrap();
        put(b.join("profile/ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json"), b"modifie");
        let rep = remove_if_same(&map(&b), &f2).unwrap();
        assert_eq!(rep.soft_skipped.len(), 1);
        assert_eq!(fs::read(b.join("profile/ExpansionMod/Hardline/PlayerData/abcDEF-_123=.json")).unwrap(), b"modifie");
    }

    #[test]
    fn no_duplicate_with_builtin_terje_and_inedia() {
        let b = tmpdir("pf-dup");
        put(b.join("terje_storage/profiles/abcDEF-_123=.dat"), b"terje");
        put(b.join("storage_1/inedia/inediastamina/playerstorage/abcDEF-_123.bin"), b"stamina");
        let e = [pf(PlayerFileRoot::Terje, "profiles/{uid}.dat", true), pf(PlayerFileRoot::Storage, "inedia/*/playerstorage/{uid_trim}.bin", true)];
        let got = collect(&map(&b), &e, &uid()).unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|f| !f.soft), "the built-in entry keeps its definition (mandatory)");
    }

    #[test]
    fn star_only_reads_folders_never_another_player() {
        let b = tmpdir("pf-star");
        put(b.join("storage_1/modA/data/abcDEF-_123.bin"), b"A");
        put(b.join("storage_1/modA/data/autre.bin"), b"x");
        put(b.join("storage_1/fichier_a_la_racine"), b"f");
        put(b.join("storage_1/.cache/data/abcDEF-_123.bin"), b"cache");
        // A symbolic link to a folder outside the root must not be followed.
        #[cfg(unix)]
        {
            put(b.join("dehors/data/abcDEF-_123.bin"), b"secret");
            std::os::unix::fs::symlink(b.join("dehors"), b.join("storage_1/lien")).unwrap();
        }
        let got = collect(&map(&b), &[pf(PlayerFileRoot::Storage, "*/data/{uid_trim}.bin", false)], &uid()).unwrap();
        let rels: Vec<&str> = got.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["modA/data/abcDEF-_123.bin"]);
        // An unvalidated entry (built by hand) is refused.
        for bad in ["../x/{uid}", "a/{uid}/b", "a/**/{uid}", "/abs/{uid}"] {
            assert!(collect(&map(&b), &[pf(PlayerFileRoot::Storage, bad, false)], &uid()).is_err(), "{bad}");
        }
    }

    #[test]
    fn uid_trim_and_uid_distinct() {
        let b = tmpdir("pf-trim");
        put(b.join("profile/m/abcDEF-_123.json"), b"trim");
        put(b.join("profile/m/abcDEF-_123=.json"), b"plein");
        let t = collect(&map(&b), &[pf(PlayerFileRoot::Profile, "m/{uid_trim}.json", false)], &uid()).unwrap();
        assert_eq!((t.len(), t[0].data.as_slice()), (1, b"trim".as_slice()));
        let u = collect(&map(&b), &[pf(PlayerFileRoot::Profile, "m/{uid}.json", false)], &uid()).unwrap();
        assert_eq!((u.len(), u[0].data.as_slice()), (1, b"plein".as_slice()));
    }

    #[test]
    fn terje_root_absent_from_config_ignored_at_collection_refused_at_install() {
        let b = tmpdir("pf-noterje");
        let mut m = map(&b);
        m.terje_dir = None;
        assert!(collect(&m, &[pf(PlayerFileRoot::Terje, "x/{uid}.dat", false)], &uid()).unwrap().is_empty());
        let f = ExtraFile { root: Root::Terje, rel: "x/a.dat".into(), data: vec![1], soft: false };
        assert!(install(&m, &[f]).is_err());
    }
}
