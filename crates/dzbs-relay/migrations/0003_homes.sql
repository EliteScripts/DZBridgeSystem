-- DZBridgeSystem — migration 0003
-- Each player's residence map: the only map that holds their character.
-- `map` NULL = conflict (character found on several maps): connection refused everywhere,
-- admin decision required. `rev` increases on every change; `published_rev` = last
-- revision copied into the maps' markers (NULL or < rev: to republish).
CREATE TABLE homes (
    uid           TEXT    PRIMARY KEY,
    map           TEXT,
    rev           INTEGER NOT NULL CHECK (rev >= 1),
    published_rev INTEGER CHECK (published_rev IS NULL OR published_rev <= rev),
    updated_at    INTEGER NOT NULL
);

-- Historique en ajout seul.
CREATE TABLE home_events (
    id     INTEGER PRIMARY KEY AUTOINCREMENT,
    uid    TEXT    NOT NULL,
    at     INTEGER NOT NULL,
    map    TEXT,
    detail TEXT    NOT NULL DEFAULT ''
);

CREATE TRIGGER home_events_no_update BEFORE UPDATE ON home_events
BEGIN
    SELECT RAISE(ABORT, 'home_events en ajout seul');
END;

CREATE TRIGGER home_events_no_delete BEFORE DELETE ON home_events
BEGIN
    SELECT RAISE(ABORT, 'home_events en ajout seul');
END;
