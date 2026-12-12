//! Admin resolution of a transfer conflict: "keep the source".
//!
//! Allowed only if the data proves it unambiguously: the source contains exactly
//! the captured character (snapshot) and the target does not, and the residence has not switched.
//! Nothing is written to any players.db: the locks are removed, the player stays on the source.

use crate::journal::{Journal, JournalError};
use crate::link::NodeLink;
use dzbs_core::protocol::{Op, Reply};
use dzbs_core::{FailReason, Tid, TransferState};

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
