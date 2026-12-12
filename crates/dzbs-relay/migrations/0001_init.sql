-- DZBridgeSystem — relay journal — migration 0001
-- Any schema change goes through a new 000N_*.sql file (never a modification of this one).

CREATE TABLE fencing (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    next INTEGER NOT NULL CHECK (next >= 1)
);
INSERT INTO fencing (id, next) VALUES (1, 1);

CREATE TABLE transfers (
    tid             TEXT    PRIMARY KEY,
    uid             TEXT    NOT NULL,
    source          TEXT    NOT NULL,
    target          TEXT    NOT NULL CHECK (target <> source),
    state           TEXT    NOT NULL CHECK (state IN ('Pending','Locked','Captured','Injected','Completed','Failed')),
    fail_reason     TEXT    CHECK (fail_reason IN ('Rejected','RolledBack','Conflict')),
    lock_token      INTEGER,
    lock_expires_at INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    CHECK ((state = 'Failed') = (fail_reason IS NOT NULL))
);

-- A single live transfer per player. A conflict stays alive (lock kept) until an admin decision.
CREATE UNIQUE INDEX transfers_one_active_per_uid ON transfers (uid)
    WHERE state NOT IN ('Completed','Failed') OR fail_reason = 'Conflict';

-- A successfully completed transfer no longer moves.
CREATE TRIGGER transfers_completed_immutable BEFORE UPDATE ON transfers
    WHEN OLD.state = 'Completed'
BEGIN
    SELECT RAISE(ABORT, 'transfert Completed immuable');
END;

-- Rollback snapshot: data captured at the source, kept until reconciliation.
CREATE TABLE snapshots (
    tid         TEXT    PRIMARY KEY REFERENCES transfers (tid),
    blob        BLOB    NOT NULL,
    blob_sha256 TEXT    NOT NULL,
    captured_at INTEGER NOT NULL
);

-- Per-player mod files (Terje, Inedia…), captured with the blob.
CREATE TABLE snapshot_files (
    tid    TEXT NOT NULL REFERENCES snapshots (tid),
    name   TEXT NOT NULL,
    data   BLOB NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (tid, name)
);

-- Historique en ajout seul.
CREATE TABLE events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    tid        TEXT    NOT NULL REFERENCES transfers (tid),
    at         INTEGER NOT NULL,
    from_state TEXT,
    to_state   TEXT    NOT NULL,
    detail     TEXT    NOT NULL DEFAULT ''
);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events en ajout seul');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events en ajout seul');
END;
