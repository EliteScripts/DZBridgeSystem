//! State engine: reads the mod outboxes and advances each transfer one step per tick.
//!
//! Principles:
//! - the journal is written BEFORE acknowledging a mod message, and before any further step;
//! - every call to the node is idempotent: when in doubt (timeout, cut), replay;
//! - capture only happens after the mod's save acknowledgement (`saved`);
//! - any data divergence = conflict: lock kept, nothing forced, the admin decides;
//! - residence map: journal first, markers next; a transfer only
//!   releases its locks once the markers of all maps point to the target.

use crate::journal::{Home, Journal, JournalError, Snapshot, Transfer};
use crate::link::{LinkError, NodeLink};
use dzbs_core::config::{Config, Conformity};
use dzbs_core::protocol::{Arrival, Capture, ErrorKind, File, FileRoot, HomeAddr, MapFacts, Op, OutboxEntry, Reply, Row};
use dzbs_core::{FailReason, MapId, Tid, TransferState, Uid};
use serde::Deserialize;
use std::collections::HashMap;
use tracing::{info, warn};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Journal(#[from] JournalError),
}

/// Mod messages (untrusted data: revalidated here).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReqMsg {
    uid: Uid,
    gate: dzbs_core::GateId,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UidMsg {
    uid: Uid,
}


#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TidMsg {
    uid: Uid,
    tid: Tid,
}

/// Result of a call to the node, as seen by the engine.
enum Call {
    Ok(Reply),
        /// Retry on the next tick (timeout, cut, busy database, character not ready yet).
    Retry(String),
        /// Final error returned by the node.
    Fail(ErrorKind, String),
}

pub struct Engine<L: NodeLink> {
    pub journal: Journal,
    config: Config,
    link: L,
    new_tid: Box<dyn FnMut() -> std::io::Result<Tid>>,
        /// Unreadable messages seen, by (map, name): the mod may still be writing them.
    unreadable: HashMap<(dzbs_core::MapId, String), u32>,
        /// Fingerprint of the target row at the first arrival ack seen, per transfer. In memory:
        /// lost on restart, it is read again; the mod repeats `Save()` while the arrival order
        /// exists, so a later change always ends up coming.
    arrival_seen: HashMap<Tid, String>,
        /// Last occupancy received per mod gate: (players, instant). In memory only.
    occupancy: HashMap<dzbs_core::GateId, (u32, i64)>,
        /// Opposite maps whose occupancy publication fails: (since, last attempt).
    occ_fail: HashMap<dzbs_core::MapId, (i64, i64)>,
        /// The last outbox read failed: warn once, then once again on recovery.
    poll_down: bool,
}

/// Beyond this, an unpublishable occupancy is dropped (acknowledged): it is stale anyway.
const OCC_GIVE_UP_SECS: i64 = 60;
/// Minimum gap between two attempts to an unresponsive opposite map (does not slow transfers down).
const OCC_RETRY_SECS: i64 = 10;
/// Plausible number of players in a gate zone (bound against a forged file).
const OCC_MAX: u32 = 1000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OccMsg {
    gate: dzbs_core::GateId,
    count: u32,
}

/// Number of consecutive unreadable reads before rejecting a message
/// (a mod write in progress must not lose a request).
const UNREADABLE_GRACE: u32 = 3;

/// Random tid (128 bits) from the kernel.
pub fn random_tid() -> std::io::Result<Tid> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(Tid::from_bytes(b))
}

fn encode_name(f: &File) -> String {
    let root = match f.root {
        FileRoot::Terje => 'T',
        FileRoot::Storage => 'S',
        FileRoot::Profile => 'P',
    };
    format!("{root}{}:{}", u8::from(f.soft), f.rel)
}

pub(crate) fn decode_files(files: &[(String, Vec<u8>)]) -> Result<Vec<File>, JournalError> {
    files
        .iter()
        .map(|(name, data)| {
            let bad = || JournalError::Corrupt(format!("nom de fichier de snapshot {name}"));
            let (head, rel) = name.split_once(':').ok_or_else(bad)?;
            let root = match head.get(..1) {
                Some("T") => FileRoot::Terje,
                Some("S") => FileRoot::Storage,
                Some("P") => FileRoot::Profile,
                _ => return Err(bad()),
            };
            let soft = match head.get(1..) {
                Some("1") => true,
                Some("0") => false,
                _ => return Err(bad()),
            };
            Ok(File { root, rel: rel.to_owned(), data: data.clone(), soft })
        })
        .collect()
}

/// Compliance verdict: `Ok` if the target accepts the source's stuff, otherwise the refusal message.
fn compare_facts(src: &MapFacts, dst: &MapFacts, config: &Config) -> Result<(), String> {
    let label = config.maps.get(&dst.map).and_then(|m| m.name.clone()).unwrap_or_else(|| dst.map.to_string());
    let (Some(sm), Some(dm)) = (&src.mods, &dst.mods) else { return Err(format!("{label}: compliance cannot be verified")) };
    let (Some(sg), Some(dg)) = (&src.game, &dst.game) else { return Err(format!("{label}: compliance cannot be verified")) };
    if sg != dg {
        return Err(format!("{label}: different game version"));
    }
    for m in sm {
        if m.fingerprint == ABSENT_FINGERPRINT {
            return Err(format!("{label}: mod {} cannot be verified", m.name));
        }
        match dm.iter().find(|d| mod_key(&d.name) == mod_key(&m.name)) {
            None => return Err(format!("{label}: mod {} absent", m.name)),
            Some(d) if d.fingerprint == ABSENT_FINGERPRINT => return Err(format!("{label}: mod {} absent", m.name)),
            Some(d) if d.fingerprint != m.fingerprint => return Err(format!("{label}: mod {} differs", m.name)),
            Some(_) => {}
        }
    }
    Ok(())
}

/// Comparison key of a mod: last element of the `-mod=` path, case-insensitive (`@CF`,
/// `mods/@CF` and `C:\\srv\\@cf` denote the same mod from one instance to the next).
fn mod_key(name: &str) -> String {
    name.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(name).to_lowercase()
}

/// Fingerprint of a missing mod folder (see `dzbs-node` `facts::ABSENT`).
const ABSENT_FINGERPRINT: &str = "absent";

impl<L: NodeLink> Engine<L> {
    pub fn new(journal: Journal, config: Config, link: L, new_tid: Box<dyn FnMut() -> std::io::Result<Tid>>) -> Self {
        Engine { journal, config, link, new_tid, unreadable: HashMap::new(), arrival_seen: HashMap::new(), occupancy: HashMap::new(), occ_fail: HashMap::new(), poll_down: false }
    }

    fn ttl(&self) -> u64 {
        self.config.relay.as_ref().map_or(120, |r| r.lock_ttl_secs)
    }

    fn capture_timeout(&self) -> i64 {
        self.config.relay.as_ref().map_or(300, |r| i64::try_from(r.capture_timeout_secs).unwrap_or(i64::MAX))
    }

    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Call {
        match self.link.call(tid, token, op) {
            Ok(Reply::Error { kind: ErrorKind::Busy | ErrorKind::NotReady | ErrorKind::Internal, detail }) => Call::Retry(detail),
            Ok(Reply::Error { kind, detail }) => Call::Fail(kind, detail),
            Ok(r) => Call::Ok(r),
            Err(e @ (LinkError::Down(_) | LinkError::Timeout | LinkError::Protocol(_))) => Call::Retry(e.to_string()),
        }
    }

    /// One tick: mod messages, late residence markers, then one step per live transfer.
    pub fn tick(&mut self, now: i64) -> Result<(), EngineError> {
        self.poll(now)?;
        for h in self.journal.unpublished_homes()? {
            self.publish_home(&h, None)?;
        }
        for t in self.journal.live()? {
            self.step(&t, now)?;
        }
        Ok(())
    }

    fn poll(&mut self, now: i64) -> Result<(), EngineError> {
        let entries = match self.call(None, None, Op::Poll) {
            Call::Ok(Reply::Outbox { entries }) => {
                if std::mem::take(&mut self.poll_down) {
                    info!("outboxes readable again");
                }
                entries
            }
            Call::Ok(other) => {
                warn!(?other, "unexpected reply to Poll");
                return Ok(());
            }
            Call::Retry(d) | Call::Fail(_, d) => {
                if !std::mem::replace(&mut self.poll_down, true) {
                    warn!(detail = %d, "cannot read the outboxes (logged once until they are readable again)");
                }
                return Ok(());
            }
        };
        // Forget unreadable messages that disappeared from the outbox.
        self.unreadable.retain(|k, _| entries.iter().any(|e| e.map == k.0 && e.name == k.1));
        for e in entries {
            if self.handle_message(&e, now)? {
                self.unreadable.remove(&(e.map.clone(), e.name.clone()));
                // Acknowledge only after a durable write to the journal.
                if let Call::Retry(d) | Call::Fail(_, d) = self.call(None, None, Op::Ack { map: e.map.clone(), name: e.name.clone() }) {
                    warn!(name = %e.name, detail = %d, "acknowledgement deferred");
                }
            }
        }
        Ok(())
    }

    /// Returns true if the message can be acknowledged (processed or definitively rejected).
    fn handle_message(&mut self, e: &OutboxEntry, now: i64) -> Result<bool, EngineError> {
        if e.name.starts_with("req_") {
            let Ok(m) = serde_json::from_slice::<ReqMsg>(&e.data) else {
                return Ok(self.give_up_unreadable(e, "unreadable request rejected"));
            };
            let Some(gate) = self.config.gates.iter().find(|g| g.id == m.gate && g.map == e.map) else {
                warn!(gate = %m.gate, map = %e.map, "unknown gate on this map: request rejected");
                return Ok(true);
            };
            // Defence: only the resident character of this map may leave from here.
            if let Some(h) = self.journal.home(&m.uid)? {
                if h.map.as_ref() != Some(&e.map) {
                    warn!(uid = %m.uid, map = %e.map, home = ?h.map, "request from outside the residence map rejected");
                    return Ok(true);
                }
            }
            let target = gate.links_to.clone();
            let tid = match (self.new_tid)() {
                Ok(t) => t,
                Err(err) => {
                    warn!(%err, "cannot generate tid: request deferred");
                    return Ok(false);
                }
            };
            match self.journal.create(&tid, &m.uid, &e.map, &target, now) {
                Ok(()) => info!(%tid, uid = %m.uid, from = %e.map, to = %target, "transfer requested"),
                Err(JournalError::AlreadyActive) => warn!(uid = %m.uid, "transfer already active: request ignored"),
                Err(err) => return Err(err.into()),
            }
            return Ok(true);
        }
        if e.name.starts_with("hello_") {
            let Ok(m) = serde_json::from_slice::<UidMsg>(&e.data) else {
                return Ok(self.give_up_unreadable(e, "unreadable residence request rejected"));
            };
            return self.hello(&m.uid, &e.map, now);
        }
        if e.name.starts_with("saved_") {
            let Ok(m) = serde_json::from_slice::<TidMsg>(&e.data) else {
                return Ok(self.give_up_unreadable(e, "unreadable save acknowledgement rejected"));
            };
            for t in self.journal.live()? {
                // Bound to the lock: a replayed ack from an old transfer is worthless.
                if t.tid == m.tid && t.uid == m.uid && t.source == e.map && t.state == TransferState::Locked && self.journal.mark_saved(&t.tid, now)? {
                    info!(tid = %t.tid, "disconnect save confirmed");
                }
            }
            return Ok(true);
        }
        if e.name.starts_with("cancel_") {
            let Ok(m) = serde_json::from_slice::<TidMsg>(&e.data) else {
                return Ok(self.give_up_unreadable(e, "unreadable cancellation rejected"));
            };
            // Cancellation by the player BEFORE any departure: nothing was saved or copied,
            // the lock is simply released. After the `saved` ack, it is ignored.
            for t in self.journal.live()? {
                if t.tid == m.tid && t.uid == m.uid && t.source == e.map && t.state == TransferState::Locked && t.saved_at.is_none() {
                    if let Some(token) = t.lock_token {
                        self.abort_before_capture(&t, token, now, "cancelled by the player")?;
                    }
                }
            }
            return Ok(true);
        }
        if e.name.starts_with("arrived_") {
            let Ok(m) = serde_json::from_slice::<TidMsg>(&e.data) else {
                return Ok(self.give_up_unreadable(e, "unreadable arrival acknowledgement rejected"));
            };
            let mut t = match self.journal.get(&m.tid) {
                Ok(t) => t,
                Err(JournalError::NotFound) => return Ok(true),
                Err(err) => return Err(err.into()),
            };
            if t.uid != m.uid || t.target != e.map {
                warn!(tid = %m.tid, "inconsistent arrival acknowledgement rejected");
                return Ok(true);
            }
            // Recovery after a crash between Open and the switch to Injected: the arrival order of this
            // tid only exists after Open, which only follows the removal of the source. An
            // arrived player therefore proves the injection was done; replaying the step would see its row already
            // modified by the game and wrongly conclude a conflict.
            if t.state == TransferState::Captured {
                let Some(token) = t.lock_token else { return Ok(false) };
                self.journal.advance(&t.tid, token, TransferState::Captured, TransferState::Injected, now, "arrival observed: injection already done")?;
                self.journal.set_home(&t.uid, Some(&t.target), now, &format!("transfer {} injected", t.tid))?;
                info!(tid = %t.tid, "arrival observed before the injection finished: resuming");
                t = self.journal.get(&m.tid)?;
            }
            if t.state != TransferState::Injected {
                return Ok(t.state.is_terminal());
            }
            // `Save()` (CharacterSave, native) is not guaranteed synchronous, and a periodic save
            // prior to arrival also changes the row. Only a change AFTER the ack proves the
            // arrival position in the database: the fingerprint is taken at the first ack seen,
            // then we wait for it to change (the mod repeats `Save()` until closure).
            // Until then the arrival order stays in place: a reconnection replays the arrival.
            let sha = match self.call(None, None, Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() }) {
                Call::Ok(Reply::Inspect { target: Some(d), .. }) => d.sha256,
                _ => return Ok(false),
            };
            match self.arrival_seen.get(&t.tid) {
                Some(base) if base != &sha => {}
                Some(_) => return Ok(false),
                None => {
                    info!(tid = %t.tid, "arrival acknowledged: closing at the character's next save");
                    self.arrival_seen.insert(t.tid.clone(), sha);
                    return Ok(false);
                }
            }
            // End: release the locks, then close. Otherwise keep the message to retry.
            let done = self.complete(&t, now)?;
            if done {
                self.arrival_seen.remove(&t.tid);
            }
            return Ok(done);
        }
        if e.name.starts_with("occ_") {
            return Ok(self.occupancy_msg(e, now));
        }
        warn!(name = %e.name, "unknown outbox file rejected");
        Ok(true)
    }

    /// Occupancy of a gate of this map, published on the opposite map (smoke). Informative:
    /// never reports an error to the engine, never affects a transfer. Returns true to acknowledge
    /// (published, rejected, or opposite map unreachable for too long).
    fn occupancy_msg(&mut self, e: &OutboxEntry, now: i64) -> bool {
        let Ok(m) = serde_json::from_slice::<OccMsg>(&e.data) else {
            return self.give_up_unreadable(e, "unreadable occupancy rejected");
        };
        let Some(gate) = self.config.gates.iter().find(|g| g.id == m.gate && g.map == e.map) else {
            warn!(gate = %m.gate, map = %e.map, "unknown gate on this map: occupancy rejected");
            return true;
        };
        if m.count > OCC_MAX {
            warn!(gate = %m.gate, count = m.count, "absurd occupancy rejected");
            return true;
        }
        // Opposite gate: the one in `links_to` leading to this map. Without it, nothing to display.
        let target = gate.links_to.clone();
        let Some(opposite) = self.config.arrival_gate(&e.map, &target).map(|g| g.id.clone()) else {
            return true;
        };
        self.occupancy.insert(m.gate.clone(), (m.count, now));
        if let Some(&(since, last)) = self.occ_fail.get(&target) {
            if now - since > OCC_GIVE_UP_SECS {
                self.occ_fail.remove(&target);
                warn!(map = %target, "opposite map unreachable for over 60 s: occupancy dropped");
                return true;
            }
            if now - last < OCC_RETRY_SECS {
                return false;
            }
        }
        match self.call(None, None, Op::PublishOccupancy { map: target.clone(), gate: opposite, count: m.count }) {
            Call::Ok(Reply::Done { .. }) => {
                self.occ_fail.remove(&target);
                true
            }
            Call::Ok(_) | Call::Retry(_) | Call::Fail(..) => {
                let since = self.occ_fail.get(&target).map_or(now, |f| f.0);
                self.occ_fail.insert(target, (since, now));
                false
            }
        }
    }

    /// Unreadable message: wait until it has been read unreadable `UNREADABLE_GRACE` times before rejecting it.
    fn give_up_unreadable(&mut self, e: &OutboxEntry, what: &str) -> bool {
        let n = self.unreadable.entry((e.map.clone(), e.name.clone())).or_insert(0);
        *n += 1;
        if *n < UNREADABLE_GRACE {
            return false;
        }
        warn!(name = %e.name, map = %e.map, "{what}");
        true
    }

    /// Player connecting on `from` without a residence marker. Returns true to acknowledge.
    fn hello(&mut self, uid: &Uid, from: &MapId, now: i64) -> Result<bool, EngineError> {
        if let Some(h) = self.journal.home(uid)? {
            // Already known: marker lost or not yet written on this map → republish.
            return self.publish_home(&h, None);
        }
        if self.journal.live()?.iter().any(|t| &t.uid == uid) {
            return Ok(true); // transfer in progress: the locks decide
        }
        let maps: Vec<MapId> = self.config.maps.keys().cloned().collect();
        let rows = match self.call(None, None, Op::Probe { uid: uid.clone(), maps }) {
            Call::Ok(Reply::Probe { rows }) => rows,
            Call::Ok(other) => {
                warn!(?other, "unexpected reply to Probe");
                return Ok(false);
            }
            Call::Retry(d) | Call::Fail(_, d) => {
                warn!(%uid, detail = %d, "character lookup deferred");
                return Ok(false);
            }
        };
        let found: Vec<&MapId> = rows.iter().filter(|r| r.row.is_some()).map(|r| &r.map).collect();
        let (home, detail) = match found.as_slice() {
            [one] => (Some((*one).clone()), format!("character found on {one} (connection on {from})")),
            // No character anywhere: it resides on the map it just joined.
            [] => (Some(from.clone()), format!("new player, residence {from}")),
            many => {
                let list = many.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ");
                warn!(%uid, maps = %list, "CONFLICT: character on several maps, admin decision required");
                (None, format!("character on several maps: {list}"))
            }
        };
        self.journal.set_home(uid, home.as_ref(), now, &detail)?;
        info!(%uid, home = ?home, "{detail}");
        if let Some(h) = self.journal.home(uid)? {
            self.publish_home(&h, None)?;
        }
        // Acknowledged even if publication fails: it is replayed on every tick.
        Ok(true)
    }

    /// Copies the residence into the markers of `only` (or of all maps, which then marks
    /// the published revision). Map by map: a map that is down does not block the others.
    /// Returns true if all targeted maps are up to date.
    fn publish_home(&mut self, h: &Home, only: Option<&[MapId]>) -> Result<bool, EngineError> {
        let maps: Vec<MapId> = match only {
            Some(m) => m.to_vec(),
            None => self.config.maps.keys().cloned().collect(),
        };
        let home = match &h.map {
            None => None,
            Some(id) => match self.config.maps.get(id).map(|m| (m, m.address.clone(), m.port)) {
                Some((m, Some(ip), Some(port))) => Some(HomeAddr { map: id.clone(), ip, port, name: m.name.clone().unwrap_or_else(|| id.to_string()) }),
                _ => {
                    warn!(uid = %h.uid, map = %id, "residence not publishable: address/port missing from config");
                    return Ok(false);
                }
            },
        };
        let mut all = true;
        for map in maps {
            let op = Op::PublishHome { uid: h.uid.clone(), home: home.clone(), rev: h.rev, maps: vec![map.clone()] };
            if let Call::Retry(d) | Call::Fail(_, d) = self.call(None, None, op) {
                warn!(uid = %h.uid, %map, detail = %d, "residence publication deferred");
                all = false;
            }
        }
        if all && only.is_none() {
            self.journal.mark_home_published(&h.uid, h.rev)?;
        }
        Ok(all)
    }

    fn complete(&mut self, t: &Transfer, now: i64) -> Result<bool, EngineError> {
        let Some(token) = t.lock_token else { return Ok(false) };
        // The residence (handed to the target from Injected) must be published on the source and the target
        // BEFORE removing the locks: otherwise a player joining the source would be accepted there
        // without a character (new character). The other maps follow via the tick's republication:
        // a stale marker there only redirects to the source, which redirects to the target.
        self.journal.set_home(&t.uid, Some(&t.target), now, &format!("transfert {}", t.tid))?;
        match self.journal.home(&t.uid)? {
            Some(h) if h.map.as_ref() == Some(&t.target) => {
                let ends = [t.source.clone(), t.target.clone()];
                if !h.published && !self.publish_home(&h, Some(&ends))? {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        }
        let maps = vec![t.source.clone(), t.target.clone()];
        match self.call(Some(&t.tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
            Call::Ok(_) => {
                self.journal.advance(&t.tid, token, TransferState::Injected, TransferState::Completed, now, "player arrived, locks released")?;
                info!(tid = %t.tid, "transfer completed");
                Ok(true)
            }
            Call::Retry(d) | Call::Fail(_, d) => {
                warn!(tid = %t.tid, detail = %d, "lock release deferred");
                Ok(false)
            }
        }
    }

    /// Compliance check before the lock. `true`: we may lock. `false`: transfer
    /// refused (Failed/Rejected) or pending (retry on the next tick); nothing was touched.
    fn conformity_ok(&mut self, t: &Transfer, now: i64) -> Result<bool, EngineError> {
        if self.config.relay.as_ref().is_some_and(|r| r.conformity == Conformity::Off) {
            return Ok(true);
        }
        let verdict = match self.call(None, None, Op::Facts { maps: vec![t.source.clone(), t.target.clone()] }) {
            Call::Ok(Reply::Facts { maps }) => match (maps.iter().find(|f| f.map == t.source), maps.iter().find(|f| f.map == t.target)) {
                (Some(s), Some(g)) => compare_facts(s, g, &self.config),
                _ => Err("compliance cannot be verified".to_owned()),
            },
            Call::Ok(other) => {
                warn!(tid = %t.tid, ?other, "unexpected reply to Facts");
                return self.conformity_pending(t, now);
            }
            Call::Retry(d) | Call::Fail(_, d) => {
                warn!(tid = %t.tid, detail = %d, "compliance facts unavailable");
                return self.conformity_pending(t, now);
            }
        };
        let Err(reason) = verdict else { return Ok(true) };
        self.refuse(t, now, &reason)?;
        Ok(false)
    }

    /// Facts unavailable: wait, then refuse as "cannot be verified" after the capture delay.
    fn conformity_pending(&mut self, t: &Transfer, now: i64) -> Result<bool, EngineError> {
        if now - t.created_at > self.capture_timeout() {
            self.refuse(t, now, "compliance cannot be verified")?;
        }
        Ok(false)
    }

    /// Drops the refusal for the mod (on the source), then closes the transfer. Refuse in Retry: we retry.
    fn refuse(&mut self, t: &Transfer, now: i64, reason: &str) -> Result<(), EngineError> {
        match self.call(None, None, Op::Refuse { uid: t.uid.clone(), map: t.source.clone(), reason: reason.to_owned() }) {
            Call::Ok(Reply::Done { .. }) => {
                self.journal.fail(&t.tid, FailReason::Rejected, now, reason)?;
                warn!(tid = %t.tid, %reason, "travel refused (compliance)");
            }
            Call::Ok(other) => warn!(tid = %t.tid, reply = ?other, "refusal drop: unexpected reply, retrying on next tick"),
            Call::Retry(d) | Call::Fail(_, d) => warn!(tid = %t.tid, detail = %d, "refusal drop deferred"),
        }
        Ok(())
    }

    fn lock_maps(&mut self, t: &Transfer, token: u64) -> Call {
        let maps = vec![t.source.clone(), t.target.clone()];
        self.call(Some(&t.tid), Some(token), Op::Lock { uid: t.uid.clone(), maps })
    }

    fn conflict(&mut self, t: &Transfer, now: i64, detail: &str) -> Result<(), EngineError> {
        warn!(tid = %t.tid, %detail, "CONFLICT: lock kept, admin decision required");
        self.journal.fail(&t.tid, FailReason::Conflict, now, detail)?;
        Ok(())
    }

    fn step(&mut self, t: &Transfer, now: i64) -> Result<(), EngineError> {
        match (t.state, t.lock_token) {
            (TransferState::Pending, _) => {
                // No lock until the maps' compliance is established (§9.1).
                if !self.conformity_ok(t, now)? {
                    return Ok(());
                }
                self.journal.lock(&t.tid, self.ttl(), now)?;
            }
            (TransferState::Locked, Some(token)) => self.step_locked(t, token, now)?,
            (TransferState::Captured, Some(token)) => self.step_captured(t, token, now)?,
            (TransferState::Injected, Some(token)) | (TransferState::Failed, Some(token)) => {
                // Waiting for arrival, or conflict: keep the locks.
                if let Call::Ok(_) = self.lock_maps(t, token) {
                    let _ = self.journal.renew(&t.tid, token, self.ttl(), now);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn step_locked(&mut self, t: &Transfer, token: u64, now: i64) -> Result<(), EngineError> {
        match self.lock_maps(t, token) {
            Call::Ok(_) => {
                self.journal.renew(&t.tid, token, self.ttl(), now)?;
            }
            Call::Fail(ErrorKind::StaleToken, d) => return self.conflict(t, now, &format!("lock taken over by another transfer: {d}")),
            Call::Fail(_, d) | Call::Retry(d) => {
                warn!(tid = %t.tid, detail = %d, "lock placement deferred");
                return Ok(());
            }
        }
        let Some(saved_at) = t.saved_at else {
            if now - t.created_at > self.capture_timeout() {
                return self.abort_before_capture(t, token, now, "no save acknowledgement within the delay");
            }
            return Ok(());
        };
        match self.call(Some(&t.tid), Some(token), Op::Capture { uid: t.uid.clone(), map: t.source.clone() }) {
            Call::Ok(Reply::Captured { capture }) => {
                let snap = Snapshot { blob: capture.row.data.clone(), files: capture.files.iter().map(|f| (encode_name(f), f.data.clone())).collect() };
                if !capture.row.alive {
                    return self.conflict(t, now, "capture of a dead character");
                }
                self.journal.capture(&t.tid, token, &snap, now)?;
                info!(tid = %t.tid, bytes = snap.blob.len(), files = snap.files.len(), "character captured");
            }
            Call::Ok(other) => warn!(?other, "unexpected reply to Capture"),
            Call::Retry(d) => {
                if now - saved_at > self.capture_timeout() {
                    return self.abort_before_capture(t, token, now, &format!("capture impossible within the delay: {d}"));
                }
            }
            Call::Fail(kind, d) => return self.conflict(t, now, &format!("capture refused ({kind:?}): {d}")),
        }
        Ok(())
    }

    /// After capture, arrival gate never opened: removes the copy from the target (only if
    /// it is exactly ours), releases the locks, RolledBack failure. Otherwise: conflict.
    fn rollback_after_capture(&mut self, t: &Transfer, token: u64, capture: &Capture, now: i64, why: &str) -> Result<(), EngineError> {
        match self.call(Some(&t.tid), Some(token), Op::Rollback { uid: t.uid.clone(), map: t.target.clone(), capture: capture.clone() }) {
            Call::Ok(_) => {}
            Call::Retry(d) => {
                warn!(tid = %t.tid, detail = %d, "copy removal deferred");
                return Ok(());
            }
            // Replay after an executed Unlock whose reply was lost: our locks are already
            // removed, so the node refuses the token. One active transfer per player (journal):
            // no other transfer could have taken the lock. We observe the real state: without a copy
            // on the target and with the source row, the cancellation is done; otherwise, conflict.
            Call::Fail(ErrorKind::StaleToken, d) => {
                return match self.call(None, None, Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() }) {
                    Call::Ok(Reply::Inspect { source: Some(_), target: None, .. }) => {
                        self.journal.fail(&t.tid, FailReason::RolledBack, now, why)?;
                        warn!(tid = %t.tid, %why, "transfer cancelled (locks already released), player stayed on the source");
                        Ok(())
                    }
                    Call::Ok(Reply::Inspect { .. }) => self.conflict(t, now, &format!("{why}; copy removal refused (StaleToken): {d}")),
                    Call::Ok(_) | Call::Retry(_) => Ok(()),
                    Call::Fail(kind, d2) => self.conflict(t, now, &format!("inspection refused ({kind:?}): {d2}")),
                };
            }
            Call::Fail(kind, d) => return self.conflict(t, now, &format!("{why}; copy removal refused ({kind:?}): {d}")),
        }
        let maps = vec![t.source.clone(), t.target.clone()];
        match self.call(Some(&t.tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
            Call::Ok(_) => {
                self.journal.fail(&t.tid, FailReason::RolledBack, now, why)?;
                warn!(tid = %t.tid, %why, "transfer cancelled, player stayed on the source (most recent version)");
            }
            Call::Retry(d) | Call::Fail(_, d) => warn!(tid = %t.tid, detail = %d, "cancellation deferred"),
        }
        Ok(())
    }

    /// Before capture nothing was written: release the locks and hand control back to the player.
    fn abort_before_capture(&mut self, t: &Transfer, token: u64, now: i64, why: &str) -> Result<(), EngineError> {
        let maps = vec![t.source.clone(), t.target.clone()];
        match self.call(Some(&t.tid), Some(token), Op::Unlock { uid: t.uid.clone(), maps }) {
            Call::Ok(_) => {
                self.journal.fail(&t.tid, FailReason::RolledBack, now, why)?;
                warn!(tid = %t.tid, %why, "transfer cancelled, player stayed on the source");
            }
            Call::Retry(d) | Call::Fail(_, d) => warn!(tid = %t.tid, detail = %d, "cancellation deferred"),
        }
        Ok(())
    }

    fn step_captured(&mut self, t: &Transfer, token: u64, now: i64) -> Result<(), EngineError> {
        let snap = self.journal.snapshot(&t.tid)?;
        let capture = Capture { row: Row { alive: true, data: snap.blob.clone() }, files: decode_files(&snap.files)? };
        let want = dzbs_core::sha256_hex(&snap.blob);
        let Some(gate) = self.config.arrival_gate(&t.source, &t.target) else {
            return self.conflict(t, now, "no arrival gate configured");
        };
        let arrival = Arrival { gate: gate.id.clone(), position: gate.position };

        // Reconciliation: real state before any write.
        let (src, dst) = match self.call(None, None, Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() }) {
            Call::Ok(Reply::Inspect { source, target, .. }) => (source, target),
            Call::Ok(_) | Call::Retry(_) => return Ok(()),
            Call::Fail(kind, d) => return self.conflict(t, now, &format!("inspection refused ({kind:?}): {d}")),
        };
        if let Some(d) = &dst {
            if d.sha256 != want {
                return self.conflict(t, now, "the target already contains another version of this player");
            }
        }
        if let Some(s) = &src {
            if s.sha256 != want {
                // Late hive write on the source: the arrival gate is not open
                // (Open comes after the source removal), nobody played the copy.
                // We remove our copy from the target and cancel: the player stays on the source.
                return self.rollback_after_capture(t, token, &capture, now, "the source changed after the capture");
            }
        }
        if src.is_none() && dst.is_none() {
            return self.conflict(t, now, "player absent from both maps: restoration from the snapshot required");
        }

        // Order: copy to the target (gate closed), source removal, THEN gate
        // opening. This way two playable copies never coexist.
        let steps = [
            Op::Inject { uid: t.uid.clone(), map: t.target.clone(), capture: capture.clone(), arrival: None },
            Op::DeleteSource { uid: t.uid.clone(), map: t.source.clone(), capture: capture.clone() },
            Op::Open { uid: t.uid.clone(), map: t.target.clone(), arrival },
        ];
        // Recovery: Inject writes the files BEFORE the row, so a present copy (same sha)
        // proves the step done. DeleteSource is always replayed (idempotent): an
        // absent source row does not prove its mod files were removed.
        for (i, op) in steps.into_iter().enumerate() {
            if i == 0 && dst.is_some() {
                continue;
            }
            match self.call(Some(&t.tid), Some(token), op) {
                Call::Ok(Reply::Done { soft_skipped, .. }) => {
                    if !soft_skipped.is_empty() {
                        warn!(tid = %t.tid, ?soft_skipped, "index files not installed (taken by another player)");
                        // Kept in the history: a log line alone is lost with the log rotation.
                        let what = if i == 0 { "not installed on the target" } else { "left on the source" };
                        self.journal.note(&t.tid, token, now, &format!("soft files {what} (conflict): {}", soft_skipped.join(", ")))?;
                    }
                }
                Call::Ok(_) | Call::Retry(_) => return Ok(()),
                // The source was rewritten between inspection and removal: same case as above.
                // Removing the copy is only safe if the source still has its row: we check.
                Call::Fail(ErrorKind::Conflict, d) if i == 1 => {
                    return match self.call(None, None, Op::Inspect { uid: t.uid.clone(), source: t.source.clone(), target: t.target.clone() }) {
                        Call::Ok(Reply::Inspect { source: Some(_), .. }) => self.rollback_after_capture(t, token, &capture, now, "the source changed during the transfer"),
                        Call::Ok(Reply::Inspect { source: None, .. }) => self.conflict(t, now, &format!("source deleted but mod files modified: {d}")),
                        Call::Ok(_) | Call::Retry(_) => Ok(()),
                        Call::Fail(kind, d2) => self.conflict(t, now, &format!("inspection refused ({kind:?}): {d2}")),
                    };
                }
                Call::Fail(kind, d) => return self.conflict(t, now, &format!("write refused ({kind:?}): {d}")),
            }
        }
        self.journal.advance(&t.tid, token, TransferState::Captured, TransferState::Injected, now, &format!("target written, source deleted (sha256 {want})"))?;
        // The character now only exists on the target: residence follows immediately
        // (replayed by complete() if a crash occurs between the two).
        self.journal.set_home(&t.uid, Some(&t.target), now, &format!("transfer {} injected", t.tid))?;
        info!(tid = %t.tid, "character injected on the target, waiting for arrival");
        Ok(())
    }
}


#[cfg(test)]
mod mod_key_tests {
    use super::mod_key;

    #[test]
    fn same_mod_whatever_the_path() {
        for n in ["@CF", "mods/@CF", "C:\\srv\\@cf", "/srv/dayz/@CF/"] {
            assert_eq!(mod_key(n), "@cf", "{n}");
        }
        assert_ne!(mod_key("@CF"), mod_key("@CF2"));
    }

    #[test]
    fn snapshot_files_profile_root_and_old_snapshots() {
        use super::{decode_files, encode_name};
        use dzbs_core::protocol::{File, FileRoot};
        let f = |root, rel: &str, soft| File { root, rel: rel.into(), data: vec![1, 2], soft };
        let files = vec![f(FileRoot::Profile, "ExpansionMod/Quests/PlayerData/abc.json", false), f(FileRoot::Terje, "names_index/4D", true), f(FileRoot::Storage, "inedia/m/playerstorage/abc.bin", false)];
        let enc: Vec<(String, Vec<u8>)> = files.iter().map(|x| (encode_name(x), x.data.clone())).collect();
        assert!(enc[0].0.starts_with("P0:"));
        assert_eq!(decode_files(&enc).unwrap(), files);
        // Old snapshot (journal predating the Profile root): only T and S, read back identically.
        let old = vec![("T0:profiles/abc=.dat".to_owned(), vec![9]), ("S0:inedia/m/playerstorage/abc.bin".to_owned(), vec![8]), ("T1:names_index/4D".to_owned(), vec![7])];
        let got = decode_files(&old).unwrap();
        assert_eq!((got[0].root, got[1].root, got[2].root, got[2].soft), (FileRoot::Terje, FileRoot::Storage, FileRoot::Terje, true));
        assert!(decode_files(&[("X0:a".to_owned(), vec![])]).is_err());
    }
}
