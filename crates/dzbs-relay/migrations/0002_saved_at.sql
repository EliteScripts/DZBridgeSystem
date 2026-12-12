-- DZBridgeSystem — migration 0002
-- Timestamp of the "disconnect save finished" ack sent by the mod.
-- Capture is forbidden while it is NULL: before this ack, players.db may contain
-- a stale version of the character (observed in M1: the row is only rewritten on disconnect).
ALTER TABLE transfers ADD COLUMN saved_at INTEGER;
