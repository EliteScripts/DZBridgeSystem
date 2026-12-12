//! `serve` mode: reads one JSON request per line on stdin, answers one line on stdout.
//! The node is stateless: every operation is idempotent and protected by the lock (fencing).

use crate::extras;
use crate::facts;
use crate::{gamecfg, globals};
use crate::fsops::{FsError, FsOutcome};
use crate::modfiles::{self, ModError};
use crate::modsdeploy;
use crate::playersdb::{DbError, Outcome, PlayerRow, PlayersDb};
use crate::servers::{self, ServerError};
use dzbs_core::config::{Config, MapConfig};
use dzbs_core::protocol::{Capture, ErrorKind, Op, ServerAction, OutboxEntry, ProbeRow, Reply, Request, Response, Row, RowDigest, MAX_LINE, PROTOCOL_VERSION};
use dzbs_core::{MapId, Tid, Uid};
use std::io::{BufRead, Read, Write};
use std::time::Duration;

pub struct Handler {
    pub config: Config,
    /// Max wait if the DayZ server holds the database.
    pub busy: Duration,
    /// Delay between the two reads of a capture (stability).
    pub settle: Duration,
}

struct Fail(ErrorKind, String);

impl From<DbError> for Fail {
    fn from(e: DbError) -> Self {
        let k = match &e {
            DbError::Missing(_) | DbError::InvalidSchema(_) => ErrorKind::Missing,
            DbError::Busy => ErrorKind::Busy,
            DbError::Conflict(_) => ErrorKind::Conflict,
            DbError::Invariant(_) | DbError::Sql(_) => ErrorKind::Internal,
        };
        Fail(k, e.to_string())
    }
}

impl From<FsError> for Fail {
    fn from(e: FsError) -> Self {
        let k = match &e {
            FsError::BadPath(_) | FsError::TooBig(_) => ErrorKind::Invalid,
            FsError::Conflict(_) => ErrorKind::Conflict,
            FsError::NotRegular(_) | FsError::Verify(_) | FsError::Io(..) => ErrorKind::Internal,
        };
        Fail(k, e.to_string())
    }
}

impl From<ServerError> for Fail {
    fn from(e: ServerError) -> Self {
        let k = match e {
            ServerError::Io(..) => ErrorKind::Internal,
            ServerError::Failed(_) => ErrorKind::Invalid,
        };
        Fail(k, e.to_string())
    }
}

impl From<ModError> for Fail {
    fn from(e: ModError) -> Self {
        match e {
            ModError::Fs(f) => f.into(),
            ModError::StaleToken | ModError::NotFenced => Fail(ErrorKind::StaleToken, e.to_string()),
            ModError::Parse(_) => Fail(ErrorKind::Internal, e.to_string()),
        }
    }
}

fn row_of(r: &Row) -> PlayerRow {
    PlayerRow { alive: r.alive, data: r.data.clone() }
}

fn digest(r: &PlayerRow) -> RowDigest {
    RowDigest { alive: r.alive, len: r.data.len() as u64, sha256: dzbs_core::sha256_hex(&r.data) }
}

fn done(already: bool, soft_skipped: Vec<String>) -> Reply {
    Reply::Done { already, soft_skipped }
}

impl Handler {
    fn map(&self, id: &MapId) -> Result<&MapConfig, Fail> {
        self.config.maps.get(id).ok_or_else(|| Fail(ErrorKind::Invalid, format!("unknown map: {id}")))
    }

    fn db(&self, m: &MapConfig) -> Result<PlayersDb, Fail> {
        Ok(PlayersDb::open(&m.storage_dir.join("players.db"), self.busy)?)
    }

    fn fence(tid: &Option<Tid>, token: Option<u64>) -> Result<(Tid, u64), Fail> {
        match (tid, token) {
            (Some(t), Some(k)) => Ok((t.clone(), k)),
            _ => Err(Fail(ErrorKind::Invalid, "tid and token required".into())),
        }
    }

    pub fn handle(&self, req: &Request) -> Reply {
        if req.v != PROTOCOL_VERSION {
            return Reply::Error { kind: ErrorKind::Invalid, detail: format!("version {} not supported", req.v) };
        }
        match self.dispatch(req) {
            Ok(r) => r,
            Err(Fail(kind, detail)) => Reply::Error { kind, detail },
        }
    }

    fn dispatch(&self, req: &Request) -> Result<Reply, Fail> {
        match &req.op {
            Op::Inspect { uid, source, target } => {
                let (s, t) = (self.map(source)?, self.map(target)?);
                Ok(Reply::Inspect {
                    source: self.db(s)?.read(uid)?.as_ref().map(digest),
                    target: self.db(t)?.read(uid)?.as_ref().map(digest),
                    arrival_present: modfiles::arrival_present(&t.profile_dir, uid)?,
                })
            }
            Op::Probe { uid, maps } => {
                let mut rows = Vec::with_capacity(maps.len());
                for id in maps {
                    let row = self.db(self.map(id)?)?.read(uid)?.as_ref().map(digest);
                    rows.push(ProbeRow { map: id.clone(), row });
                }
                Ok(Reply::Probe { rows })
            }
            Op::PublishHome { uid, home, rev, maps } => {
                let file = match home {
                    None => modfiles::HomeFile { rev: *rev, map_id: String::new(), ip: String::new(), port: 0, name: String::new(), conflict: true },
                    Some(h) => {
                        if h.ip.is_empty() || h.port == 0 {
                            return Err(Fail(ErrorKind::Invalid, format!("map {}: empty residence address", h.map)));
                        }
                        modfiles::HomeFile { rev: *rev, map_id: h.map.to_string(), ip: h.ip.clone(), port: h.port, name: h.name.clone(), conflict: false }
                    }
                };
                let mut already = true;
                for id in maps {
                    already &= modfiles::write_home(&self.map(id)?.profile_dir, uid, &file)? == FsOutcome::AlreadyDone;
                }
                Ok(done(already, vec![]))
            }
            Op::ForgetHome { uid, maps } => {
                let mut already = true;
                for id in maps {
                    already &= modfiles::remove_home(&self.map(id)?.profile_dir, uid)? == FsOutcome::AlreadyDone;
                }
                Ok(done(already, vec![]))
            }
            Op::Lock { uid, maps } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let mut already = true;
                for id in maps {
                    already &= modfiles::lock(&self.map(id)?.profile_dir, uid, &tid, token)? == FsOutcome::AlreadyDone;
                }
                Ok(done(already, vec![]))
            }
            Op::Capture { uid, map } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let m = self.map(map)?;
                modfiles::check_fence(&m.profile_dir, uid, &tid, token)?;
                let first = self.read_capture(m, uid)?;
                std::thread::sleep(self.settle);
                let second = self.read_capture(m, uid)?;
                if first != second {
                    return Err(Fail(ErrorKind::NotReady, "the character changed between two reads".into()));
                }
                Ok(Reply::Captured { capture: second })
            }
            Op::Inject { uid, map, capture, arrival } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let m = self.map(map)?;
                modfiles::check_fence(&m.profile_dir, uid, &tid, token)?;
                // Order: mod files, then players.db row, then arrival order LAST
                // (the mod refuses the connection as long as the arrival order does not exist).
                let rep = extras::install(m, &capture.files)?;
                let o = self.db(m)?.insert(uid, &row_of(&capture.row))?;
                let a = match arrival {
                    Some(a) => modfiles::write_arrival(&m.profile_dir, uid, &tid, a)?,
                    None => FsOutcome::AlreadyDone,
                };
                Ok(done(o == Outcome::AlreadyDone && a == FsOutcome::AlreadyDone, rep.soft_skipped))
            }
            Op::Open { uid, map, arrival } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let m = self.map(map)?;
                modfiles::check_fence(&m.profile_dir, uid, &tid, token)?;
                // Player already arrived (ack still in the outbox): reopening the gate would
                // teleport them again on their next connection.
                if modfiles::arrived_pending(&m.profile_dir, uid, &tid)? {
                    return Ok(done(true, vec![]));
                }
                let a = modfiles::write_arrival(&m.profile_dir, uid, &tid, arrival)?;
                Ok(done(a == FsOutcome::AlreadyDone, vec![]))
            }
            Op::DeleteSource { uid, map, capture } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let m = self.map(map)?;
                modfiles::check_fence(&m.profile_dir, uid, &tid, token)?;
                // Files verified first: a conflict must never leave the row deleted
                // and the files in place (a state the relay could no longer reconcile).
                extras::check_removable(m, &capture.files)?;
                let o = self.db(m)?.delete_if_same(uid, &row_of(&capture.row))?;
                let rep = extras::remove_if_same(m, &capture.files)?;
                Ok(done(o == Outcome::AlreadyDone, rep.soft_skipped))
            }
            Op::Rollback { uid, map, capture } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let m = self.map(map)?;
                modfiles::check_fence(&m.profile_dir, uid, &tid, token)?;
                // Reverse order of the injection: the arrival first, to close the gate on the player.
                modfiles::remove_arrival_of(&m.profile_dir, uid, &tid)?;
                let o = self.db(m)?.delete_if_same(uid, &row_of(&capture.row))?;
                let rep = extras::remove_if_same(m, &capture.files)?;
                Ok(done(o == Outcome::AlreadyDone, rep.soft_skipped))
            }
            Op::Unlock { uid, maps } => {
                let (tid, token) = Self::fence(&req.tid, req.token)?;
                let mut already = true;
                for id in maps {
                    let dir = &self.map(id)?.profile_dir;
                    // The arrival goes BEFORE the lock: never an orphan arrival order that
                    // would teleport the player again on their next connection.
                    match modfiles::remove_arrival_of(dir, uid, &tid) {
                        Ok(o) => already &= o == FsOutcome::AlreadyDone,
                        // Arrival of another transfer: not ours, we do not touch it.
                        Err(modfiles::ModError::NotFenced) => {}
                        Err(e) => return Err(e.into()),
                    }
                    already &= modfiles::unlock(dir, uid, &tid, token)? == FsOutcome::AlreadyDone;
                }
                Ok(done(already, vec![]))
            }
            Op::Poll => {
                let mut entries = Vec::new();
                for (id, m) in &self.config.maps {
                    // The mod infers "relay reachable" from this heartbeat; its failure is never fatal.
                    modfiles::beat(&m.profile_dir);
                    for (name, data) in modfiles::list_outbox(&m.profile_dir)? {
                        entries.push(OutboxEntry { map: id.clone(), name, data });
                    }
                }
                Ok(Reply::Outbox { entries })
            }
            Op::Ack { map, name } => {
                let o = modfiles::ack(&self.map(map)?.profile_dir, name)?;
                Ok(done(o == FsOutcome::AlreadyDone, vec![]))
            }
            Op::Server { map, action } => {
                let ctl = self.map(map)?.server.as_ref().ok_or_else(|| Fail(ErrorKind::Invalid, format!("map {map}: no [server] configured")))?;
                match action {
                    ServerAction::Status => {}
                    ServerAction::Start => {
                        servers::start(ctl)?;
                    }
                    ServerAction::Stop => {
                        servers::stop(ctl)?;
                    }
                }
                Ok(Reply::Server { pids: servers::find(ctl)? })
            }
            Op::Facts { maps } => {
                let mut out = Vec::with_capacity(maps.len());
                for id in maps {
                    out.push(facts::collect(id, self.map(id)?));
                }
                Ok(Reply::Facts { maps: out })
            }
            Op::Refuse { uid, map, reason } => {
                let reason: String = reason.chars().filter(|c| !c.is_control()).take(200).collect();
                let o = modfiles::write_refused(&self.map(map)?.profile_dir, uid, &reason)?;
                Ok(done(o == FsOutcome::AlreadyDone, vec![]))
            }
            Op::PublishOccupancy { map, gate, count } => {
                // Only a gate of this map may receive an occupancy file.
                if !self.config.gates.iter().any(|g| &g.id == gate && &g.map == map) {
                    return Err(Fail(ErrorKind::Invalid, format!("porte {gate} inconnue sur la map {map}")));
                }
                let o = modfiles::write_occupancy(&self.map(map)?.profile_dir, gate, *count)?;
                Ok(done(o == FsOutcome::AlreadyDone, vec![]))
            }
            Op::Game { map, server_json, time_login, write } => {
                let m = self.map(map)?;
                // Only a server.json meant for this very map, and well-formed.
                let v: serde_json::Value = serde_json::from_str(server_json).map_err(|e| Fail(ErrorKind::Invalid, format!("server.json: {e}")))?;
                if v.get("map_id").and_then(|x| x.as_str()) != Some(map.as_str()) || *time_login > 86_400 {
                    return Err(Fail(ErrorKind::Invalid, format!("server.json not for map {map}, or TimeLogin out of range")));
                }
                let mut actions = Vec::new();
                if gamecfg::write_json(m, server_json.as_bytes(), *write).map_err(|e| Fail(ErrorKind::Internal, e.to_string()))? {
                    actions.push(format!("{map}: server.json {}", if *write { "written" } else { "would change" }));
                }
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                match globals::apply(m, *time_login, *write, stamp).map_err(|e| Fail(ErrorKind::Internal, e.to_string()))? {
                    globals::Outcome::Unchanged => {}
                    globals::Outcome::Changed { from, .. } => actions.push(format!("{map}: TimeLogin {from} → {time_login} s{}", if *write { "" } else { " (dry run)" })),
                }
                Ok(Reply::Game { actions })
            }
            Op::Mods { mods, keys, write } => {
                let host = &self.config.mods.as_ref().ok_or_else(|| Fail(ErrorKind::Invalid, "no [mods] section in the node's config".into()))?.host_dir;
                let mut actions = Vec::new();
                for (id, m) in &self.config.maps {
                    let Some(ctl) = &m.server else { continue };
                    modsdeploy::deploy(host, &ctl.dir, id.as_str(), mods, keys, *write, &mut actions).map_err(|e| match e {
                        modsdeploy::DeployError::BadName(_) => Fail(ErrorKind::Invalid, e.to_string()),
                        modsdeploy::DeployError::Io(..) => Fail(ErrorKind::Internal, e.to_string()),
                    })?;
                }
                Ok(Reply::Mods { actions })
            }
        }
    }

    /// Reads the character + files; refuses an unsaved character (empty row or dead).
    fn read_capture(&self, m: &MapConfig, uid: &Uid) -> Result<Capture, Fail> {
        let row = self.db(m)?.read(uid)?.ok_or_else(|| Fail(ErrorKind::Missing, "no row for this uid at the source".into()))?;
        if !row.alive || row.data.is_empty() {
            return Err(Fail(ErrorKind::NotReady, "character not saved or dead (Alive=0 or empty blob)".into()));
        }
        let files = extras::collect(m, &self.config.player_files, uid)?;
        Ok(Capture { row: Row { alive: row.alive, data: row.data }, files })
    }
}

/// stdio loop. A line that is too long or unreadable ends the session (no resynchronisation).
pub fn serve<R: BufRead, W: Write>(h: &Handler, mut input: R, mut output: W) -> std::io::Result<()> {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = Read::take(&mut input, MAX_LINE as u64 + 1).read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let (resp, fatal) = if buf.len() > MAX_LINE {
            (Response { v: PROTOCOL_VERSION, id: 0, reply: Reply::Error { kind: ErrorKind::Invalid, detail: "line too long".into() } }, true)
        } else {
            match serde_json::from_slice::<Request>(&buf) {
                Ok(req) => (Response { v: PROTOCOL_VERSION, id: req.id, reply: h.handle(&req) }, false),
                Err(e) => (Response { v: PROTOCOL_VERSION, id: 0, reply: Reply::Error { kind: ErrorKind::Invalid, detail: format!("invalid request: {e}") } }, true),
            }
        };
        let mut line = serde_json::to_vec(&resp).map_err(std::io::Error::other)?;
        line.push(b'\n');
        output.write_all(&line)?;
        output.flush()?;
        if fatal {
            return Ok(());
        }
    }
}
