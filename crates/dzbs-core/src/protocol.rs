//! Closed relay ↔ node protocol: one JSON request per line, one JSON reply per line.
//! Strict schema (`deny_unknown_fields`), bounded line size, bytes encoded as hexadecimal.

use crate::ids::{GateId, MapId, Tid, Uid};
use serde::{Deserialize, Serialize};

/// v2: `PublishHome` carries the residence address (a node only knows its own PC's maps).
/// v3: Facts and Refuse.
pub const PROTOCOL_VERSION: u32 = 3;
/// Maximum size of a line (request or reply).
pub const MAX_LINE: usize = 1024 * 1024;

/// Bytes carried as hexadecimal (no base64 dependency).
pub mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    pub fn decode(s: &str) -> Option<Vec<u8>> {
        if s.len() % 2 != 0 {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| s.get(i..i + 2).and_then(|p| u8::from_str_radix(p, 16).ok())).collect()
    }

    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(b))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        decode(&s).ok_or_else(|| serde::de::Error::custom("invalid hexadecimal"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub alive: bool,
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FileRoot {
    Terje,
    Storage,
    /// The map's `profile_dir` (e.g. Expansion data under the profile).
    Profile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub root: FileRoot,
    pub rel: String,
    #[serde(with = "hex")]
    pub data: Vec<u8>,
    pub soft: bool,
}

/// What the node captured at the source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub row: Row,
    pub files: Vec<File>,
}

/// Fingerprint of a `players.db` row (for reconciliation, without carrying the blob).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowDigest {
    pub alive: bool,
    pub len: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrival {
    pub gate: GateId,
    /// [x, altitude, z]
    pub position: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub enum Op {
    /// Real state of a player on two maps (read-only).
    Inspect { uid: Uid, source: MapId, target: MapId },
    /// Places or renews the lock (file read by the mod) on each map. Refused if a more recent token exists.
    Lock { uid: Uid, maps: Vec<MapId> },
    /// Reads the character at the source after its disconnection (stable double read).
    Capture { uid: Uid, map: MapId },
    /// Writes files + row on the target, verifies, then writes the arrival file last.
    /// Writes the character on the target. `arrival = None`: the gate stays CLOSED (the mod refuses the player)
    /// until `Open`, sent only after the source is deleted.
    Inject { uid: Uid, map: MapId, capture: Capture, arrival: Option<Arrival> },
    /// Opens the arrival gate (last write of a transfer).
    Open { uid: Uid, map: MapId, arrival: Arrival },
    /// Deletes the source only if it is identical to the capture.
    DeleteSource { uid: Uid, map: MapId, capture: Capture },
    /// Cancels an injection: removes the arrival, then the row and files if identical.
    Rollback { uid: Uid, map: MapId, capture: Capture },
    /// Removes our locks (only if they carry our tid and our token).
    Unlock { uid: Uid, maps: Vec<MapId> },
    /// Read-only: the player's `players.db` row on each map.
    Probe { uid: Uid, maps: Vec<MapId> },
    /// Writes the player's residence marker on each of the `maps` (`home = None`: conflict).
    /// `rev` is monotonic: a more recent marker in place is never overwritten.
    /// The address comes from the relay: the residence may be on another PC than the `maps`.
    PublishHome { uid: Uid, home: Option<HomeAddr>, rev: i64, maps: Vec<MapId> },
    /// Removes the player's residence marker on each of the `maps` (admin: player forgotten).
    ForgetHome { uid: Uid, maps: Vec<MapId> },
    /// Lists the files dropped by the mod in the outboxes.
    Poll,
    /// Deletes a processed outbox file.
    Ack { map: MapId, name: String },
    /// Drives the map's DayZ server (`[maps.<id>.server]`).
    Server { map: MapId, action: ServerAction },
    /// Deploys the mods received in `[mods] host_dir` to each instance (`@Mod` links, `keys/`,
    /// `dzbs-mods.list`). `write = false`: dry run. Never touches what it did not create.
    Mods { mods: Vec<String>, keys: Vec<String>, write: bool },
    /// Read-only: loaded mods and game version of each map (compliance check).
    Facts { maps: Vec<MapId> },
    /// Drops `refused/<uid>.json` on the map: the mod cancels the player's departure.
    Refuse { uid: Uid, map: MapId, reason: String },
    /// Writes `state/occupancy/<gate>.json` = {"count":N,"utc":…} on `map`: number of players in the
    /// opposite gate, read by the mod for the smoke of gate `gate` (informative only).
    PublishOccupancy { map: MapId, gate: GateId, count: u32 },
    /// Game settings computed on the Pi (its config.toml is the reference): writes the map's
    /// `dzbs/server.json` and TimeLogin (db/globals.xml). `write = false`: dry run.
    Game { map: MapId, server_json: String, time_login: u32, write: bool },
}

/// A mod loaded by a server and the fingerprint of its `.pbo` files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModFact {
    pub name: String,
    pub fingerprint: String,
}

/// Facts of a map. `None`: cannot be verified (no `[server]`, unreadable executable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapFacts {
    pub map: MapId,
    pub mods: Option<Vec<ModFact>>,
    pub game: Option<String>,
    /// "running" (process command line) or "config" (configured command).
    pub origin: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerAction {
    /// Read-only: the server process(es) running.
    Status,
    /// Starts the server if it is not running.
    Start,
    /// Requests a clean stop (SIGTERM: the server saves then stops).
    Stop,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub v: u32,
    pub id: u64,
    pub tid: Option<Tid>,
    pub token: Option<u64>,
    pub op: Op,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    /// Malformed request or outside the config.
    Invalid,
    /// players.db missing, unexpected schema, expected file not found.
    Missing,
    /// Database busy with the server: retry later.
    Busy,
    /// Diverging data: force nothing, report a conflict.
    Conflict,
    /// Stale lock token: another transfer has control.
    StaleToken,
    /// The character is not saved yet (empty row, Alive=0 or unstable read).
    NotReady,
    /// I/O or internal error: uncertain state, reconcile before acting.
    Internal,
}

/// Where to join the residence map (copied as is into the marker read by the mod).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAddr {
    pub map: MapId,
    pub ip: String,
    pub port: u16,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeRow {
    pub map: MapId,
    pub row: Option<RowDigest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboxEntry {
    pub map: MapId,
    pub name: String,
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", deny_unknown_fields)]
pub enum Reply {
    Inspect { source: Option<RowDigest>, target: Option<RowDigest>, arrival_present: bool },
    Done { already: bool, soft_skipped: Vec<String> },
    Captured { capture: Capture },
    Outbox { entries: Vec<OutboxEntry> },
    Probe { rows: Vec<ProbeRow> },
    /// Server state after the action: PIDs of recognised processes (empty: stopped).
    Server { pids: Vec<u32> },
    /// Actions done (or planned in dry run), one line per change or warning.
    Mods { actions: Vec<String> },
    /// Game settings: changes done (or planned in dry run); empty: already up to date.
    Game { actions: Vec<String> },
    Facts { maps: Vec<MapFacts> },
    Error { kind: ErrorKind, detail: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub v: u32,
    pub id: u64,
    pub reply: Reply,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_aller_retour() {
        let b = vec![0u8, 1, 0xab, 0xff];
        assert_eq!(hex::decode(&hex::encode(&b)), Some(b));
        assert_eq!(hex::decode("abc"), None);
        assert_eq!(hex::decode("zz"), None);
    }

    #[test]
    fn request_round_trip_and_unknown_fields_refused() {
        let r = Request {
            v: PROTOCOL_VERSION,
            id: 7,
            tid: Some(Tid::from_bytes([1; 16])),
            token: Some(3),
            op: Op::Capture { uid: Uid::new("abc=").unwrap(), map: MapId::new("livonia").unwrap() },
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        let pirate = s.replacen('{', "{\"x\":1,", 1);
        assert!(serde_json::from_str::<Request>(&pirate).is_err());
        let pirate_op = s.replace("\"op\":{", "\"op\":{\"x\":1,");
        assert!(serde_json::from_str::<Request>(&pirate_op).is_err());
        let chemin = s.replace("abc=", "../../etc");
        assert!(serde_json::from_str::<Request>(&chemin).is_err());
        let op_inconnue = s.replace("\"Capture\"", "\"Shell\"");
        assert!(serde_json::from_str::<Request>(&op_inconnue).is_err());
    }

    #[test]
    fn facts_and_refuse_round_trip() {
        let m = MapId::new("livonia").unwrap();
        for op in [
            Op::Facts { maps: vec![m.clone()] },
            Op::Refuse { uid: Uid::new("abc=").unwrap(), map: m.clone(), reason: "x".into() },
            Op::PublishOccupancy { map: m.clone(), gate: GateId::new("g_liv").unwrap(), count: 2 },
        ] {
            let r = Request { v: PROTOCOL_VERSION, id: 1, tid: None, token: None, op };
            let s = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        }
        let rep = Response {
            v: PROTOCOL_VERSION,
            id: 1,
            reply: Reply::Facts {
                maps: vec![MapFacts {
                    map: m,
                    mods: Some(vec![ModFact { name: "@A".into(), fingerprint: "ff".into() }]),
                    game: None,
                    origin: "running".into(),
                }],
            },
        };
        let s = serde_json::to_string(&rep).unwrap();
        assert_eq!(serde_json::from_str::<Response>(&s).unwrap(), rep);
        assert!(serde_json::from_str::<Response>(&s.replace("\"origin\"", "\"x\":1,\"origin\"")).is_err());
    }
}
