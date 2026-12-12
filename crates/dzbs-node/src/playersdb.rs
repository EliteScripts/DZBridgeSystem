//! Operations on a DayZ `players.db`, shared by ALL players of the map.
//!
//! Rules:
//! - every write targets a single row (`WHERE UID = ?`) and must change exactly 1 row;
//! - the fingerprint of the OTHER rows is identical before and after, in the same transaction;
//! - never CREATE / DROP / PRAGMA journal_mode; the database is never created if missing;
//! - every write is read back and compared byte for byte before COMMIT.

use dzbs_core::Uid;
use rusqlite::{params, Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("players.db missing: {0}")]
    Missing(String),
    #[error("players.db busy with the server (lock)")]
    Busy,
    #[error("unexpected schema: {0}")]
    InvalidSchema(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invariant violated: {0}")]
    Invariant(String),
    #[error("sqlite: {0}")]
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        match &e {
            rusqlite::Error::SqliteFailure(f, _) if matches!(f.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => DbError::Busy,
            _ => DbError::Sql(e),
        }
    }
}

/// A player's row, as stored by DayZ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerRow {
    pub alive: bool,
    pub data: Vec<u8>,
}

/// Result of an idempotent write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Already in the desired state (replay after a crash): nothing was written.
    AlreadyDone,
}

pub struct PlayersDb {
    conn: Connection,
}

/// Expected columns of `Players`: (name, declared type, pk).
/// (name, type, pk, notnull): vanilla schema observed on a real server.
const EXPECTED: [(&str, &str, i64, i64); 4] = [("Id", "INTEGER", 1, 1), ("Alive", "INTEGER", 0, 1), ("UID", "CHAR(64)", 0, 1), ("Data", "BLOB", 0, 0)];

impl PlayersDb {
    /// Opens an existing database read/write, never creating it, and checks the schema.
    pub fn open(path: &Path, busy: Duration) -> Result<Self, DbError> {
        if !path.is_file() {
            return Err(DbError::Missing(path.display().to_string()));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(busy)?;
        let db = PlayersDb { conn };
        db.check_schema()?;
        Ok(db)
    }

    fn check_schema(&self) -> Result<(), DbError> {
        let mut st = self.conn.prepare("SELECT name, type, pk, \"notnull\" FROM pragma_table_info('Players') ORDER BY cid")?;
        let cols: Vec<(String, String, i64, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
        let ok = cols.len() == EXPECTED.len()
            && cols.iter().zip(EXPECTED.iter()).all(|(c, e)| c.0 == e.0 && c.1.eq_ignore_ascii_case(e.1) && c.2 == e.2 && c.3 == e.3);
        if !ok {
            return Err(DbError::InvalidSchema(format!("{cols:?}")));
        }
        // Without UID uniqueness, `changes() == 1` would no longer guarantee "one row per player".
        let mut st = self.conn.prepare(
            "SELECT count(*) FROM pragma_index_list('Players') il
             WHERE il.\"unique\" = 1
               AND (SELECT count(*) FROM pragma_index_info(il.name)) = 1
               AND (SELECT name FROM pragma_index_info(il.name)) = 'UID'",
        )?;
        let unique: i64 = st.query_row([], |r| r.get(0))?;
        if unique == 0 {
            return Err(DbError::InvalidSchema("UID without a uniqueness constraint".into()));
        }
        Ok(())
    }

    /// Reads a player's row (consistent read, no write).
    pub fn read(&self, uid: &Uid) -> Result<Option<PlayerRow>, DbError> {
        read_row(&self.conn, uid)
    }

    /// Inserts a player's row on the target (Id assigned by SQLite).
    /// Idempotent: if an identical row already exists, `AlreadyDone`; if a different row exists, conflict.
    pub fn insert(&mut self, uid: &Uid, row: &PlayerRow) -> Result<Outcome, DbError> {
        if row.data.is_empty() {
            return Err(DbError::Invariant("empty blob: injection refused".into()));
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match read_row(&tx, uid)? {
            Some(existing) if &existing == row => return Ok(Outcome::AlreadyDone),
            Some(_) => return Err(DbError::Conflict("a different row already exists for this uid on the target".into())),
            None => {}
        }
        let before = others_fingerprint(&tx, uid)?;
        let n = tx.execute("INSERT INTO Players (Alive, UID, Data) VALUES (?1, ?2, ?3)", params![i64::from(row.alive), uid.as_str(), row.data])?;
        expect_one(n)?;
        verify_and_commit(tx, uid, Some(row), &before)?;
        Ok(Outcome::Done)
    }

    /// Deletes a player's row ONLY if it is identical to `expected` (captured).
    /// Idempotent: row already absent → `AlreadyDone` (the relay knows whether that is expected).
    pub fn delete_if_same(&mut self, uid: &Uid, expected: &PlayerRow) -> Result<Outcome, DbError> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match read_row(&tx, uid)? {
            None => return Ok(Outcome::AlreadyDone),
            Some(cur) if &cur != expected => return Err(DbError::Conflict("the row changed since the capture: deletion refused".into())),
            Some(_) => {}
        }
        let before = others_fingerprint(&tx, uid)?;
        let n = tx.execute(
            "DELETE FROM Players WHERE UID = ?1 AND Alive = ?2 AND Data = ?3",
            params![uid.as_str(), i64::from(expected.alive), expected.data],
        )?;
        expect_one(n)?;
        verify_and_commit(tx, uid, None, &before)?;
        Ok(Outcome::Done)
    }
}

fn read_row(conn: &Connection, uid: &Uid) -> Result<Option<PlayerRow>, DbError> {
    let mut st = conn.prepare("SELECT Alive, Data FROM Players WHERE UID = ?1")?;
    let mut rows = st.query(params![uid.as_str()])?;
    let first = match rows.next()? {
        None => return Ok(None),
        Some(r) => {
            let alive: i64 = r.get(0)?;
            let data: Option<Vec<u8>> = r.get(1)?;
            PlayerRow { alive: alive != 0, data: data.unwrap_or_default() }
        }
    };
    if rows.next()?.is_some() {
        return Err(DbError::Invariant("several rows for the same uid".into()));
    }
    Ok(Some(first))
}

fn expect_one(n: usize) -> Result<(), DbError> {
    if n == 1 {
        Ok(())
    } else {
        Err(DbError::Invariant(format!("{n} rows modified instead of 1")))
    }
}

/// Fingerprint of all rows except `uid`: (Id, Alive, UID, Data), sorted by Id.
fn others_fingerprint(tx: &Transaction<'_>, uid: &Uid) -> Result<[u8; 32], DbError> {
    let mut st = tx.prepare("SELECT Id, Alive, UID, Data FROM Players WHERE UID <> ?1 ORDER BY Id")?;
    let mut rows = st.query(params![uid.as_str()])?;
    let mut h = Sha256::new();
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let alive: i64 = r.get(1)?;
        let u: String = r.get(2)?;
        let data: Option<Vec<u8>> = r.get(3)?;
        h.update(id.to_le_bytes());
        h.update(alive.to_le_bytes());
        h.update((u.len() as u64).to_le_bytes());
        h.update(u.as_bytes());
        match data {
            None => h.update([0u8]),
            Some(d) => {
                h.update([1u8]);
                h.update((d.len() as u64).to_le_bytes());
                h.update(&d);
            }
        }
    }
    Ok(h.finalize().into())
}

/// Reads back the targeted row and the fingerprint of the others; COMMIT only if everything conforms.
/// On a mismatch, the transaction is abandoned (implicit ROLLBACK on drop).
fn verify_and_commit(tx: Transaction<'_>, uid: &Uid, want: Option<&PlayerRow>, before: &[u8; 32]) -> Result<(), DbError> {
    let got = read_row(&tx, uid)?;
    if got.as_ref() != want {
        return Err(DbError::Invariant("read-back differs from the write".into()));
    }
    if &others_fingerprint(&tx, uid)? != before {
        return Err(DbError::Invariant("the other players changed during the write".into()));
    }
    tx.commit()?;
    Ok(())
}

// Test utilities (fake DayZ databases): never compiled into the production binary.
#[cfg(any(test, feature = "test-utils"))]
#[allow(clippy::unwrap_used)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Exact schema observed on a real DayZ players.db.
    #[test]
    fn schema_without_uniqueness_or_not_null_refused() {
        for (tag, ddl) in [
            ("sans-unique", "CREATE TABLE Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) NOT NULL, Data BLOB NULL );"),
            ("uid-null", "CREATE TABLE Players ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NULL, Data BLOB NULL );"),
        ] {
            let dir = tmpdir(tag);
            let p = dir.join("players.db");
            Connection::open(&p).unwrap().execute_batch(ddl).unwrap();
            assert!(matches!(PlayersDb::open(&p, Duration::from_millis(10)), Err(DbError::InvalidSchema(_))), "{tag}");
        }
        let dir = tmpdir("schema-ok");
        let p = make_db(&dir, &[("a=", true, b"A"), ("b=", true, b"B"), ("c=", true, b"C")]);
        assert!(PlayersDb::open(&p, Duration::from_millis(10)).is_ok());
    }

    pub fn make_db(dir: &Path, players: &[(&str, bool, &[u8])]) -> PathBuf {
        let p = dir.join("players.db");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE DB_Versions ( Id INTEGER PRIMARY KEY NOT NULL, Structure INTEGER NOT NULL DEFAULT 0 );
             CREATE TABLE \"Players\" ( Id INTEGER PRIMARY KEY NOT NULL, Alive INTEGER NOT NULL, UID CHAR(64) UNIQUE NOT NULL, Data BLOB NULL );",
        )
        .unwrap();
        for (u, a, d) in players {
            c.execute("INSERT INTO Players (Alive, UID, Data) VALUES (?1, ?2, ?3)", params![i64::from(*a), u, d]).unwrap();
        }
        p
    }

    pub fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dzbs-node-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(test)]
    fn uid(s: &str) -> Uid {
        Uid::new(s).unwrap()
    }

    /// All rows except `except`, to compare the other players byte for byte.
    #[cfg(test)]
    fn others(p: &Path, except: &str) -> Vec<(i64, i64, String, Option<Vec<u8>>)> {
        let c = Connection::open(p).unwrap();
        let mut st = c.prepare("SELECT Id, Alive, UID, Data FROM Players WHERE UID <> ?1 ORDER BY Id").unwrap();
        st.query_map([except], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    #[cfg(test)]
    const AUTRES: [(&str, bool, &[u8]); 3] = [("alice=", true, b"AAAA"), ("bob=", false, b""), ("carol=", true, b"CCCCCC")];

    #[cfg(test)]
    fn row(d: &[u8]) -> PlayerRow {
        PlayerRow { alive: true, data: d.to_vec() }
    }

    #[test]
    fn missing_database_never_created() {
        let d = tmpdir("absente");
        let p = d.join("players.db");
        assert!(matches!(PlayersDb::open(&p, Duration::from_millis(10)), Err(DbError::Missing(_))));
        assert!(!p.exists());
    }

    #[test]
    fn unexpected_schema_refused() {
        let d = tmpdir("schema");
        let p = d.join("players.db");
        Connection::open(&p).unwrap().execute_batch("CREATE TABLE Players (Id INTEGER PRIMARY KEY, UID TEXT)").unwrap();
        assert!(matches!(PlayersDb::open(&p, Duration::from_millis(10)), Err(DbError::InvalidSchema(_))));
    }

    #[test]
    fn insertion_does_not_touch_other_players() {
        let d = tmpdir("insert");
        let p = make_db(&d, &AUTRES);
        let avant = others(&p, "dave=");
        let mut db = PlayersDb::open(&p, Duration::from_millis(10)).unwrap();
        assert_eq!(db.insert(&uid("dave="), &row(b"perso-dave")).unwrap(), Outcome::Done);
        assert_eq!(db.read(&uid("dave=")).unwrap(), Some(row(b"perso-dave")));
        drop(db);
        assert_eq!(others(&p, "dave="), avant);
    }

    #[test]
    fn idempotent_insertion_and_conflict() {
        let d = tmpdir("insert2");
        let p = make_db(&d, &AUTRES);
        let mut db = PlayersDb::open(&p, Duration::from_millis(10)).unwrap();
        db.insert(&uid("dave="), &row(b"v1")).unwrap();
        assert_eq!(db.insert(&uid("dave="), &row(b"v1")).unwrap(), Outcome::AlreadyDone);
        assert!(matches!(db.insert(&uid("dave="), &row(b"v2")), Err(DbError::Conflict(_))));
        assert!(matches!(db.insert(&uid("alice="), &row(b"autre")), Err(DbError::Conflict(_))));
        assert_eq!(db.read(&uid("alice=")).unwrap(), Some(row(b"AAAA")));
        assert!(matches!(db.insert(&uid("eve="), &row(b"")), Err(DbError::Invariant(_))));
    }

    #[test]
    fn targeted_conditional_deletion() {
        let d = tmpdir("delete");
        let p = make_db(&d, &[AUTRES[0], AUTRES[1], AUTRES[2], ("dave=", true, b"capture")]);
        let avant = others(&p, "dave=");
        let mut db = PlayersDb::open(&p, Duration::from_millis(10)).unwrap();
        // Row modified since the capture: refused, nothing moves.
        assert!(matches!(db.delete_if_same(&uid("dave="), &row(b"ancienne")), Err(DbError::Conflict(_))));
        assert!(db.read(&uid("dave=")).unwrap().is_some());
        assert_eq!(db.delete_if_same(&uid("dave="), &row(b"capture")).unwrap(), Outcome::Done);
        assert_eq!(db.read(&uid("dave=")).unwrap(), None);
        assert_eq!(db.delete_if_same(&uid("dave="), &row(b"capture")).unwrap(), Outcome::AlreadyDone);
        drop(db);
        assert_eq!(others(&p, "dave="), avant);
    }

    #[test]
    fn database_locked_by_server() {
        let d = tmpdir("busy");
        let p = make_db(&d, &AUTRES);
        let serveur = Connection::open(&p).unwrap();
        serveur.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut db = PlayersDb::open(&p, Duration::from_millis(50)).unwrap();
        assert!(matches!(db.insert(&uid("dave="), &row(b"x")), Err(DbError::Busy)));
        serveur.execute_batch("ROLLBACK").unwrap();
        assert_eq!(db.insert(&uid("dave="), &row(b"x")).unwrap(), Outcome::Done);
    }

    #[test]
    fn journal_mode_never_modified() {
        let d = tmpdir("journal");
        let p = make_db(&d, &AUTRES);
        let mut db = PlayersDb::open(&p, Duration::from_millis(10)).unwrap();
        db.insert(&uid("dave="), &row(b"x")).unwrap();
        drop(db);
        let mode: String = Connection::open(&p).unwrap().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "delete");
    }
}
