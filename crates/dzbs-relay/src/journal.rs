//! Durable transfer journal (SQLite, WAL, synchronous=FULL).
//! Every state change is a compare-and-set in an IMMEDIATE transaction,
//! accompanied by an `events` row. Time is passed as a parameter (testable).

use dzbs_core::{FailReason, MapId, Tid, TransferState, Uid};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, TransactionBehavior};
use std::path::Path;

/// Versioned migrations, applied in order; the current version is `PRAGMA user_version`.
const MIGRATIONS: &[(u32, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_saved_at.sql")),
    (3, include_str!("../migrations/0003_homes.sql")),
];

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("a transfer is already active for this player")]
    AlreadyActive,
    #[error("unknown transfer")]
    NotFound,
    #[error("expected state {expected:?}, found {found:?}")]
    StateMismatch { expected: TransferState, found: TransferState },
    #[error("transition interdite {0:?} -> {1:?}")]
    IllegalTransition(TransferState, TransferState),
    #[error("stale or missing lock token")]
    StaleToken,
    #[error("corrupt database: {0}")]
    Corrupt(String),
    #[error("capture refused: disconnect save not confirmed by the mod")]
    NotSaved,
    #[error("schema version {0} newer than this binary")]
    SchemaTooNew(u32),
}

/// One line of the append-only trip history (states as stored).
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub tid: String,
    pub at: i64,
    pub from: Option<String>,
    pub to: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub tid: Tid,
    pub uid: Uid,
    pub source: MapId,
    pub target: MapId,
    pub state: TransferState,
    pub fail_reason: Option<FailReason>,
    pub lock_token: Option<u64>,
    pub lock_expires_at: Option<i64>,
    /// Disconnect-save ack received from the mod (condition for capture).
    pub saved_at: Option<i64>,
    pub created_at: i64,
}

/// Data captured at the source: `players.db` blob + mod files (logical name → content).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub blob: Vec<u8>,
    pub files: Vec<(String, Vec<u8>)>,
}

/// A player's residence map. `map = None`: conflict, admin decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    pub uid: Uid,
    pub map: Option<MapId>,
    pub rev: i64,
    pub published: bool,
}

pub struct Journal {
    conn: Connection,
}

fn reason_str(r: FailReason) -> &'static str {
    match r {
        FailReason::Rejected => "Rejected",
        FailReason::RolledBack => "RolledBack",
        FailReason::Conflict => "Conflict",
    }
}

fn reason_parse(s: &str) -> Option<FailReason> {
    Some(match s {
        "Rejected" => FailReason::Rejected,
        "RolledBack" => FailReason::RolledBack,
        "Conflict" => FailReason::Conflict,
        _ => return None,
    })
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self, JournalError> {
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, JournalError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, JournalError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Switching a fresh database to WAL takes an exclusive lock and SQLite answers BUSY at
        // once, without the busy handler, when another process opens it at the same time (relay
        // and dashboard at first boot): retry for up to 5 s. WAL then persists in the file.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match conn.pragma_update(None, "journal_mode", "WAL") {
                Ok(()) => break,
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        }
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut j = Journal { conn };
        j.migrate()?;
        Ok(j)
    }

    fn migrate(&mut self) -> Result<(), JournalError> {
        let current: u32 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let latest = MIGRATIONS.last().map(|m| m.0).unwrap_or(0);
        if current > latest {
            return Err(JournalError::SchemaTooNew(current));
        }
        for (version, sql) in MIGRATIONS.iter().filter(|m| m.0 > current) {
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Exclusive)?;
            // Read again under the exclusive lock: another process opening the same journal may
            // have applied this step since the read above.
            let now: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
            if now >= *version {
                continue; // tx dropped: rollback of an empty transaction
            }
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// New request in `Pending`. Refused if the player already has a live transfer.
    pub fn create(&mut self, tid: &Tid, uid: &Uid, source: &MapId, target: &MapId, now: i64) -> Result<(), JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let res = tx.execute(
            "INSERT INTO transfers (tid, uid, source, target, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'Pending', ?5, ?5)",
            params![tid.as_str(), uid.as_str(), source.as_str(), target.as_str(), now],
        );
        match res {
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation => {
                return Err(JournalError::AlreadyActive)
            }
            r => {
                r?;
            }
        }
        insert_event(&tx, tid, None, TransferState::Pending, now, "request received")?;
        tx.commit()?;
        Ok(())
    }

    pub fn get(&self, tid: &Tid) -> Result<Transfer, JournalError> {
        self.conn
            .query_row(
                "SELECT tid, uid, source, target, state, fail_reason, lock_token, lock_expires_at, saved_at, created_at
                 FROM transfers WHERE tid = ?1",
                params![tid.as_str()],
                row_raw,
            )
            .optional()?
            .ok_or(JournalError::NotFound)
            .and_then(decode)
    }

    /// Transfers to resume at startup: unfinished, or in conflict.
    pub fn live(&self) -> Result<Vec<Transfer>, JournalError> {
        let mut st = self.conn.prepare(
            "SELECT tid, uid, source, target, state, fail_reason, lock_token, lock_expires_at, saved_at, created_at
             FROM transfers WHERE state NOT IN ('Completed','Failed') OR fail_reason = 'Conflict'
             ORDER BY created_at",
        )?;
        let rows = st.query_map([], row_raw)?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode).collect()
    }

    pub fn home(&self, uid: &Uid) -> Result<Option<Home>, JournalError> {
        let raw = self
            .conn
            .query_row(
                "SELECT uid, map, rev, published_rev FROM homes WHERE uid = ?1",
                params![uid.as_str()],
                home_raw,
            )
            .optional()?;
        raw.map(decode_home).transpose()
    }

    /// Sets the residence map (`None`: conflict). New revision, to be republished.
    /// Unchanged if the map is already this one: returns false.
    pub fn set_home(&mut self, uid: &Uid, map: Option<&MapId>, now: i64, detail: &str) -> Result<bool, JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur: Option<Option<String>> =
            tx.query_row("SELECT map FROM homes WHERE uid = ?1", params![uid.as_str()], |r| r.get(0)).optional()?;
        let map_s = map.map(MapId::as_str);
        if cur.as_ref().map(Option::as_deref) == Some(map_s) {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO homes (uid, map, rev, published_rev, updated_at) VALUES (?1, ?2, 1, NULL, ?3)
             ON CONFLICT (uid) DO UPDATE SET map = excluded.map, rev = rev + 1, updated_at = excluded.updated_at",
            params![uid.as_str(), map_s, now],
        )?;
        tx.execute(
            "INSERT INTO home_events (uid, at, map, detail) VALUES (?1, ?2, ?3, ?4)",
            params![uid.as_str(), now, map_s, detail],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Forgets the residence (admin, after the characters are deleted): the player will be treated as
    /// unknown at their next connection. The markers must have been removed BEFORE.
    pub fn forget_home(&mut self, uid: &Uid, now: i64, detail: &str) -> Result<bool, JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute("DELETE FROM homes WHERE uid = ?1", params![uid.as_str()])?;
        if n == 1 {
            tx.execute(
                "INSERT INTO home_events (uid, at, map, detail) VALUES (?1, ?2, NULL, ?3)",
                params![uid.as_str(), now, format!("forgotten: {detail}")],
            )?;
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// Marks revision `rev` as copied into the markers (no effect if a more
    /// recent revision already exists).
    pub fn mark_home_published(&mut self, uid: &Uid, rev: i64) -> Result<(), JournalError> {
        self.conn.execute(
            "UPDATE homes SET published_rev = ?2 WHERE uid = ?1 AND rev = ?2",
            params![uid.as_str(), rev],
        )?;
        Ok(())
    }

    /// Every known residence (audit).
    pub fn homes(&self) -> Result<Vec<Home>, JournalError> {
        let mut st = self.conn.prepare("SELECT uid, map, rev, published_rev FROM homes ORDER BY uid")?;
        let rows = st.query_map([], home_raw)?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_home).collect()
    }

    /// Residences whose markers are to be (re)published.
    pub fn unpublished_homes(&self) -> Result<Vec<Home>, JournalError> {
        let mut st = self.conn.prepare(
            "SELECT uid, map, rev, published_rev FROM homes
             WHERE published_rev IS NULL OR published_rev < rev ORDER BY updated_at",
        )?;
        let rows = st.query_map([], home_raw)?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_home).collect()
    }

    /// Pending -> Locked: assigns a strictly increasing fencing token.
    pub fn lock(&mut self, tid: &Tid, ttl_secs: u64, now: i64) -> Result<u64, JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = current_state(&tx, tid)?;
        check_cas(cur, TransferState::Pending, TransferState::Locked)?;
        let token: i64 = tx.query_row("UPDATE fencing SET next = next + 1 WHERE id = 1 RETURNING next - 1", [], |r| r.get(0))?;
        let ttl = i64::try_from(ttl_secs).map_err(|_| JournalError::Corrupt("ttl too large".into()))?;
        tx.execute(
            "UPDATE transfers SET state = 'Locked', lock_token = ?2, lock_expires_at = ?3, updated_at = ?4 WHERE tid = ?1",
            params![tid.as_str(), token, now + ttl, now],
        )?;
        insert_event(&tx, tid, Some(cur), TransferState::Locked, now, &format!("jeton {token}"))?;
        tx.commit()?;
        u64::try_from(token).map_err(|_| JournalError::Corrupt("negative token".into()))
    }

    /// Extends the lock. Refused if the token does not match (lock taken over elsewhere).
    pub fn renew(&mut self, tid: &Tid, token: u64, ttl_secs: u64, now: i64) -> Result<(), JournalError> {
        let ttl = i64::try_from(ttl_secs).map_err(|_| JournalError::Corrupt("ttl too large".into()))?;
        let tok = i64::try_from(token).map_err(|_| JournalError::StaleToken)?;
        let n = self.conn.execute(
            "UPDATE transfers SET lock_expires_at = ?3, updated_at = ?4
             WHERE tid = ?1 AND lock_token = ?2 AND (state NOT IN ('Completed','Failed') OR fail_reason = 'Conflict')",
            params![tid.as_str(), tok, now + ttl, now],
        )?;
        if n == 1 { Ok(()) } else { Err(JournalError::StaleToken) }
    }

    /// Records the mod's save ack (only once, in Locked state only).
    /// Returns false if the ack is ignored (already received, or different state).
    pub fn mark_saved(&mut self, tid: &Tid, now: i64) -> Result<bool, JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE transfers SET saved_at = ?2, updated_at = ?2 WHERE tid = ?1 AND state = 'Locked' AND saved_at IS NULL",
            params![tid.as_str(), now],
        )?;
        if n == 1 {
            insert_event(&tx, tid, Some(TransferState::Locked), TransferState::Locked, now, "disconnect save confirmed")?;
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// Locked -> Captured, with the snapshot in the same transaction (never one without the other).
    pub fn capture(&mut self, tid: &Tid, token: u64, snap: &Snapshot, now: i64) -> Result<(), JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = current_state(&tx, tid)?;
        check_cas(cur, TransferState::Locked, TransferState::Captured)?;
        check_token(&tx, tid, token)?;
        let saved: Option<i64> = tx.query_row("SELECT saved_at FROM transfers WHERE tid = ?1", params![tid.as_str()], |r| r.get(0))?;
        if saved.is_none() {
            return Err(JournalError::NotSaved);
        }
        let sha = dzbs_core::sha256_hex(&snap.blob);
        tx.execute(
            "INSERT INTO snapshots (tid, blob, blob_sha256, captured_at) VALUES (?1, ?2, ?3, ?4)",
            params![tid.as_str(), snap.blob, sha, now],
        )?;
        for (name, data) in &snap.files {
            tx.execute(
                "INSERT INTO snapshot_files (tid, name, data, sha256) VALUES (?1, ?2, ?3, ?4)",
                params![tid.as_str(), name, data, dzbs_core::sha256_hex(data)],
            )?;
        }
        set_state(&tx, tid, TransferState::Captured, now)?;
        insert_event(&tx, tid, Some(cur), TransferState::Captured, now, &format!("blob sha256 {sha}"))?;
        tx.commit()?;
        Ok(())
    }

    pub fn snapshot(&self, tid: &Tid) -> Result<Snapshot, JournalError> {
        let blob: Vec<u8> = self
            .conn
            .query_row("SELECT blob FROM snapshots WHERE tid = ?1", params![tid.as_str()], |r| r.get(0))
            .optional()?
            .ok_or(JournalError::NotFound)?;
        let mut st = self.conn.prepare("SELECT name, data FROM snapshot_files WHERE tid = ?1 ORDER BY name")?;
        let files = st
            .query_map(params![tid.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Snapshot { blob, files })
    }

    /// Simple transition (Captured -> Injected, Injected -> Completed) with token check.
    pub fn advance(&mut self, tid: &Tid, token: u64, from: TransferState, to: TransferState, now: i64, detail: &str) -> Result<(), JournalError> {
        if to == TransferState::Captured || to == TransferState::Locked || to == TransferState::Failed {
            // These transitions have their dedicated function (snapshot, token, reason).
            return Err(JournalError::IllegalTransition(from, to));
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = current_state(&tx, tid)?;
        check_cas(cur, from, to)?;
        check_token(&tx, tid, token)?;
        set_state(&tx, tid, to, now)?;
        insert_event(&tx, tid, Some(cur), to, now, detail)?;
        tx.commit()?;
        Ok(())
    }

    /// Annotation without state change (e.g. soft files skipped): appended to the history,
    /// token checked so that a superseded transfer cannot write in it.
    pub fn note(&mut self, tid: &Tid, token: u64, now: i64, detail: &str) -> Result<(), JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = current_state(&tx, tid)?;
        check_token(&tx, tid, token)?;
        insert_event(&tx, tid, Some(cur), cur, now, detail)?;
        tx.commit()?;
        Ok(())
    }

    /// Move to failure. A conflict keeps its token (lock held); otherwise the lock is released.
    pub fn fail(&mut self, tid: &Tid, reason: FailReason, now: i64, detail: &str) -> Result<(), JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = current_state(&tx, tid)?;
        if !cur.can_transition_to(TransferState::Failed) {
            return Err(JournalError::IllegalTransition(cur, TransferState::Failed));
        }
        let keep = reason.keeps_lock();
        tx.execute(
            "UPDATE transfers SET state = 'Failed', fail_reason = ?2, updated_at = ?3,
                 lock_token = CASE WHEN ?4 THEN lock_token ELSE NULL END,
                 lock_expires_at = CASE WHEN ?4 THEN lock_expires_at ELSE NULL END
             WHERE tid = ?1",
            params![tid.as_str(), reason_str(reason), now, keep],
        )?;
        insert_event(&tx, tid, Some(cur), TransferState::Failed, now, &format!("{}: {detail}", reason_str(reason)))?;
        tx.commit()?;
        Ok(())
    }

    /// Admin resolution of a conflict, "keep the source": Failed(Conflict) → Failed(RolledBack).
    /// The token is KEPT to remove the locks afterwards (`clear_token` once done);
    /// the transfer leaves `live()`, so the engine stops re-placing the locks.
    pub fn resolve_keep_source(&mut self, tid: &Tid, now: i64, detail: &str) -> Result<(), JournalError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE transfers SET fail_reason = 'RolledBack', updated_at = ?2
             WHERE tid = ?1 AND state = 'Failed' AND fail_reason = 'Conflict'",
            params![tid.as_str(), now],
        )?;
        if n != 1 {
            return Err(JournalError::NotFound);
        }
        insert_event(&tx, tid, Some(TransferState::Failed), TransferState::Failed, now, &format!("RolledBack (admin): {detail}"))?;
        tx.commit()?;
        Ok(())
    }

    /// Locks removed: forget the token of a transfer that ended in failure.
    pub fn clear_token(&mut self, tid: &Tid) -> Result<(), JournalError> {
        self.conn.execute(
            "UPDATE transfers SET lock_token = NULL, lock_expires_at = NULL WHERE tid = ?1 AND state = 'Failed' AND fail_reason <> 'Conflict'",
            params![tid.as_str()],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn event_details(&self, tid: &Tid) -> Result<Vec<String>, JournalError> {
        Ok(self.events(Some(tid), u32::MAX)?.into_iter().map(|e| e.detail).collect())
    }

    /// Trip history, oldest first: every event of `tid`, or the `last` most recent of all trips.
    pub fn events(&self, tid: Option<&Tid>, last: u32) -> Result<Vec<Event>, JournalError> {
        let map = |r: &rusqlite::Row<'_>| Ok(Event { tid: r.get(0)?, at: r.get(1)?, from: r.get(2)?, to: r.get(3)?, detail: r.get(4)? });
        let mut v = match tid {
            Some(t) => {
                let mut st = self.conn.prepare("SELECT tid, at, from_state, to_state, detail FROM events WHERE tid = ?1 ORDER BY id DESC LIMIT ?2")?;
                let rows = st.query_map(params![t.as_str(), i64::from(last)], map)?.collect::<Result<Vec<_>, _>>()?;
                rows
            }
            None => {
                let mut st = self.conn.prepare("SELECT tid, at, from_state, to_state, detail FROM events ORDER BY id DESC LIMIT ?1")?;
                let rows = st.query_map(params![i64::from(last)], map)?.collect::<Result<Vec<_>, _>>()?;
                rows
            }
        };
        v.reverse();
        Ok(v)
    }

    #[cfg(test)]
    fn event_count(&self, tid: &Tid) -> Result<i64, JournalError> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM events WHERE tid = ?1", params![tid.as_str()], |r| r.get(0))?)
    }
}

type RawRow = (String, String, String, String, String, Option<String>, Option<i64>, Option<i64>, Option<i64>, i64);

type HomeRaw = (String, Option<String>, i64, Option<i64>);

fn home_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<HomeRaw> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

fn decode_home((uid, map, rev, published): HomeRaw) -> Result<Home, JournalError> {
    let uid = Uid::new(&uid).map_err(|e| JournalError::Corrupt(format!("homes.uid: {e}")))?;
    let map = map.map(|m| MapId::new(&m)).transpose().map_err(|e| JournalError::Corrupt(format!("homes.map: {e}")))?;
    Ok(Home { uid, map, rev, published: published == Some(rev) })
}

fn row_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
}

/// Revalidates everything coming out of the database: an unreadable row is corruption, never ignored.
fn decode(r: RawRow) -> Result<Transfer, JournalError> {
    let bad = |what: &str| JournalError::Corrupt(format!("invalid {what} for {}", r.0));
    Ok(Transfer {
        tid: Tid::new(&r.0).map_err(|_| bad("tid"))?,
        uid: Uid::new(&r.1).map_err(|_| bad("uid"))?,
        source: MapId::new(&r.2).map_err(|_| bad("source"))?,
        target: MapId::new(&r.3).map_err(|_| bad("target"))?,
        state: TransferState::parse(&r.4).ok_or_else(|| bad("state"))?,
        fail_reason: match &r.5 {
            None => None,
            Some(s) => Some(reason_parse(s).ok_or_else(|| bad("fail_reason"))?),
        },
        lock_token: match r.6 {
            None => None,
            Some(t) => Some(u64::try_from(t).map_err(|_| bad("lock_token"))?),
        },
        lock_expires_at: r.7,
        saved_at: r.8,
        created_at: r.9,
    })
}

fn current_state(tx: &rusqlite::Transaction<'_>, tid: &Tid) -> Result<TransferState, JournalError> {
    let s: String = tx
        .query_row("SELECT state FROM transfers WHERE tid = ?1", params![tid.as_str()], |r| r.get(0))
        .optional()?
        .ok_or(JournalError::NotFound)?;
    TransferState::parse(&s).ok_or_else(|| JournalError::Corrupt(format!("state {s}")))
}

fn check_cas(found: TransferState, expected: TransferState, to: TransferState) -> Result<(), JournalError> {
    if found != expected {
        return Err(JournalError::StateMismatch { expected, found });
    }
    if !found.can_transition_to(to) {
        return Err(JournalError::IllegalTransition(found, to));
    }
    Ok(())
}

fn check_token(tx: &rusqlite::Transaction<'_>, tid: &Tid, token: u64) -> Result<(), JournalError> {
    let cur: Option<i64> = tx.query_row("SELECT lock_token FROM transfers WHERE tid = ?1", params![tid.as_str()], |r| r.get(0))?;
    match (cur, i64::try_from(token)) {
        (Some(c), Ok(t)) if c == t => Ok(()),
        _ => Err(JournalError::StaleToken),
    }
}

fn set_state(tx: &rusqlite::Transaction<'_>, tid: &Tid, to: TransferState, now: i64) -> Result<(), JournalError> {
    tx.execute(
        "UPDATE transfers SET state = ?2, updated_at = ?3 WHERE tid = ?1",
        params![tid.as_str(), to.as_str(), now],
    )?;
    Ok(())
}

fn insert_event(tx: &rusqlite::Transaction<'_>, tid: &Tid, from: Option<TransferState>, to: TransferState, now: i64, detail: &str) -> Result<(), JournalError> {
    tx.execute(
        "INSERT INTO events (tid, at, from_state, to_state, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![tid.as_str(), now, from.map(|s| s.as_str()), to.as_str(), detail],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use TransferState::*;

    /// First boot: relay and dashboard open the same fresh journal at the same time. Every opener
    /// must succeed (WAL switch and migrations serialised by the busy handler), and the schema is
    /// migrated once.
    #[test]
    fn concurrent_open_of_a_fresh_journal() {
        for round in 0..20 {
            let dir = dzbs_node::playersdb::tests::tmpdir(&format!("journal-concurrent-{round}"));
            let path = dir.join("journal.db");
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let (p, b) = (path.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        b.wait();
                        Journal::open(&p).map(|_| ()).map_err(|e| e.to_string())
                    })
                })
                .collect();
            for h in handles {
                assert_eq!(h.join().unwrap(), Ok(()), "round {round}");
            }
            let j = Journal::open(&path).unwrap();
            let v: u32 = j.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            assert_eq!(v as usize, MIGRATIONS.len());
            let mode: String = j.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode, "wal");
        }
    }

    fn ids(n: u8) -> (Tid, Uid, MapId, MapId) {
        (
            Tid::from_bytes([n; 16]),
            Uid::new(&format!("joueur{n}=")).unwrap(),
            MapId::new("chernarus").unwrap(),
            MapId::new("livonia").unwrap(),
        )
    }

    fn snap() -> Snapshot {
        Snapshot { blob: vec![1, 2, 3, 4], files: vec![("terje.dat".into(), vec![9, 9])] }
    }

    #[test]
    fn residence_revisions_and_publication() {
        let mut j = Journal::open_in_memory().unwrap();
        let (_, uid, ch, li) = ids(1);
        assert_eq!(j.home(&uid).unwrap(), None);
        assert!(j.set_home(&uid, Some(&ch), 10, "probe").unwrap());
        assert!(!j.set_home(&uid, Some(&ch), 11, "probe").unwrap(), "unchanged: no revision");
        let h = j.home(&uid).unwrap().unwrap();
        assert_eq!((h.map.as_ref(), h.rev, h.published), (Some(&ch), 1, false));
        assert_eq!(j.unpublished_homes().unwrap().len(), 1);
        j.mark_home_published(&uid, 1).unwrap();
        assert!(j.unpublished_homes().unwrap().is_empty());
        // New revision: to republish; publishing the old one does not mask it.
        assert!(j.set_home(&uid, Some(&li), 12, "transfert").unwrap());
        j.mark_home_published(&uid, 1).unwrap();
        assert_eq!(j.unpublished_homes().unwrap()[0].rev, 2);
        // Conflict: NULL map.
        assert!(j.set_home(&uid, None, 13, "conflit").unwrap());
        assert_eq!(j.home(&uid).unwrap().unwrap().map, None);
        let n: i64 = j.conn.query_row("SELECT COUNT(*) FROM home_events", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3);
        assert!(j.conn.execute("DELETE FROM home_events", []).is_err(), "historique en ajout seul");
    }

    #[test]
    fn nominal_path_and_events() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 100).unwrap();
        let tok = j.lock(&t, 60, 101).unwrap();
        assert!(j.mark_saved(&t, 101).unwrap());
        j.capture(&t, tok, &snap(), 102).unwrap();
        assert_eq!(j.snapshot(&t).unwrap(), snap());
        j.advance(&t, tok, Captured, Injected, 103, "target written").unwrap();
        j.advance(&t, tok, Injected, Completed, 104, "arrived").unwrap();
        assert_eq!(j.get(&t).unwrap().state, Completed);
        assert_eq!(j.event_count(&t).unwrap(), 6);
        assert!(j.live().unwrap().is_empty());
    }

    #[test]
    fn capture_forbidden_without_save_ack() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 1).unwrap();
        assert!(!j.mark_saved(&t, 1).unwrap(), "ack ignored outside Locked state");
        let tok = j.lock(&t, 60, 2).unwrap();
        assert!(matches!(j.capture(&t, tok, &snap(), 3), Err(JournalError::NotSaved)));
        assert!(j.mark_saved(&t, 4).unwrap());
        assert!(!j.mark_saved(&t, 5).unwrap(), "duplicate ack ignored");
        j.capture(&t, tok, &snap(), 6).unwrap();
        assert_eq!(j.get(&t).unwrap().saved_at, Some(4));
    }

    #[test]
    fn single_live_transfer_per_player() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t1, u, s, c) = ids(1);
        let t2 = Tid::from_bytes([2; 16]);
        j.create(&t1, &u, &s, &c, 1).unwrap();
        assert!(matches!(j.create(&t2, &u, &s, &c, 2), Err(JournalError::AlreadyActive)));
        j.fail(&t1, FailReason::Rejected, 3, "test").unwrap();
        j.create(&t2, &u, &s, &c, 4).unwrap();
    }

    #[test]
    fn conflict_blocks_player_and_keeps_token() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t1, u, s, c) = ids(1);
        j.create(&t1, &u, &s, &c, 1).unwrap();
        let tok = j.lock(&t1, 60, 2).unwrap();
        j.fail(&t1, FailReason::Conflict, 3, "hash divergent").unwrap();
        let tr = j.get(&t1).unwrap();
        assert_eq!(tr.lock_token, Some(tok));
        assert_eq!(j.live().unwrap().len(), 1);
        let t2 = Tid::from_bytes([2; 16]);
        assert!(matches!(j.create(&t2, &u, &s, &c, 4), Err(JournalError::AlreadyActive)));
    }

    #[test]
    fn strictly_increasing_tokens_and_stale_token_refused() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t1, u1, s, c) = ids(1);
        let (t2, u2, _, _) = ids(2);
        j.create(&t1, &u1, &s, &c, 1).unwrap();
        j.create(&t2, &u2, &s, &c, 1).unwrap();
        let a = j.lock(&t1, 60, 2).unwrap();
        let b = j.lock(&t2, 60, 2).unwrap();
        assert!(b > a);
        j.mark_saved(&t1, 2).unwrap();
        assert!(matches!(j.capture(&t1, b, &snap(), 3), Err(JournalError::StaleToken)));
        assert!(matches!(j.renew(&t1, b, 60, 3), Err(JournalError::StaleToken)));
        j.renew(&t1, a, 60, 3).unwrap();
        assert_eq!(j.get(&t1).unwrap().state, Locked);
    }

    #[test]
    fn compare_and_set_refuses_unexpected_state() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 1).unwrap();
        let tok = j.lock(&t, 60, 2).unwrap();
        assert!(matches!(
            j.advance(&t, tok, Captured, Injected, 3, ""),
            Err(JournalError::StateMismatch { .. })
        ));
        assert!(matches!(
            j.advance(&t, tok, Locked, Captured, 3, ""),
            Err(JournalError::IllegalTransition(..))
        ));
        assert!(matches!(j.lock(&t, 60, 3), Err(JournalError::StateMismatch { .. })));
    }

    #[test]
    fn events_by_trip_or_most_recent() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t1, u1, s, c) = ids(1);
        let (t2, u2, _, _) = ids(2);
        j.create(&t1, &u1, &s, &c, 1).unwrap();
        j.create(&t2, &u2, &s, &c, 2).unwrap();
        let tok = j.lock(&t1, 60, 3).unwrap();
        j.note(&t1, tok, 4, "note").unwrap();
        let e1 = j.events(Some(&t1), u32::MAX).unwrap();
        assert_eq!(e1.iter().map(|e| e.at).collect::<Vec<_>>(), [1, 3, 4], "oldest first");
        assert!(e1.iter().all(|e| e.tid == t1.as_str()));
        let last = j.events(None, 2).unwrap();
        assert_eq!(last.iter().map(|e| e.at).collect::<Vec<_>>(), [3, 4]);
        assert_eq!(last[1].detail, "note");
    }

    #[test]
    fn note_appends_without_changing_state_and_checks_token() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 1).unwrap();
        let tok = j.lock(&t, 60, 2).unwrap();
        let before = j.event_count(&t).unwrap();
        j.note(&t, tok, 3, "soft files not installed on the target (conflict): a.json").unwrap();
        assert_eq!(j.event_count(&t).unwrap(), before + 1);
        assert_eq!(j.get(&t).unwrap().state, Locked);
        assert!(matches!(j.note(&t, tok + 1, 4, "x"), Err(JournalError::StaleToken)));
        assert_eq!(j.event_count(&t).unwrap(), before + 1);
    }

    #[test]
    fn completed_immutable_and_events_append_only() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 1).unwrap();
        let tok = j.lock(&t, 60, 2).unwrap();
        j.mark_saved(&t, 2).unwrap();
        j.capture(&t, tok, &snap(), 3).unwrap();
        j.advance(&t, tok, Captured, Injected, 4, "").unwrap();
        j.advance(&t, tok, Injected, Completed, 5, "").unwrap();
        assert!(j.conn.execute("UPDATE transfers SET state = 'Pending'", []).is_err());
        assert!(j.conn.execute("DELETE FROM events", []).is_err());
        assert!(j.conn.execute("UPDATE events SET detail = 'x'", []).is_err());
        assert!(j.fail(&t, FailReason::Rejected, 6, "").is_err());
    }

    #[test]
    fn capture_failure_leaves_no_partial_trace() {
        let mut j = Journal::open_in_memory().unwrap();
        let (t, u, s, c) = ids(1);
        j.create(&t, &u, &s, &c, 1).unwrap();
        let tok = j.lock(&t, 60, 2).unwrap();
        // Two files with the same name: key violation in the middle of the transaction.
        j.mark_saved(&t, 2).unwrap();
        let doublon = Snapshot { blob: vec![1], files: vec![("a".into(), vec![1]), ("a".into(), vec![2])] };
        assert!(j.capture(&t, tok, &doublon, 3).is_err());
        assert_eq!(j.get(&t).unwrap().state, Locked);
        assert!(matches!(j.snapshot(&t), Err(JournalError::NotFound)));
        j.capture(&t, tok, &snap(), 4).unwrap();
    }

    #[test]
    fn resume_after_abrupt_shutdown() {
        let dir = std::env::temp_dir().join(format!("dzbs-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("journal.db");
        let (t, u, s, c) = ids(1);
        let tok;
        {
            let mut j = Journal::open(&path).unwrap();
            j.create(&t, &u, &s, &c, 1).unwrap();
            tok = j.lock(&t, 60, 2).unwrap();
            j.mark_saved(&t, 2).unwrap();
            j.capture(&t, tok, &snap(), 3).unwrap();
            // Transaction opened then abandoned without commit (simulates a crash mid-write).
            let tx = j.conn.transaction().unwrap();
            tx.execute("UPDATE transfers SET state = 'Injected'", []).unwrap();
            std::mem::forget(tx);
        }
        let j = Journal::open(&path).unwrap();
        let live = j.live().unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].state, Captured);
        assert_eq!(live[0].lock_token, Some(tok));
        assert_eq!(j.snapshot(&t).unwrap(), snap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
