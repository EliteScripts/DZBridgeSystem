//! Travel bot: many simulated players travel between three maps (hub + 2 destinations)
//! with random gear and manners (deterministic xorshift64 PRNG), against the
//! REAL in-process node. Invariants are checked after each batch of trips.
//!
//! Environment variables: `DZBS_BOT_SEED` (u64), `DZBS_BOT_ROUNDS` (number of batches).
//! On failure, the seed is printed (captured output: `--nocapture` or failure report).

use crate::engine::Engine;
use crate::engine_tests::FakeFacts;
use crate::journal::Journal;
use crate::link::{LinkError, NodeLink};
use crate::route::Router;
use dzbs_core::config::Config;
use dzbs_core::protocol::{Op, Reply, Request, PROTOCOL_VERSION};
use dzbs_core::{sha256_hex, FailReason, Tid, TransferState, Uid};
use dzbs_node::playersdb::tests::{make_db, tmpdir};
use dzbs_node::serve::Handler;
use rusqlite::Connection;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HUB: &str = "chernarus";
const MAPS: [&str; 3] = ["chernarus", "livonia", "sakhal"];
const DEFAULT_SEED: u64 = 0x00D2_5EED_B07B_0715;
const DEFAULT_ROUNDS: u64 = 40;
const N_TRAV: usize = 8;

// ── PRNG ──

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let s = seed ^ 0x9E37_79B9_7F4A_7C15;
        Rng(if s == 0 { 0x2545_F491_4F6C_DD1D } else { s })
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(len);
        while v.len() < len {
            v.extend_from_slice(&self.next().to_le_bytes());
        }
        v.truncate(len);
        v
    }
    /// 1 to `max` random bytes.
    fn upto(&mut self, max: usize) -> Vec<u8> {
        let n = 1 + self.below(max);
        self.bytes(n)
    }
    /// Gear blob: from 1 byte to 512 KiB, random or filled with null bytes.
    fn blob(&mut self) -> Vec<u8> {
        match self.below(20) {
            0 => vec![self.next() as u8],
            1 => vec![0],
            2 | 3 => {
                let n = 1 + self.below(4096);
                vec![0; n]
            },
            4..=10 => self.upto(64),
            11..=15 => self.upto(8192),
            16 | 17 => self.upto(65536),
            18 => {
                // Mix of null and random bytes.
                let mut v = self.upto(2048);
                for b in v.iter_mut().step_by(3) {
                    *b = 0;
                }
                v
            }
            _ => self.bytes(512 * 1024),
        }
    }
}

// ── In-memory node link (reduced copy of engine_tests) ──

struct MemLink {
    h: Handler,
    chaos: Option<u64>,
    down: Arc<AtomicBool>,
    /// Executes the next `Unlock` then loses its reply (once only).
    drop_unlock: Arc<AtomicBool>,
    /// Simulated facts of the maps (compliant by default).
    facts: FakeFacts,
}

impl NodeLink for MemLink {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        if self.down.load(Ordering::Relaxed) {
            return Err(LinkError::Down("PC powered off".into()));
        }
        let req = Request { v: PROTOCOL_VERSION, id: 1, tid: tid.cloned(), token, op };
        let reply = match self.facts.intercept(&req.op)? {
            Some(r) => r,
            None => self.h.handle(&req),
        };
        if matches!(req.op, Op::Unlock { .. }) && self.drop_unlock.swap(false, Ordering::Relaxed) {
            return Err(LinkError::Timeout);
        }
        // Reply lost AFTER execution: the worst case.
        if let Some(x) = self.chaos.as_mut() {
            *x ^= *x << 13;
            *x ^= *x >> 7;
            *x ^= *x << 17;
            if *x & 1 == 0 {
                return Err(LinkError::Timeout);
            }
        }
        Ok(reply)
    }
}

type Eng = Engine<Router<MemLink>>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Calm,
    Crash,
    NodeDown,
    Chaos,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Manner {
    Normal,
    NoSaved,
    Cancel,
    Rewrite,
    DoubleReq,
    Replay,
    /// Non-compliant target (mod missing): must end Failed/Rejected without touching anything.
    Refused,
}

struct Trav {
    uid: String,
    loc: String,
    data: Vec<u8>,
    terje: Option<Vec<u8>>,
    inedia: Option<Vec<u8>>,
    /// `[[player_files]]` files: Quests (profile, required), Hardline (profile, soft), modx (storage, `*`).
    pfiles: [Option<Vec<u8>>; 3],
    hello: bool,
}

struct Leg {
    ti: usize,
    from: String,
    to: String,
    manner: Manner,
    tid: Option<Tid>,
    rewritten: bool,
    orig: Vec<u8>,
    new_src: Vec<u8>,
}

struct Ctx {
    seed: u64,
    round: u64,
    rng: Rng,
    config: Config,
    dirs: BTreeMap<String, PathBuf>,
    journal: PathBuf,
    ctr: Rc<Cell<u64>>,
    eng: Eng,
    down: Arc<AtomicBool>,
    drop_unlock: Arc<AtomicBool>,
    facts: FakeFacts,
    /// tid counter at the start of the batch (to find an already refused transfer).
    ctr0: u64,
    mode: Mode,
    t: i64,
    seq: u64,
    travs: Vec<Trav>,
    /// Witness players per map (never moved): uid → (alive, data).
    witnesses: BTreeMap<String, BTreeMap<String, (bool, Vec<u8>)>>,
    stats: BTreeMap<String, u32>,
    trips: u32,
}

fn gate_id(from: &str, to: &str) -> String {
    if from == HUB {
        format!("c_to_{}", &to[..1])
    } else {
        format!("{}_to_c", &from[..1])
    }
}

fn lock_file(dir: &Path, uid: &str) -> PathBuf {
    dir.join(format!("profile/dzbs/state/locks/{uid}.json"))
}

fn terje_path(dir: &Path, uid: &str) -> PathBuf {
    dir.join(format!("terje_storage/profiles/{uid}.dat"))
}

fn inedia_path(dir: &Path, uid: &str) -> PathBuf {
    dir.join(format!("storage_1/inedia/inediastamina/playerstorage/{}.bin", uid.trim_end_matches('=')))
}

fn pfile_paths(dir: &Path, uid: &str) -> [PathBuf; 3] {
    [
        dir.join(format!("profile/ExpansionMod/Quests/PlayerData/{uid}.json")),
        dir.join(format!("profile/ExpansionMod/Hardline/PlayerData/{uid}.json")),
        dir.join(format!("storage_1/modx/data/{}.bin", uid.trim_end_matches('='))),
    ]
}

fn put(p: &Path, data: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

fn read_rows(dir: &Path) -> Vec<(String, i64, Option<Vec<u8>>)> {
    let c = Connection::open(dir.join("storage_1/players.db")).unwrap();
    let mut st = c.prepare("SELECT UID, Alive, Data FROM Players ORDER BY UID").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn row_of(dir: &Path, uid: &str) -> Option<Vec<u8>> {
    read_rows(dir).into_iter().find(|r| r.0 == uid).and_then(|r| r.2)
}

fn has_row(dir: &Path, uid: &str) -> bool {
    read_rows(dir).iter().any(|r| r.0 == uid)
}

/// Simulated game `Save()`: only the player's row changes (WHERE UID).
fn save_position(dir: &Path, uid: &str) {
    let c = Connection::open(dir.join("storage_1/players.db")).unwrap();
    let mut data: Vec<u8> = c.query_row("SELECT Data FROM Players WHERE UID = ?1", [uid], |r| r.get(0)).unwrap();
    data.push(0xA0);
    assert_eq!(c.execute("UPDATE Players SET Data = ?2 WHERE UID = ?1", rusqlite::params![uid, data]).unwrap(), 1);
}

fn build_config(base: &Path, dirs: &BTreeMap<String, PathBuf>) -> Config {
    let mut t = String::from("[[player_files]]\nroot = \"profile\"\npath = \"ExpansionMod/Quests/PlayerData/{uid}.json\"\n\n[[player_files]]\nroot = \"profile\"\npath = \"ExpansionMod/Hardline/PlayerData/{uid}.json\"\nsoft = true\n\n[[player_files]]\nroot = \"storage\"\npath = \"*/data/{uid_trim}.bin\"\n\n");
    t += &format!("[relay]\njournal_path = \"{}/journal.db\"\nlock_ttl_secs = 60\nnode_command = [\"inutilise\"]\ncapture_timeout_secs = 60\n", base.display());
    for (i, m) in MAPS.iter().enumerate() {
        let d = dirs[*m].display();
        let hub = if *m == HUB { "hub = true\n" } else { "" };
        t += &format!(
            "\n[maps.{m}]\n{hub}mission_dir = \"{d}/mission\"\nstorage_dir = \"{d}/storage_1\"\nprofile_dir = \"{d}/profile\"\nterje_dir = \"{d}/terje_storage\"\naddress = \"127.0.0.1\"\nport = {}\n",
            2302 + 100 * i
        );
    }
    for m in &MAPS[1..] {
        t += &format!("\n[[gates]]\nid = \"{}\"\nmap = \"{HUB}\"\nlinks_to = \"{m}\"\nposition = [1.0, 2.0, 3.0]\n", gate_id(HUB, m));
        t += &format!("\n[[gates]]\nid = \"{}\"\nmap = \"{m}\"\nlinks_to = \"{HUB}\"\nposition = [4.0, 5.0, 6.0]\n", gate_id(m, HUB));
    }
    Config::parse(&t).unwrap()
}

fn build_engine(config: &Config, journal: &Path, ctr: &Rc<Cell<u64>>, chaos: Option<u64>, facts: &FakeFacts) -> (Eng, Arc<AtomicBool>, Arc<AtomicBool>) {
    let mut links = BTreeMap::new();
    let down = Arc::new(AtomicBool::new(false));
    let drop_unlock = Arc::new(AtomicBool::new(false));
    for host in config.host_commands().into_keys() {
        let mut cfg = config.clone();
        cfg.only_host(&host).unwrap();
        let h = Handler { config: cfg, busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
        links.insert(host, MemLink { h, chaos, down: down.clone(), drop_unlock: drop_unlock.clone(), facts: facts.clone() });
    }
    let map_host = config.maps.keys().map(|m| (m.clone(), config.host_of(m))).collect();
    let c = ctr.clone();
    // Counter shared across restarts: tids are never reused.
    let gen = Box::new(move || {
        let n = c.get() + 1;
        c.set(n);
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&n.to_le_bytes());
        b[8..].copy_from_slice(&(!n).to_le_bytes());
        Ok(Tid::from_bytes(b))
    });
    (Engine::new(Journal::open(journal).unwrap(), config.clone(), Router::new(links, map_host), gen), down, drop_unlock)
}

impl Ctx {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let base = tmpdir(&format!("bot-{seed:x}"));
        let mut dirs = BTreeMap::new();
        for m in MAPS {
            let d = base.join(m);
            std::fs::create_dir_all(d.join("storage_1")).unwrap();
            std::fs::create_dir_all(d.join("profile/dzbs/state/outbox")).unwrap();
            std::fs::create_dir_all(d.join("terje_storage/profiles")).unwrap();
            dirs.insert(m.to_string(), d);
        }
        // Gear: players 0 and 1 share exactly the same blob and the same files.
        let shared = rng.blob();
        let shared_files = (rng.upto(100), rng.upto(100));
        let mut prng = Rng::new(seed ^ 0x009F_11E5);
        let shared_pf: [Vec<u8>; 3] = [prng.upto(100), prng.upto(100), prng.upto(100)];
        let mut travs = Vec::new();
        for i in 0..N_TRAV {
            let loc = MAPS[if rng.below(2) == 0 { 0 } else { 1 + rng.below(2) }].to_string();
            let (data, terje, inedia) = if i < 2 {
                (shared.clone(), Some(shared_files.0.clone()), Some(shared_files.1.clone()))
            } else {
                let d = rng.blob();
                let t = if rng.below(2) == 0 { Some(rng.upto(300)) } else { None };
                let n = if rng.below(2) == 0 { Some(rng.upto(300)) } else { None };
                (d, t, n)
            };
            let pfiles: [Option<Vec<u8>>; 3] = std::array::from_fn(|k| if i < 2 { Some(shared_pf[k].clone()) } else if prng.below(2) == 0 { Some(prng.upto(300)) } else { None });
            travs.push(Trav { uid: format!("bot{i:02}="), loc, data, terje, inedia, pfiles, hello: rng.below(2) == 0 });
        }
        let mut witnesses: BTreeMap<String, BTreeMap<String, (bool, Vec<u8>)>> = BTreeMap::new();
        for m in MAPS {
            let w = witnesses.entry(m.to_string()).or_default();
            for k in 0..4 {
                w.insert(format!("tem{}{k}=", &m[..1]), (k != 3, rng.upto(2000)));
            }
        }
        for m in MAPS {
            let mut list: Vec<(String, bool, Vec<u8>)> = witnesses[m].iter().map(|(u, (a, d))| (u.clone(), *a, d.clone())).collect();
            for t in travs.iter().filter(|t| t.loc == m) {
                list.push((t.uid.clone(), true, t.data.clone()));
            }
            let refs: Vec<(&str, bool, &[u8])> = list.iter().map(|(u, a, d)| (u.as_str(), *a, d.as_slice())).collect();
            make_db(&dirs[m].join("storage_1"), &refs);
        }
        for t in &travs {
            let d = &dirs[&t.loc];
            if let Some(x) = &t.terje {
                put(&terje_path(d, &t.uid), x);
            }
            if let Some(x) = &t.inedia {
                put(&inedia_path(d, &t.uid), x);
            }
            for (p, x) in pfile_paths(d, &t.uid).iter().zip(&t.pfiles) {
                if let Some(x) = x {
                    put(p, x);
                }
            }
        }
        let config = build_config(&base, &dirs);
        let journal = base.join("journal.db");
        let ctr = Rc::new(Cell::new(0));
        let facts = FakeFacts::conformes(&config);
        let (eng, down, drop_unlock) = build_engine(&config, &journal, &ctr, None, &facts);
        let mut c = Ctx { seed, facts, ctr0: 0, round: 0, rng, config, dirs, journal, ctr, eng, down, drop_unlock, mode: Mode::Calm, t: 1000, seq: 0, travs, witnesses, stats: BTreeMap::new(), trips: 0 };
        c.set_facts(&[]);
        c
    }

    /// All mods everywhere and the same game; `short`: these maps lack their @X (non-compliant targets).
    fn set_facts(&mut self, short: &[String]) {
        for m in MAPS {
            let id = dzbs_core::MapId::new(m).unwrap();
            // Each map brings its own mod `@X_<map>`; a "short" map lacks its own: every trip to it is refused.
            let own: Vec<String> = MAPS.iter().filter(|n| !(short.iter().any(|x| x == m) && *n == &m)).map(|n| format!("@X_{n}")).collect();
            let mut mods = vec![("@A", "fp-a")];
            mods.extend(own.iter().map(|n| (n.as_str(), "fp-x")));
            self.facts.set(&id, Some(mods), Some("game-1"));
        }
    }

    /// The batch's transfer in progress for this player (a refused transfer is never "live").
    fn find_tid(&self, uid: &str) -> Option<Tid> {
        (self.ctr0 + 1..=self.ctr.get()).find_map(|n| {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&n.to_le_bytes());
            b[8..].copy_from_slice(&(!n).to_le_bytes());
            let tid = Tid::from_bytes(b);
            self.eng.journal.get(&tid).ok().filter(|t| t.uid.as_str() == uid).map(|_| tid)
        })
    }

    fn fail(&self, msg: &str) -> ! {
        panic!("seed {} (DZBS_BOT_SEED={}), batch {} ({:?}): {msg}", self.seed, self.seed, self.round, self.mode);
    }

    fn post(&mut self, map: &str, prefix: &str, json: String) {
        self.seq += 1;
        put(&self.dirs[map].join(format!("profile/dzbs/state/outbox/{prefix}_{}.json", self.seq)), json.as_bytes());
    }

    fn rebuild(&mut self, chaos: Option<u64>) {
        let (e, d, u) = build_engine(&self.config, &self.journal, &self.ctr, chaos, &self.facts);
        self.eng = e;
        self.down = d;
        self.drop_unlock = u;
    }

    /// One simulated second (3 ticks in Chaos mode to absorb lost replies).
    fn tick_sec(&mut self) {
        self.t += 1;
        let per = if self.mode == Mode::Chaos { 3 } else { 1 };
        for _ in 0..per {
            if self.mode == Mode::NodeDown {
                self.down.store(self.rng.below(4) == 0, Ordering::Relaxed);
            }
            if let Err(e) = self.eng.tick(self.t) {
                self.fail(&format!("tick: {e}"));
            }
        }
        self.down.store(false, Ordering::Relaxed);
        if self.mode == Mode::Crash && self.rng.below(2) == 0 {
            // The relay dies and restarts on the same journal (every other time: all states go through it).
            self.rebuild(None);
        }
    }

    fn st(&self, l: &Leg) -> Option<TransferState> {
        l.tid.as_ref().and_then(|t| self.eng.journal.get(t).ok()).map(|t| t.state)
    }

    /// One tick, then: finds the tids, and rewrites the source right after the capture (Rewrite manner).
    fn tick_legs(&mut self, legs: &mut [Leg]) {
        self.tick_sec();
        for i in 0..legs.len() {
            let uid = self.travs[legs[i].ti].uid.clone();
            let live: Vec<_> = self.eng.journal.live().unwrap().into_iter().filter(|t| t.uid.as_str() == uid).collect();
            if live.len() > 1 {
                self.fail(&format!("{uid}: {} simultaneous live transfers", live.len()));
            }
            if legs[i].tid.is_none() && legs[i].manner == Manner::Refused {
                legs[i].tid = self.find_tid(&uid);
            } else if legs[i].tid.is_none() {
                legs[i].tid = live.first().map(|t| t.tid.clone());
            }
            if legs[i].manner == Manner::Rewrite && !legs[i].rewritten && self.st(&legs[i]) == Some(TransferState::Captured) {
                let c = Connection::open(self.dirs[&legs[i].from].join("storage_1/players.db")).unwrap();
                let n = c.execute("UPDATE Players SET Data = ?2 WHERE UID = ?1", rusqlite::params![uid, legs[i].new_src]).unwrap();
                if n == 1 {
                    legs[i].rewritten = true;
                } else {
                    // Under reply cuts, the source may already be deleted (DeleteSource
                    // executed, reply lost) while the journal still says Captured: nothing to
                    // rewrite, the trip must then complete normally.
                    assert_eq!(n, 0);
                    legs[i].manner = Manner::Normal;
                }
            }
        }
    }

    fn pump(&mut self, legs: &mut [Leg], what: &str, cond: impl Fn(&Ctx, &[Leg]) -> bool) {
        for _ in 0..80 {
            if cond(self, legs) {
                return;
            }
            self.tick_legs(legs);
        }
        let etat: Vec<String> = legs.iter().map(|l| format!("{}:{:?}:{:?}", self.travs[l.ti].uid, l.manner, self.st(l))).collect();
        self.fail(&format!("timeout while waiting for: {what}; states {etat:?}"));
    }

    fn locked(&self, l: &Leg) -> bool {
        let uid = &self.travs[l.ti].uid;
        self.st(l) == Some(TransferState::Locked) && lock_file(&self.dirs[&l.from], uid).exists() && lock_file(&self.dirs[&l.to], uid).exists()
    }

    fn pick_legs(&mut self) -> Vec<Leg> {
        let k = 1 + self.rng.below(4);
        let mut idx: Vec<usize> = (0..N_TRAV).collect();
        let mut legs = Vec::new();
        for _ in 0..k {
            let ti = idx.swap_remove(self.rng.below(idx.len()));
            let from = self.travs[ti].loc.clone();
            let to = if from == HUB { MAPS[1 + self.rng.below(2)].to_string() } else { HUB.to_string() };
            let manner = match self.rng.below(20) {
                0..=8 => Manner::Normal,
                9 | 10 => Manner::NoSaved,
                11 | 12 => Manner::Cancel,
                13 | 14 => Manner::Rewrite,
                15 | 16 => Manner::DoubleReq,
                17 | 18 => Manner::Refused,
                _ => Manner::Replay,
            };
            let mut new_src = self.rng.upto(300);
            if new_src == self.travs[ti].data {
                new_src.push(1);
            }
            // Rewrite in Chaos mode: covered since the rollback_after_capture fix (StaleToken replayed).
            legs.push(Leg { ti, from, to, manner, tid: None, rewritten: false, orig: self.travs[ti].data.clone(), new_src });
        }
        legs
    }

    fn run_round(&mut self) {
        self.mode = match self.rng.below(10) {
            0..=3 => Mode::Calm,
            4 | 5 => Mode::Crash,
            6 | 7 => Mode::NodeDown,
            _ => Mode::Chaos,
        };
        let chaos = if self.mode == Mode::Chaos { Some(self.rng.next()) } else { None };
        self.rebuild(chaos);
        self.ctr0 = self.ctr.get();
        let mut legs = self.pick_legs();
        // Non-compliant target: every map targeted by a Refused manner loses @B; other trips
        // to it are therefore refused too (departures FROM it stay compliant).
        let short: Vec<String> = legs.iter().filter(|l| l.manner == Manner::Refused).map(|l| l.to.clone()).collect();
        self.set_facts(&short);
        for l in legs.iter_mut().filter(|l| short.contains(&l.to)) {
            l.manner = Manner::Refused;
        }
        *self.stats.entry(format!("mode {:?}", self.mode)).or_default() += 1;
        for l in &legs {
            *self.stats.entry(format!("manner {:?}", l.manner)).or_default() += 1;
        }
        self.trips += legs.len() as u32;

        // 1. Requests (two files for DoubleReq) → locks placed.
        for l in &legs {
            let uid = self.travs[l.ti].uid.clone();
            let n = if l.manner == Manner::DoubleReq { 2 } else { 1 };
            for _ in 0..n {
                self.post(&l.from, "req", format!(r#"{{"uid":"{uid}","gate":"{}"}}"#, gate_id(&l.from, &l.to)));
            }
        }
        self.pump(&mut legs, "locks placed", |c, ls| ls.iter().all(|l| l.manner == Manner::Refused || c.locked(l)));

        // 2. Save acks, cancellations; NoSaved: nothing.
        for l in &legs {
            if l.manner == Manner::Refused {
                continue;
            }
            let uid = self.travs[l.ti].uid.clone();
            let tid = l.tid.clone().unwrap();
            let msg = format!(r#"{{"uid":"{uid}","tid":"{tid}"}}"#);
            match l.manner {
                Manner::NoSaved => {}
                Manner::Cancel => self.post(&l.from, "cancel", msg),
                Manner::Replay => {
                    self.post(&l.from, "saved", msg.clone());
                    self.post(&l.from, "saved", msg);
                }
                _ => self.post(&l.from, "saved", msg),
            }
        }
        self.pump(&mut legs, "departure done", |c, ls| {
            ls.iter().all(|l| match (l.manner, c.st(l)) {
                (Manner::NoSaved, _) => true,
                (Manner::Cancel, s) => s == Some(TransferState::Failed),
                (_, s) => matches!(s, Some(TransferState::Injected | TransferState::Completed | TransferState::Failed)),
            })
        });

        // Arrival blob = departure blob (sha256), source emptied, mod files moved.
        for l in &legs {
            if self.st(l) == Some(TransferState::Injected) {
                let t = &self.travs[l.ti];
                let (src, dst) = (&self.dirs[&l.from], &self.dirs[&l.to]);
                match row_of(dst, &t.uid) {
                    Some(d) if sha256_hex(&d) == sha256_hex(&l.orig) => {}
                    other => self.fail(&format!("{}: arrival blob differs from departure ({:?} bytes)", t.uid, other.map(|d| d.len()))),
                }
                if has_row(src, &t.uid) {
                    self.fail(&format!("{}: still present on the source after injection", t.uid));
                }
            }
        }

        // 3. The mod: arrival, then repeated Save() until closure.
        for l in &legs {
            if self.st(l) == Some(TransferState::Injected) {
                let uid = self.travs[l.ti].uid.clone();
                let tid = l.tid.clone().unwrap();
                save_position(&self.dirs[&l.to], &uid);
                let msg = format!(r#"{{"uid":"{uid}","tid":"{tid}"}}"#);
                self.post(&l.to, "arrived", msg.clone());
                if l.manner == Manner::Replay {
                    self.post(&l.to, "arrived", msg);
                }
            }
        }
        for _ in 0..80 {
            if legs.iter().all(|l| matches!(self.st(l), Some(TransferState::Completed | TransferState::Failed) | None) || l.manner == Manner::NoSaved) {
                break;
            }
            for l in &legs {
                if self.st(l) == Some(TransferState::Injected) {
                    save_position(&self.dirs[&l.to], &self.travs[l.ti].uid);
                }
            }
            self.tick_legs(&mut legs);
        }

        // 4. NoSaved: the capture delay expires.
        self.t += 61;
        self.pump(&mut legs, "end of all transfers", |c, ls| ls.iter().all(|l| matches!(c.st(l), Some(TransferState::Completed | TransferState::Failed))));

        // 5. Acks replayed afterwards (same tid, and tid of an old trip): no effect.
        for l in &legs {
            if l.manner == Manner::Replay {
                let uid = self.travs[l.ti].uid.clone();
                let msg = format!(r#"{{"uid":"{uid}","tid":"{}"}}"#, l.tid.clone().unwrap());
                self.post(&l.to, "arrived", msg.clone());
                self.post(&l.from, "saved", msg.clone());
                self.post(&l.from, "cancel", msg);
            }
        }
        self.mode = Mode::Calm;
        self.rebuild(None);
        for _ in 0..4 {
            self.tick_legs(&mut legs);
        }
        self.verify(&legs);
    }

    fn verify(&mut self, legs: &[Leg]) {
        let mut done = std::collections::BTreeSet::new();
        for l in legs {
            let uid = self.travs[l.ti].uid.clone();
            let tid = l.tid.clone().unwrap_or_else(|| self.fail(&format!("{uid}: no request taken into account")));
            let tr = self.eng.journal.get(&tid).unwrap();
            if l.manner == Manner::Refused {
                if tr.state != TransferState::Failed || tr.fail_reason != Some(FailReason::Rejected) {
                    self.fail(&format!("{uid}: expected Failed/Rejected, got {tr:?}"));
                }
                // Refusal dropped for the mod on the source (the mod deletes it); never a lock or a write.
                let f = self.dirs[&l.from].join(format!("profile/dzbs/state/refused/{uid}.json"));
                if !f.exists() {
                    self.fail(&format!("{uid}: refused file missing"));
                }
                let _ = std::fs::remove_file(&f);
                *self.stats.entry("Rejected".into()).or_default() += 1;
                continue;
            }
            let want_done = matches!(l.manner, Manner::Normal | Manner::DoubleReq | Manner::Replay) || (l.manner == Manner::Rewrite && !l.rewritten);
            if want_done {
                if tr.state != TransferState::Completed {
                    self.fail(&format!("{uid} ({:?}): expected Completed, got {tr:?}", l.manner));
                }
                let now = row_of(&self.dirs[&l.to], &uid).unwrap_or_else(|| self.fail(&format!("{uid}: absent from the target after Completed")));
                let (head, tail) = now.split_at(l.orig.len().min(now.len()));
                if head != l.orig.as_slice() || tail.is_empty() || tail.iter().any(|b| *b != 0xA0) {
                    self.fail(&format!("{uid}: inconsistent final blob ({} bytes, departure {})", now.len(), l.orig.len()));
                }
                let snap = self.eng.journal.snapshot(&tid).unwrap_or_else(|e| self.fail(&format!("{uid}: snapshot missing: {e}")));
                if snap.blob != l.orig {
                    self.fail(&format!("{uid}: journal snapshot differs from the departure blob"));
                }
                self.travs[l.ti].data = now;
                self.travs[l.ti].loc = l.to.clone();
                *self.stats.entry("Completed".into()).or_default() += 1;
            } else {
                if tr.state != TransferState::Failed || tr.fail_reason != Some(FailReason::RolledBack) {
                    self.fail(&format!("{uid} ({:?}): expected Failed/RolledBack, got {tr:?}", l.manner));
                }
                if l.manner == Manner::Rewrite {
                    self.travs[l.ti].data = l.new_src.clone();
                }
                *self.stats.entry("RolledBack".into()).or_default() += 1;
            }
            done.insert(uid);
        }
        self.check_world();
    }

    fn check_world(&self) {
        // Journal: nothing alive anymore.
        if let Some(t) = self.eng.journal.live().unwrap().first() {
            self.fail(&format!("transfer still alive at end of batch: {t:?}"));
        }
        // Each map: exactly the witnesses + the travellers residing there, byte for byte.
        for m in MAPS {
            let mut expect: BTreeMap<String, (i64, Option<Vec<u8>>)> = BTreeMap::new();
            for (u, (a, d)) in &self.witnesses[m] {
                expect.insert(u.clone(), (i64::from(*a), Some(d.clone())));
            }
            for t in self.travs.iter().filter(|t| t.loc == m) {
                expect.insert(t.uid.clone(), (1, Some(t.data.clone())));
            }
            let got: BTreeMap<String, (i64, Option<Vec<u8>>)> = read_rows(&self.dirs[m]).into_iter().map(|(u, a, d)| (u, (a, d))).collect();
            if got.len() != expect.len() || got.keys().ne(expect.keys()) {
                self.fail(&format!("{m}: players present {:?}, expected {:?}", got.keys().collect::<Vec<_>>(), expect.keys().collect::<Vec<_>>()));
            }
            for (u, e) in &expect {
                if &got[u] != e {
                    self.fail(&format!("{m}: row of {u} modified (expected {} B, got {:?} B)", e.1.as_ref().map_or(0, Vec::len), got[u].1.as_ref().map(Vec::len)));
                }
            }
        }
        // Each traveller: a single map, mod files in the same place, no lock, consistent home.
        for t in &self.travs {
            let n = MAPS.iter().filter(|m| has_row(&self.dirs[**m], &t.uid)).count();
            if n != 1 {
                self.fail(&format!("{} exists on {n} maps", t.uid));
            }
            for m in MAPS {
                let d = &self.dirs[m];
                let here = t.loc == m;
                let [q, h, x] = pfile_paths(d, &t.uid);
                for (p, want) in [(terje_path(d, &t.uid), &t.terje), (inedia_path(d, &t.uid), &t.inedia), (q, &t.pfiles[0]), (h, &t.pfiles[1]), (x, &t.pfiles[2])] {
                    let exp = if here { want.clone() } else { None };
                    if std::fs::read(&p).ok() != exp {
                        self.fail(&format!("{}: mod file {} inconsistent on {m}", t.uid, p.display()));
                    }
                }
                if lock_file(d, &t.uid).exists() {
                    self.fail(&format!("{}: orphan lock on {m}", t.uid));
                }
            }
            if let Some(h) = self.eng.journal.home(&Uid::new(&t.uid).unwrap()).unwrap() {
                if h.map.as_ref().map(|x| x.as_str()) != Some(t.loc.as_str()) {
                    self.fail(&format!("{}: residence {:?} ≠ real map {}", t.uid, h.map, t.loc));
                }
            }
        }
    }

    fn setup_hello(&mut self) {
        for i in 0..self.travs.len() {
            if self.travs[i].hello {
                let (u, m) = (self.travs[i].uid.clone(), self.travs[i].loc.clone());
                self.post(&m, "hello", format!(r#"{{"uid":"{u}"}}"#));
            }
        }
        for _ in 0..4 {
            self.t += 1;
            if let Err(e) = self.eng.tick(self.t) {
                self.fail(&format!("tick: {e}"));
            }
        }
        self.check_world();
    }
}

fn env_u64(k: &str, default: u64) -> u64 {
    match std::env::var(k) {
        Ok(v) => v.trim().parse().unwrap_or_else(|_| panic!("{k} must be an integer")),
        Err(_) => default,
    }
}

#[test]
fn bot_random_trips() {
    let seed = env_u64("DZBS_BOT_SEED", DEFAULT_SEED);
    let rounds = env_u64("DZBS_BOT_ROUNDS", DEFAULT_ROUNDS);
    println!("graine = {seed} (DZBS_BOT_SEED), {rounds} lots");
    let start = Instant::now();
    let mut c = Ctx::new(seed);
    c.setup_hello();
    for r in 0..rounds {
        c.round = r;
        c.run_round();
    }
    c.check_world();
    println!("seed {seed}: {} trips in {:?}; {:?}", c.trips, start.elapsed(), c.stats);
}

/// BUG (engine): `rollback_after_capture` is not replayable. If the node executes `Unlock` but
/// its reply is lost, the transfer stays `Captured`; on the next tick `Rollback` fails on
/// fencing (lock already removed, StaleToken) and the engine concludes a CONFLICT whereas everything
/// is back to the source state. Expected: Failed/RolledBack; got: Failed/Conflict.
#[test]
fn bug_rollback_after_lost_unlock() {
    let mut c = Ctx::new(7);
    let ti = 3;
    let (from, uid) = (c.travs[ti].loc.clone(), c.travs[ti].uid.clone());
    let to = if from == HUB { MAPS[1].to_string() } else { HUB.to_string() };
    let mut legs = vec![Leg { ti, from: from.clone(), to: to.clone(), manner: Manner::Rewrite, tid: None, rewritten: false, orig: c.travs[ti].data.clone(), new_src: vec![0xEE; 4] }];
    c.post(&from, "req", format!(r#"{{"uid":"{uid}","gate":"{}"}}"#, gate_id(&from, &to)));
    c.pump(&mut legs, "verrous", |c, ls| c.locked(&ls[0]));
    let tid = legs[0].tid.clone().unwrap();
    c.post(&from, "saved", format!(r#"{{"uid":"{uid}","tid":"{tid}"}}"#));
    c.drop_unlock.store(true, Ordering::Relaxed);
    // Rewrite: the source is rewritten as soon as the transfer is Captured (tick_legs hook).
    c.pump(&mut legs, "rewrite", |_, ls| ls[0].rewritten);
    for _ in 0..10 {
        c.tick_legs(&mut legs);
    }
    let t = c.eng.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)), "{t:?}");
}
