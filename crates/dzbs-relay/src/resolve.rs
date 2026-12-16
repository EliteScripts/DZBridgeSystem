//! Admin resolution of a transfer conflict: "keep the source", "keep the target", or
//! "restore the source" from the journal snapshot.
//!
//! Allowed only if the data proves it unambiguously. `keep_source` and `keep_target` write to no
//! players.db: the locks are removed. `restore_source` writes the player's own row only, through
//! the node (`WHERE UID`, other rows checked), and only when the character is on no map.

use crate::journal::{Journal, JournalError};
use crate::link::NodeLink;
use dzbs_core::protocol::{Capture, Op, Reply, Row};
use dzbs_core::{FailReason, MapId, Tid, TransferState};

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("refused: {0}")]
    Refused(String),
    #[error("node: {0}")]
    Node(String),
}

/// "Keep the target": the source no longer has a row (archived then removed by the admin) and the
/// target has one. The residence moves to the target, the locks are removed.
pub fn keep_target<L: NodeLink>(journal: &mut Journal, link: &mut L, tid: &Tid, now: i64) -> Result<String, ResolveError> {
    let t = journal.get(tid)?;
    if t.state != TransferState::Failed {
        return Err(ResolveError::Refused("the transfer is not failed".into()));
    }
    let Some(token) = t.lock_token else {
        return Ok("already resolved: no lock to remove".into());
    };
    if t.fail_reason == Some(FailReason::Conflict) {
        let op = Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() };
        match link.call(None, None, op) {
            Ok(Reply::Inspect { source: None, target: Some(_), .. }) => {}
            Ok(Reply::Inspect { .. }) => return Err(ResolveError::Refused("required: no row on the source, one row on the target".into())),
            Ok(other) => return Err(ResolveError::Node(format!("unexpected reply: {other:?}"))),
            Err(e) => return Err(ResolveError::Node(e.to_string())),
        }
        journal.set_home(&t.uid, Some(&t.target), now, &format!("admin: keep the target of transfer {tid}"))?;
        journal.resolve_keep_source(tid, now, "admin: target kept, source removed")?;
    } else if t.fail_reason != Some(FailReason::RolledBack) {
        return Err(ResolveError::Refused("unexpected failure state".into()));
    }
    let maps = vec![t.source.clone(), t.target.clone()];
    match link.call(Some(tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
        Ok(Reply::Done { .. }) => {
            journal.clear_token(tid)?;
            Ok(format!("resolved: {} keeps their character on {}, locks released", t.uid, t.target))
        }
        Ok(other) => Err(ResolveError::Node(format!("lock removal: {other:?} (rerun the command)"))),
        Err(e) => Err(ResolveError::Node(format!("lock removal: {e} (rerun the command)"))),
    }
}

pub fn keep_source<L: NodeLink>(journal: &mut Journal, link: &mut L, tid: &Tid, now: i64) -> Result<String, ResolveError> {
    let t = journal.get(tid)?;
    let refuse = |m: &str| Err(ResolveError::Refused(m.to_owned()));
    if t.state != TransferState::Failed {
        return refuse("the transfer is not failed");
    }
    let Some(token) = t.lock_token else {
        return Ok("already resolved: no lock to remove".into());
    };
    if t.fail_reason == Some(FailReason::Conflict) {
        if journal.home(&t.uid)?.and_then(|h| h.map).as_ref() == Some(&t.target) {
            return refuse("the residence has already switched to the target (injection done)");
        }
        let want = dzbs_core::sha256_hex(&journal.snapshot(tid)?.blob);
        let op = Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() };
        let (source, target) = match link.call(None, None, op) {
            Ok(Reply::Inspect { source, target, .. }) => (source, target),
            Ok(other) => return Err(ResolveError::Node(format!("unexpected reply: {other:?}"))),
            Err(e) => return Err(ResolveError::Node(e.to_string())),
        };
        if source.as_ref().map(|d| d.sha256.as_str()) != Some(want.as_str()) {
            return refuse("the source no longer contains exactly the captured character");
        }
        if target.as_ref().is_some_and(|d| d.sha256 == want) {
            return refuse("the target also contains the captured character (copy made): case not handled here");
        }
        journal.resolve_keep_source(tid, now, "source intact, target without a copy")?;
    } else if t.fail_reason != Some(FailReason::RolledBack) {
        return refuse("unexpected failure state");
    }
    let maps = vec![t.source.clone(), t.target.clone()];
    match link.call(Some(tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
        Ok(Reply::Done { .. }) => {
            journal.clear_token(tid)?;
            Ok(format!("resolved: {} stays on {}, locks released", t.uid, t.source))
        }
        Ok(other) => Err(ResolveError::Node(format!("lock removal: {other:?} (rerun the command)"))),
        Err(e) => Err(ResolveError::Node(format!("lock removal: {e} (rerun the command)"))),
    }
}

/// "Restore the source": the character is absent from BOTH maps (conflict raised by the engine).
/// The snapshot taken at capture (row + mod files) is written back to the source, then the
/// transfer is closed as for `keep_source`. Without `write`, checks everything and changes nothing.
/// Rerunnable: a source already holding exactly the snapshot row is completed (missing mod files).
pub fn restore_source<L: NodeLink>(journal: &mut Journal, link: &mut L, maps: &[MapId], tid: &Tid, now: i64, write: bool) -> Result<String, ResolveError> {
    let t = journal.get(tid)?;
    let refuse = |m: &str| Err(ResolveError::Refused(m.to_owned()));
    if t.state != TransferState::Failed || t.fail_reason != Some(FailReason::Conflict) {
        return refuse("only a transfer in conflict can be restored");
    }
    let Some(token) = t.lock_token else {
        return refuse("no lock held: the maps are not protected, restoration refused");
    };
    if journal.home(&t.uid)?.and_then(|h| h.map).as_ref() == Some(&t.target) {
        return refuse("the residence has already switched to the target (injection done)");
    }
    let snap = journal.snapshot(tid)?;
    let want = dzbs_core::sha256_hex(&snap.blob);
    let inspect = |link: &mut L| match link.call(None, None, Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() }) {
        Ok(Reply::Inspect { source, target, .. }) => Ok((source, target)),
        Ok(other) => Err(ResolveError::Node(format!("unexpected reply: {other:?}"))),
        Err(e) => Err(ResolveError::Node(e.to_string())),
    };
    let (source, target) = inspect(link)?;
    if target.is_some() {
        return refuse("the target has a row for this player: restoration refused");
    }
    // Every other map of the cluster too: a row anywhere else means the character is not lost.
    let others: Vec<MapId> = maps.iter().filter(|m| **m != t.source && **m != t.target).cloned().collect();
    if !others.is_empty() {
        let rows = match link.call(None, None, Op::Probe { uid: t.uid.clone(), maps: others.clone() }) {
            Ok(Reply::Probe { rows }) => rows,
            Ok(other) => return Err(ResolveError::Node(format!("unexpected reply: {other:?}"))),
            Err(e) => return Err(ResolveError::Node(e.to_string())),
        };
        if !rows.iter().map(|r| &r.map).eq(others.iter()) {
            return Err(ResolveError::Node("incomplete probe of the other maps".into()));
        }
        if let Some(r) = rows.iter().find(|r| r.row.is_some()) {
            return refuse(&format!("{} has a row for this player: restoration refused", r.map));
        }
    }
    let restored = match &source {
        None => false,
        Some(d) if d.sha256 == want => true,
        Some(_) => return refuse("the source has another row for this player: restoration refused"),
    };
    if !write {
        let what = if restored { "snapshot row already on the source, mod files would be checked and completed" } else { "snapshot would be written back to the source" };
        return Ok(format!("dry run: {what} ({} on {}, {} bytes, {} files, sha256 {want}); rerun with --write", t.uid, t.source, snap.blob.len(), snap.files.len()));
    }
    // Always replayed, even when the row is already there: the node's Inject is idempotent and also
    // writes back a missing mod file (a mandatory file with other content is a refusal).
    let capture = Capture { row: Row { alive: true, data: snap.blob.clone() }, files: crate::engine::decode_files(&snap.files)? };
    let skipped = match link.call(Some(tid), Some(token), Op::Inject { uid: t.uid.clone(), map: t.source.clone(), capture, arrival: None }) {
        Ok(Reply::Done { soft_skipped, .. }) => soft_skipped,
        Ok(other) => return Err(ResolveError::Node(format!("restoration: {other:?} (rerun the command)"))),
        Err(e) => return Err(ResolveError::Node(format!("restoration: {e} (rerun the command)"))),
    };
    // Proof by observation before touching the journal.
    match inspect(link)? {
        (Some(d), None) if d.sha256 == want => {}
        _ => return Err(ResolveError::Node("source not holding the snapshot after writing (rerun the command)".into())),
    }
    let note = if skipped.is_empty() { String::new() } else { format!("; soft files left as found (conflict): {}", skipped.join(", ")) };
    journal.resolve_keep_source(tid, now, &format!("snapshot restored to the source (sha256 {want}){note}"))?;
    let maps = vec![t.source.clone(), t.target.clone()];
    match link.call(Some(tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
        Ok(Reply::Done { .. }) => {
            journal.clear_token(tid)?;
            Ok(format!("restored: {} is back on {} (snapshot), locks released{note}", t.uid, t.source))
        }
        Ok(other) => Err(ResolveError::Node(format!("lock removal: {other:?} (rerun `resolve --keep-source`)"))),
        Err(e) => Err(ResolveError::Node(format!("lock removal: {e} (rerun `resolve --keep-source`)"))),
    }
}
