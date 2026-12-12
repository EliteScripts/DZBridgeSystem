//! Exchange files with the mod, under `<profile_dir>/dzbs/`:
//! - `state/locks/<uid>.json`    : transfer lock {tid, token}, read by the mod to refuse the connection;
//! - `state/arrivals/<uid>.json` : arrival gate {tid, gate, x, y, z}, written last by Inject;
//! - `state/homes/<uid>.json`    : player's residence map {rev, map_id, ip, port, name, conflict};
//! - `refused/<uid>.json`  : compliance refusal {reason}, consumed by the mod (cancels the departure);
//! - `outbox/*.json`       : requests and acks dropped by the mod (UNTRUSTED data).

use crate::fsops::{self, FsError, FsOutcome, RelPath};
use dzbs_core::protocol::Arrival;
use dzbs_core::{Tid, Uid};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Max size of an outbox file.
pub const MAX_OUTBOX_FILE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub tid: Tid,
    pub token: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArrivalFile {
    pub tid: Tid,
    pub gate: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Residence marker read by the mod at connection. `conflict`: character on several maps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeFile {
    pub rev: i64,
    /// `map_id` and not `map`: `map` is a reserved type name in Enforce Script.
    pub map_id: String,
    pub ip: String,
    pub port: u16,
    pub name: String,
    pub conflict: bool,
}

/// Writes the marker, unless the one in place is more recent (higher `rev`): delayed
/// or replayed publication. Same `rev` and different content: inconsistency, refused.
pub fn write_home(profile_dir: &Path, uid: &Uid, home: &HomeFile) -> Result<FsOutcome, ModError> {
    if let Some(cur) = read_home(profile_dir, uid)? {
        if cur.rev > home.rev || (cur.rev == home.rev && &cur != home) {
            return Err(ModError::StaleToken);
        }
    }
    Ok(fsops::write_replace(&base(profile_dir), &rel("homes", uid)?, &to_json(home)?)?)
}

/// Removes the marker (absent: already done).
pub fn remove_home(profile_dir: &Path, uid: &Uid) -> Result<FsOutcome, ModError> {
    let r = rel("homes", uid)?;
    match fsops::read_opt(&base(profile_dir), &r)? {
        None => Ok(FsOutcome::AlreadyDone),
        Some(b) => Ok(fsops::remove_if_same(&base(profile_dir), &r, &b)?),
    }
}

pub fn read_home(profile_dir: &Path, uid: &Uid) -> Result<Option<HomeFile>, ModError> {
    match fsops::read_opt(&base(profile_dir), &rel("homes", uid)?)? {
        None => Ok(None),
        Some(b) => serde_json::from_slice(&b).map(Some).map_err(|e| ModError::Parse(e.to_string())),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ModError {
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("unreadable mod file: {0}")]
    Parse(String),
    #[error("stale token: lock held by a more recent transfer")]
    StaleToken,
    #[error("lock missing or held by another transfer")]
    NotFenced,
}

pub fn base(profile_dir: &Path) -> PathBuf {
    profile_dir.join("dzbs")
}

fn rel(kind: &str, uid: &Uid) -> Result<RelPath, FsError> {
    RelPath::new(&format!("state/{kind}/{uid}.json"))
}

fn to_json<T: Serialize>(v: &T) -> Result<Vec<u8>, ModError> {
    serde_json::to_vec(v).map_err(|e| ModError::Parse(e.to_string()))
}

pub fn read_lock(profile_dir: &Path, uid: &Uid) -> Result<Option<LockFile>, ModError> {
    match fsops::read_opt(&base(profile_dir), &rel("locks", uid)?)? {
        None => Ok(None),
        Some(b) => serde_json::from_slice(&b).map(Some).map_err(|e| ModError::Parse(e.to_string())),
    }
}

/// Places or renews the lock. Refused if a strictly more recent token is in place.
pub fn lock(profile_dir: &Path, uid: &Uid, tid: &Tid, token: u64) -> Result<FsOutcome, ModError> {
    if let Some(cur) = read_lock(profile_dir, uid)? {
        if cur.token > token || (cur.token == token && &cur.tid != tid) {
            return Err(ModError::StaleToken);
        }
    }
    let data = to_json(&LockFile { tid: tid.clone(), token })?;
    Ok(fsops::write_replace(&base(profile_dir), &rel("locks", uid)?, &data)?)
}

/// Compliance refusal: `refused/<uid>.json` = {"reason": "..."}, read then deleted by the mod.
pub fn write_refused(profile_dir: &Path, uid: &Uid, reason: &str) -> Result<FsOutcome, ModError> {
    #[derive(Serialize)]
    struct RefusedFile<'a> {
        reason: &'a str,
    }
    let data = to_json(&RefusedFile { reason })?;
    Ok(fsops::write_replace(&base(profile_dir), &rel("refused", uid)?, &data)?)
}

/// Occupancy of the opposite gate: `state/occupancy/<gate>.json` = {"count":N,"utc":…}, replaced
/// atomically (temporary write then rename); read by the mod, old data = unknown.
pub fn write_occupancy(profile_dir: &Path, gate: &dzbs_core::GateId, count: u32) -> Result<FsOutcome, ModError> {
    let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    write_occupancy_at(profile_dir, gate, count, utc)
}

fn write_occupancy_at(profile_dir: &Path, gate: &dzbs_core::GateId, count: u32, utc: u64) -> Result<FsOutcome, ModError> {
    #[derive(Serialize)]
    struct OccFile {
        count: u32,
        utc: u64,
    }
    let data = to_json(&OccFile { count, utc })?;
    let r = RelPath::new(&format!("state/occupancy/{gate}.json"))?;
    // The timestamp changes on every write: never "already done", the mod judges the age.
    fsops::write_replace(&base(profile_dir), &r, &data)?;
    Ok(FsOutcome::Done)
}

/// Checks that the lock in place is exactly ours (fencing) before any mutation.
pub fn check_fence(profile_dir: &Path, uid: &Uid, tid: &Tid, token: u64) -> Result<(), ModError> {
    match read_lock(profile_dir, uid)? {
        Some(cur) if &cur.tid == tid && cur.token == token => Ok(()),
        Some(cur) if cur.token > token => Err(ModError::StaleToken),
        _ => Err(ModError::NotFenced),
    }
}

/// Removes the lock if it is ours; absent → already done.
pub fn unlock(profile_dir: &Path, uid: &Uid, tid: &Tid, token: u64) -> Result<FsOutcome, ModError> {
    let r = rel("locks", uid)?;
    match fsops::read_opt(&base(profile_dir), &r)? {
        None => Ok(FsOutcome::AlreadyDone),
        Some(b) => {
            let cur: LockFile = serde_json::from_slice(&b).map_err(|e| ModError::Parse(e.to_string()))?;
            if &cur.tid != tid || cur.token != token {
                return Err(ModError::NotFenced);
            }
            Ok(fsops::remove_if_same(&base(profile_dir), &r, &b)?)
        }
    }
}

pub fn arrival_bytes(tid: &Tid, a: &Arrival) -> Result<Vec<u8>, ModError> {
    let [x, y, z] = a.position;
    to_json(&ArrivalFile { tid: tid.clone(), gate: a.gate.to_string(), x, y, z })
}

/// Writes the arrival order. A different order already present (another transfer) is a conflict.
pub fn write_arrival(profile_dir: &Path, uid: &Uid, tid: &Tid, a: &Arrival) -> Result<FsOutcome, ModError> {
    Ok(fsops::write_new(&base(profile_dir), &rel("arrivals", uid)?, &arrival_bytes(tid, a)?)?)
}

pub fn arrival_present(profile_dir: &Path, uid: &Uid) -> Result<bool, ModError> {
    Ok(fsops::read_opt(&base(profile_dir), &rel("arrivals", uid)?)?.is_some())
}

/// Removes the arrival order if it belongs to transfer `tid` (without knowing the gate).
/// Absent → already done; another transfer's order → refused.
pub fn remove_arrival_of(profile_dir: &Path, uid: &Uid, tid: &Tid) -> Result<FsOutcome, ModError> {
    let r = rel("arrivals", uid)?;
    match fsops::read_opt(&base(profile_dir), &r)? {
        None => Ok(FsOutcome::AlreadyDone),
        Some(b) => {
            let cur: ArrivalFile = serde_json::from_slice(&b).map_err(|e| ModError::Parse(e.to_string()))?;
            if &cur.tid != tid {
                return Err(ModError::NotFenced);
            }
            Ok(fsops::remove_if_same(&base(profile_dir), &r, &b)?)
        }
    }
}

/// True if the outbox contains transfer `tid`'s arrival ack for `uid`.
/// The mod writes it BEFORE removing the arrival order, and the relay only acknowledges it by closing.
pub fn arrived_pending(profile_dir: &Path, uid: &Uid, tid: &Tid) -> Result<bool, ModError> {
    #[derive(Deserialize)]
    struct Arrived {
        uid: String,
        tid: String,
    }
    for (name, data) in list_outbox(profile_dir)? {
        if !name.starts_with("arrived_") {
            continue;
        }
        if let Ok(a) = serde_json::from_slice::<Arrived>(&data) {
            if a.uid == uid.as_str() && a.tid == tid.as_str() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Lists the `*.json` files of the outbox (raw content, validated afterwards by the relay).
pub fn list_outbox(profile_dir: &Path) -> Result<Vec<(String, Vec<u8>)>, ModError> {
    let dir = base(profile_dir).join("state/outbox");
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(FsError::Io(dir.display().to_string(), e).into()),
    };
    let mut out = Vec::new();
    for e in rd {
        let e = e.map_err(|e| FsError::Io(dir.display().to_string(), e))?;
        let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
        if !name.ends_with(".json") {
            continue;
        }
        let Ok(r) = RelPath::new(&format!("state/outbox/{name}")) else { continue };
        match fsops::read_opt(&base(profile_dir), &r) {
            Ok(Some(b)) if b.len() <= MAX_OUTBOX_FILE => out.push((name, b)),
            // Link, special file or too large: ignored (untrusted data).
            Ok(_) | Err(FsError::NotRegular(_) | FsError::TooBig(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    out.sort();
    Ok(out)
}

/// Deletes a processed outbox file (name validated).
pub fn ack(profile_dir: &Path, name: &str) -> Result<FsOutcome, ModError> {
    if !name.ends_with(".json") || name.contains('/') {
        return Err(FsError::BadPath(name.to_owned()).into());
    }
    let r = RelPath::new(&format!("state/outbox/{name}"))?;
    match fsops::read_opt(&base(profile_dir), &r)? {
        None => Ok(FsOutcome::AlreadyDone),
        Some(b) => Ok(fsops::remove_if_same(&base(profile_dir), &r, &b)?),
    }
}

/// Relay heartbeat: `dzbs/relay_alive.json` = {"utc": <epoch seconds>}. Read by the mod to know
/// whether the relay answers (unknown player: HELLO only if the heartbeat is recent).
pub const RELAY_ALIVE: &str = "dzbs/relay_alive.json";
/// Minimum gap between two heartbeat writes for the same map.
pub const BEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

static BEATS: std::sync::Mutex<Vec<(PathBuf, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());

/// Writes the heartbeat at most every `BEAT_EVERY` per profile folder. Returns true if written.
/// Write failure: warning, never an error (does not make `Poll` fail).
pub fn beat(profile_dir: &Path) -> bool {
    let now = std::time::Instant::now();
    let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    beat_at(profile_dir, now, utc)
}

fn beat_at(profile_dir: &Path, now: std::time::Instant, utc: u64) -> bool {
    {
        let mut beats = BEATS.lock().unwrap_or_else(|e| e.into_inner());
        match beats.iter_mut().find(|(p, _)| p == profile_dir) {
            Some((_, last)) if now.saturating_duration_since(*last) < BEAT_EVERY => return false,
            Some((_, last)) => *last = now,
            None => beats.push((profile_dir.to_path_buf(), now)),
        }
    }
    let data = format!("{{\"utc\":{utc}}}\n");
    let res = RelPath::new(RELAY_ALIVE).and_then(|rel| fsops::write_replace(profile_dir, &rel, data.as_bytes()));
    match res {
        Ok(_) => true,
        Err(e) => {
            eprintln!("dzbs-node: warning, relay heartbeat not written ({}): {e}", profile_dir.display());
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;
    use dzbs_core::GateId;

    fn uid() -> Uid {
        Uid::new("joueur=").unwrap()
    }

    #[test]
    fn occupancy_written_atomically_without_touching_other_files() {
        let p = tmpdir("mod-occ");
        let g = GateId::new("liv_to_cher").unwrap();
        lock(&p, &uid(), &Tid::from_bytes([1; 16]), 1).unwrap();
        let avant = fsops::read_opt(&base(&p), &RelPath::new("state/locks/joueur=.json").unwrap()).unwrap();
        write_occupancy_at(&p, &g, 2, 1000).unwrap();
        let f = base(&p).join("state/occupancy/liv_to_cher.json");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"count\":2,\"utc\":1000}");
        write_occupancy_at(&p, &g, 0, 1010).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"count\":0,\"utc\":1010}");
        // No temporary file lingers, and the lock is intact.
        let n = std::fs::read_dir(f.parent().unwrap()).unwrap().count();
        assert_eq!(n, 1);
        assert_eq!(fsops::read_opt(&base(&p), &RelPath::new("state/locks/joueur=.json").unwrap()).unwrap(), avant);
    }

    #[test]
    fn lock_with_increasing_token() {
        let p = tmpdir("mod-lock");
        let (t1, t2) = (Tid::from_bytes([1; 16]), Tid::from_bytes([2; 16]));
        lock(&p, &uid(), &t1, 5).unwrap();
        check_fence(&p, &uid(), &t1, 5).unwrap();
        assert!(matches!(check_fence(&p, &uid(), &t2, 5), Err(ModError::NotFenced)));
        // An older transfer cannot take over.
        assert!(matches!(lock(&p, &uid(), &t2, 4), Err(ModError::StaleToken)));
        assert!(matches!(lock(&p, &uid(), &t2, 5), Err(ModError::StaleToken)));
        // A more recent one can.
        lock(&p, &uid(), &t2, 6).unwrap();
        assert!(matches!(check_fence(&p, &uid(), &t1, 5), Err(ModError::StaleToken)));
        assert!(matches!(unlock(&p, &uid(), &t1, 5), Err(ModError::NotFenced)));
        assert_eq!(unlock(&p, &uid(), &t2, 6).unwrap(), FsOutcome::Done);
        assert_eq!(unlock(&p, &uid(), &t2, 6).unwrap(), FsOutcome::AlreadyDone);
    }

    #[test]
    fn single_arrival_per_transfer() {
        let p = tmpdir("mod-arr");
        let a = Arrival { gate: GateId::new("l_to_c").unwrap(), position: [1.0, 2.0, 3.0] };
        let (t1, t2) = (Tid::from_bytes([1; 16]), Tid::from_bytes([2; 16]));
        assert_eq!(write_arrival(&p, &uid(), &t1, &a).unwrap(), FsOutcome::Done);
        assert_eq!(write_arrival(&p, &uid(), &t1, &a).unwrap(), FsOutcome::AlreadyDone);
        assert!(write_arrival(&p, &uid(), &t2, &a).is_err());
        assert!(remove_arrival_of(&p, &uid(), &t2).is_err());
        assert!(arrival_present(&p, &uid()).unwrap());
        remove_arrival_of(&p, &uid(), &t1).unwrap();
        assert!(!arrival_present(&p, &uid()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn outbox_filtered_and_ack() {
        let p = tmpdir("mod-outbox");
        let o = base(&p).join("state/outbox");
        std::fs::create_dir_all(&o).unwrap();
        std::fs::write(o.join("req_a.json"), b"{}").unwrap();
        std::fs::write(o.join("note.txt"), b"x").unwrap();
        std::fs::write(o.join("gros.json"), vec![b' '; MAX_OUTBOX_FILE + 1]).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", o.join("lien.json")).unwrap();
        let l = list_outbox(&p).unwrap();
        assert_eq!(l, vec![("req_a.json".to_string(), b"{}".to_vec())]);
        assert!(ack(&p, "../x.json").is_err());
        assert_eq!(ack(&p, "req_a.json").unwrap(), FsOutcome::Done);
        assert!(list_outbox(&p).unwrap().is_empty());
    }

    #[test]
    fn heartbeat_written_and_limited_to_10_s() {
        let d = tmpdir("beat");
        let t0 = std::time::Instant::now();
        assert!(beat_at(&d, t0, 1_700_000_000));
        let txt = std::fs::read_to_string(d.join(RELAY_ALIVE)).unwrap();
        assert_eq!(txt.trim(), r#"{"utc":1700000000}"#);
        // Less than 10 s later: nothing written.
        assert!(!beat_at(&d, t0 + std::time::Duration::from_secs(9), 1_700_000_009));
        assert!(std::fs::read_to_string(d.join(RELAY_ALIVE)).unwrap().contains("1700000000"));
        // From 10 s: rewritten.
        assert!(beat_at(&d, t0 + BEAT_EVERY, 1_700_000_010));
        assert!(std::fs::read_to_string(d.join(RELAY_ALIVE)).unwrap().contains("1700000010"));
    }

    #[test]
    fn failing_heartbeat_does_not_panic() {
        let d = tmpdir("beat_ko");
        // `dzbs` is a file: the folder cannot be created -> warning, false.
        std::fs::write(d.join("dzbs"), b"x").unwrap();
        assert!(!beat_at(&d, std::time::Instant::now(), 1));
    }
}
