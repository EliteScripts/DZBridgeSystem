//! Engine integration tests with the REAL node (in memory), multi-player players.db files,
//! and a mod simulated by outbox files.

use crate::engine::Engine;
use crate::journal::Journal;
use crate::link::{LinkError, NodeLink};
use crate::route::Router;
use std::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeMap;
use std::sync::Arc;
use dzbs_core::config::Config;
use dzbs_core::protocol::{MapFacts, ModFact, Op, Reply, Request, PROTOCOL_VERSION};
use dzbs_core::MapId;
use std::sync::Mutex;
use dzbs_core::{FailReason, Tid, TransferState};
use dzbs_node::playersdb::tests::{make_db, tmpdir};
use dzbs_node::serve::Handler;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::time::Duration;

const UID: &str = "voyageur=";

/// In-memory link to a real Handler; can simulate cuts.
struct MemLink {
    h: Handler,
    /// Seed of the pseudo-random cuts (None = never cut).
    chaos: Option<u64>,
    /// PC powered off: every request fails (shared with the test).
    down: Switch,
    /// Facts of the maps (the real node knows no `[server]` in these configs) and simulated failures.
    facts: FakeFacts,
}

impl NodeLink for MemLink {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        if self.down.get() {
            return Err(LinkError::Down("PC powered off".into()));
        }
        let req = Request { v: PROTOCOL_VERSION, id: 1, tid: tid.cloned(), token, op };
        let reply = match self.facts.intercept(&req.op)? {
            Some(r) => r,
            None => self.h.handle(&req),
        };
        if matches!(req.op, Op::Refuse { .. }) && self.facts.lose_refuse_reply() {
            return Err(LinkError::Timeout);
        }
        // Cut AFTER execution: the worst case (the node acted, the relay does not know).
        if let Some(x) = self.chaos.as_mut() {
            // xorshift64: reproducible, about one reply in two lost.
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

struct World {
    facts: FakeFacts,
    cher: PathBuf,
    livo: PathBuf,
    journal: PathBuf,
    config: Config,
}

fn world(tag: &str) -> World {
    world_on(tag, false, "")
}

/// Chernarus on PC "pca", Livonia on PC "pcb".
fn world_multi(tag: &str) -> World {
    world_on(tag, true, "")
}

fn world_on(tag: &str, multi: bool, extra: &str) -> World {
    let base = tmpdir(tag);
    let (cher, livo) = (base.join("cher"), base.join("livo"));
    for d in [&cher, &livo] {
        std::fs::create_dir_all(d.join("storage_1")).unwrap();
        std::fs::create_dir_all(d.join("profile/dzbs/state/outbox")).unwrap();
        std::fs::create_dir_all(d.join("terje_storage/profiles")).unwrap();
    }
    make_db(&cher.join("storage_1"), &[("alice=", true, b"A"), (UID, true, b"INVENTAIRE"), ("bob=", true, b"B")]);
    make_db(&livo.join("storage_1"), &[("carol=", true, b"C"), ("dave=", true, b"D"), ("erin=", false, b"")]);
    std::fs::write(cher.join(format!("terje_storage/profiles/{UID}.dat")), b"skills").unwrap();
    let toml = format!(
        r#"
[relay]
journal_path = "{b}/journal.db"
lock_ttl_secs = 60
node_command = ["inutilise"]
capture_timeout_secs = 60

[maps.chernarus]
hub = true
mission_dir = "{c}/mission"
storage_dir = "{c}/storage_1"
profile_dir = "{c}/profile"
terje_dir = "{c}/terje_storage"
address = "127.0.0.1"
port = 2302

[maps.livonia]
mission_dir = "{l}/mission"
storage_dir = "{l}/storage_1"
profile_dir = "{l}/profile"
terje_dir = "{l}/terje_storage"
address = "127.0.0.1"
port = 2402

[[gates]]
id = "c_to_l"
map = "chernarus"
links_to = "livonia"
position = [1.0, 2.0, 3.0]

[[gates]]
id = "l_to_c"
map = "livonia"
links_to = "chernarus"
position = [4.0, 5.0, 6.0]
"#,
        b = base.display(),
        c = cher.display(),
        l = livo.display()
    );
    let toml = if multi {
        toml.replace("node_command = [\"inutilise\"]\n", "")
            .replace("hub = true\n", "hub = true\nhost = \"pca\"\n")
            .replace("[maps.livonia]\n", "[maps.livonia]\nhost = \"pcb\"\n")
            + "\n[hosts.pca]\nnode_command = [\"inutilise\"]\n\n[hosts.pcb]\nnode_command = [\"inutilise\"]\n"
    } else {
        toml
    };
    let config = Config::parse(&(toml + extra)).unwrap();
    World { facts: FakeFacts::conformes(&config), journal: base.join("journal.db"), config, cher, livo }
}

type Eng = Engine<Router<MemLink>>;

fn engine(w: &World, chaos: Option<u64>) -> Eng {
    engine_down(w, chaos).0
}

/// Engine routed to a real node per host (config restricted to its maps, like `--host`);
/// also returns each host's "PC off" switch.
fn engine_down(w: &World, chaos: Option<u64>) -> (Eng, BTreeMap<String, Switch>) {
    let mut links = BTreeMap::new();
    let mut switches = BTreeMap::new();
    for (i, host) in w.config.host_commands().into_keys().enumerate() {
        let mut cfg = w.config.clone();
        cfg.only_host(&host).unwrap();
        let h = Handler { config: cfg, busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
        let down = Switch::default();
        switches.insert(host.clone(), down.clone());
        links.insert(host, MemLink { h, chaos: chaos.map(|c| c.wrapping_add(i as u64 * 0x9E37_79B9)), down, facts: w.facts.clone() });
    }
    let map_host = w.config.maps.keys().map(|m| (m.clone(), w.config.host_of(m))).collect();
    let mut n = 0u8;
    let gen = Box::new(move || {
        n += 1;
        Ok(Tid::from_bytes([n; 16]))
    });
    (Engine::new(Journal::open(&w.journal).unwrap(), w.config.clone(), Router::new(links, map_host), gen), switches)
}

fn outbox(map_dir: &Path, name: &str, json: &str) {
    std::fs::write(map_dir.join("profile/dzbs/state/outbox").join(name), json).unwrap();
}

fn rows(storage: &Path) -> Vec<(String, i64, Option<Vec<u8>>)> {
    let c = Connection::open(storage.join("players.db")).unwrap();
    let mut st = c.prepare("SELECT UID, Alive, Data FROM Players ORDER BY UID").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn others(storage: &Path) -> Vec<(String, i64, Option<Vec<u8>>)> {
    rows(storage).into_iter().filter(|r| r.0 != UID).collect()
}

fn has_uid(storage: &Path) -> bool {
    rows(storage).iter().any(|r| r.0 == UID)
}

/// Simulated `Save()`: the player's row changes (BLOB, WHERE UID), the others stay intact.
fn save_position(map_dir: &Path) {
    let c = Connection::open(map_dir.join("storage_1/players.db")).unwrap();
    let mut data: Vec<u8> = c.query_row("SELECT Data FROM Players WHERE UID = ?1", [UID], |r| r.get(0)).unwrap();
    data.push(0xA0);
    assert_eq!(c.execute("UPDATE Players SET Data = ?2 WHERE UID = ?1", rusqlite::params![UID, data]).unwrap(), 1);
}

/// Mod simulated at arrival: position recorded (row modified, WHERE UID) then ack.
fn arrive(map_dir: &Path, tid: &Tid) {
    save_position(map_dir);
    outbox(map_dir, "arrived_1.json", &format!(r#"{{"uid":"{UID}","tid":"{tid}"}}"#));
}

fn state(e: &Eng, tid: &Tid) -> TransferState {
    e.journal.get(tid).unwrap().state
}

/// Plays the full scenario; `ticks` = number of ticks between each mod event.
fn scenario(w: &World, e: &mut Eng, ticks: u32) -> Tid {
    scenario_n(w, e, ticks, 1)
}

/// `per` ticks per simulated second: more attempts without bringing the abandon delays closer.
fn scenario_n(w: &World, e: &mut Eng, ticks: u32, per: u32) -> Tid {
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    let mut t = 100;
    let mut run = |e: &mut Eng| {
        for _ in 0..ticks {
            t += 1;
            for _ in 0..per {
                e.tick(t).unwrap();
            }
        }
    };
    run(e);
    assert_eq!(state(e, &tid), TransferState::Locked);
    assert!(w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    // Without a save ack, never a capture.
    assert!(has_uid(&w.cher.join("storage_1")));
    assert!(!has_uid(&w.livo.join("storage_1")));
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    run(e);
    assert_eq!(state(e, &tid), TransferState::Injected);
    arrive(&w.livo, &tid);
    run(e);
    // Second `Save()` of the mod after the ack: proves the arrival position in the database.
    save_position(&w.livo);
    run(e);
    tid
}

#[test]
fn nominal_transfer_end_to_end() {
    let w = world("eng-ok");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = scenario(&w, &mut e, 4);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert!(!has_uid(&w.cher.join("storage_1")));
    let l = rows(&w.livo.join("storage_1"));
    // Inventory transferred, then arrival position recorded by the game (two simulated Save(), byte 0xA0).
    assert_eq!(l.iter().filter(|r| r.0 == UID).map(|r| r.2.clone()).next(), Some(Some(b"INVENTAIRE\xA0\xA0".to_vec())));
    assert_eq!(others(&w.cher.join("storage_1")), oc);
    assert_eq!(others(&w.livo.join("storage_1")), ol);
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(w.livo.join(format!("terje_storage/profiles/{UID}.dat")).exists());
    assert!(std::fs::read_dir(w.cher.join("profile/dzbs/state/outbox")).unwrap().next().is_none(), "outbox acknowledged");
}

#[test]
fn soft_file_conflict_kept_in_the_history() {
    let soft = "\n[[player_files]]\nroot = \"profile\"\npath = \"Hardline/{uid}.json\"\nsoft = true\n";
    let w = world_on("eng-soft", false, soft);
    let rel = format!("profile/Hardline/{UID}.json");
    for (d, data) in [(&w.cher, &b"rep source"[..]), (&w.livo, &b"rep cible"[..])] {
        std::fs::create_dir_all(d.join("profile/Hardline")).unwrap();
        std::fs::write(d.join(&rel), data).unwrap();
    }
    let mut e = engine(&w, None);
    let tid = scenario(&w, &mut e, 4);
    // Soft conflict: non-blocking, the target file is never overwritten.
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert_eq!(std::fs::read(w.livo.join(&rel)).unwrap(), b"rep cible");
    let notes: Vec<String> = e.journal.event_details(&tid).unwrap().into_iter().filter(|d| d.starts_with("soft files")).collect();
    assert_eq!(notes, vec![format!("soft files not installed on the target (conflict): Hardline/{UID}.json")]);
}

#[test]
fn repeated_network_cuts_without_loss_or_duplicate() {
    let w = world("eng-flaky");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    // About one reply in two lost, after execution by the node.
    let mut e = engine(&w, Some(0x9E37_79B9_7F4A_7C15));
    let tid = scenario(&w, &mut e, 30);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    let total = rows(&w.cher.join("storage_1")).iter().filter(|r| r.0 == UID).count() + rows(&w.livo.join("storage_1")).iter().filter(|r| r.0 == UID).count();
    assert_eq!(total, 1, "le joueur existe exactement une fois");
    assert_eq!(others(&w.cher.join("storage_1")), oc);
    assert_eq!(others(&w.livo.join("storage_1")), ol);
}

#[test]
fn relay_crash_after_capture_then_resume() {
    let w = world("eng-crash");
    let tid = Tid::from_bytes([1; 16]);
    {
        let mut e = engine(&w, None);
        outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
        e.tick(1).unwrap();
        e.tick(2).unwrap();
        outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
        e.tick(3).unwrap();
        assert_eq!(state(&e, &tid), TransferState::Captured);
        // The relay dies here: nothing is written on the target yet.
    }
    let mut e = engine(&w, None);
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    assert!(!has_uid(&w.cher.join("storage_1")));
    assert!(has_uid(&w.livo.join("storage_1")));
}

#[test]
fn no_save_ack_cancels_without_touching_anything() {
    let w = world("eng-timeout");
    let avant_c = rows(&w.cher.join("storage_1"));
    let avant_l = rows(&w.livo.join("storage_1"));
    let mut e = engine(&w, None);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(100).unwrap();
    e.tick(101).unwrap();
    e.tick(100 + 61).unwrap();
    let t = e.journal.get(&Tid::from_bytes([1; 16])).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)));
    assert_eq!(rows(&w.cher.join("storage_1")), avant_c);
    assert_eq!(rows(&w.livo.join("storage_1")), avant_l);
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
}

#[test]
fn player_cancellation_before_departure_releases_lock() {
    let w = world("eng-cancel");
    let avant_c = rows(&w.cher.join("storage_1"));
    let avant_l = rows(&w.livo.join("storage_1"));
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Locked);
    // Cancellation coming from ANOTHER map: ignored.
    outbox(&w.livo, "cancel_x.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(3).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Locked);
    outbox(&w.cher, "cancel_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(4).unwrap();
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)));
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    // A late save ack restarts nothing.
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(5).unwrap();
    assert_eq!(rows(&w.cher.join("storage_1")), avant_c);
    assert_eq!(rows(&w.livo.join("storage_1")), avant_l);
}

#[test]
fn cancellation_after_save_ignored() {
    let w = world("eng-cancel-tard");
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    // The player has left (saved), then a cancellation arrives: it must undo nothing.
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(3).unwrap();
    outbox(&w.cher, "cancel_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    for t in 4..10 {
        e.tick(t).unwrap();
    }
    assert_eq!(state(&e, &tid), TransferState::Injected, "the confirmed departure completes");
}

#[test]
fn source_resaved_after_capture_cancels_without_loss() {
    let w = world("eng-conflit");
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(3).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Captured);
    // The source server rewrites the character after the capture (late write observed in game).
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("UPDATE Players SET Data = x'FF' WHERE UID = ?1", [UID]).unwrap();
    e.tick(4).unwrap();
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)));
    assert!(!has_uid(&w.livo.join("storage_1")), "no copy left on the target");
    let src = rows(&w.cher.join("storage_1"));
    assert_eq!(src.iter().find(|r| r.0 == UID).map(|r| r.2.clone()), Some(Some(vec![0xFF])), "most recent version kept");
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists(), "locks released");
    assert!(!w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json")).exists(), "porte jamais ouverte");
}

#[test]
fn source_rewritten_during_copy_never_two_playable_copies() {
    // Late write between inspection and deletion: the target received the copy, gate closed.
    let w = world("eng-tardif");
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    e.tick(3).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Captured);
    // Simulates "copy made, then source rewritten": we place the copy by hand, without a gate.
    let snap = e.journal.snapshot(&tid).unwrap();
    Connection::open(w.livo.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, ?2)", rusqlite::params![UID, snap.blob]).unwrap();
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("UPDATE Players SET Data = x'EE' WHERE UID = ?1", [UID]).unwrap();
    e.tick(4).unwrap();
    assert_eq!(e.journal.get(&tid).unwrap().fail_reason, Some(FailReason::RolledBack));
    assert!(!has_uid(&w.livo.join("storage_1")), "copy removed from the target");
    assert!(!w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json")).exists());
    assert!(has_uid(&w.cher.join("storage_1")));
}

#[test]
fn invalid_or_hostile_mod_messages_rejected() {
    let w = world("eng-hostile");
    let mut e = engine(&w, None);
    // Gate of another map, trapped uid, unreadable json, unknown name.
    outbox(&w.cher, "req_a.json", &format!(r#"{{"uid":"{UID}","gate":"l_to_c"}}"#));
    outbox(&w.cher, "req_b.json", r#"{"uid":"../../etc","gate":"c_to_l"}"#);
    outbox(&w.cher, "req_c.json", "pas du json");
    outbox(&w.cher, "zzz.json", "{}");
    e.tick(1).unwrap();
    assert!(e.journal.live().unwrap().is_empty());
    // The unreadable json survives the first reads (the mod may still be writing)…
    assert!(w.cher.join("profile/dzbs/state/outbox/req_c.json").exists());
    e.tick(2).unwrap();
    e.tick(3).unwrap();
    // … then is rejected.
    assert!(std::fs::read_dir(w.cher.join("profile/dzbs/state/outbox")).unwrap().next().is_none());
    // Forged arrival ack for an unknown transfer: no effect.
    outbox(&w.livo, "arrived_x.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([9; 16])));
    e.tick(4).unwrap();
    assert!(has_uid(&w.cher.join("storage_1")));
}

#[test]
fn request_written_in_two_steps_not_lost() {
    let w = world("eng-partiel");
    let mut e = engine(&w, None);
    // The relay reads a half-written file, then the mod finishes writing.
    let full = format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#);
    outbox(&w.cher, "req_p.json", &full[..10]);
    e.tick(1).unwrap();
    outbox(&w.cher, "req_p.json", &full);
    e.tick(2).unwrap();
    assert_eq!(e.journal.live().unwrap().len(), 1, "the request must be taken into account");
}

#[test]
fn cuts_over_25_seeds_never_a_duplicate() {
    for seed in 1..=25u64 {
        let w = world(&format!("eng-seed{seed}"));
        let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
        let mut e = engine(&w, Some(seed.wrapping_mul(0x2545_F491_4F6C_DD1D)));
        let tid = scenario(&w, &mut e, 40);
        assert_eq!(state(&e, &tid), TransferState::Completed, "graine {seed}");
        let n = rows(&w.cher.join("storage_1")).iter().filter(|r| r.0 == UID).count()
            + rows(&w.livo.join("storage_1")).iter().filter(|r| r.0 == UID).count();
        assert_eq!(n, 1, "seed {seed}: the player must exist exactly once");
        assert_eq!(others(&w.cher.join("storage_1")), oc, "graine {seed}");
        assert_eq!(others(&w.livo.join("storage_1")), ol, "graine {seed}");
    }
}

// ── Residence map ──

fn marker(map_dir: &Path, uid: &str) -> Option<serde_json::Value> {
    let p = map_dir.join(format!("profile/dzbs/state/homes/{uid}.json"));
    std::fs::read(p).ok().map(|b| serde_json::from_slice(&b).unwrap())
}

fn uid(s: &str) -> dzbs_core::Uid {
    dzbs_core::Uid::new(s).unwrap()
}

#[test]
fn residence_found_by_probe_and_published_everywhere() {
    let w = world("home-probe");
    let (oc, ol) = (rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    // The traveller has their character on Chernarus and connects on Livonia.
    outbox(&w.livo, "hello_1.json", &format!(r#"{{"uid":"{UID}"}}"#));
    e.tick(1).unwrap();
    let h = e.journal.home(&uid(UID)).unwrap().unwrap();
    assert_eq!((h.map.as_ref().map(|m| m.as_str()), h.published), (Some("chernarus"), true));
    for d in [&w.cher, &w.livo] {
        let m = marker(d, UID).unwrap();
        assert_eq!((m["map_id"].as_str(), m["port"].as_u64(), m["conflict"].as_bool(), m["rev"].as_i64()), (Some("chernarus"), Some(2302), Some(false), Some(1)));
    }
    // Read-only: no database touched; message acknowledged.
    assert_eq!((rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1"))), (oc, ol));
    assert!(std::fs::read_dir(w.livo.join("profile/dzbs/state/outbox")).unwrap().next().is_none());
}

#[test]
fn new_player_resides_on_joined_map() {
    // No draw: every map joined becomes the residence, whatever the order of the ids.
    for (from, file) in [("livonia", "hello_1.json"), ("chernarus", "hello_2.json")] {
        let w = world(&format!("home-new-{from}"));
        let mut e = engine(&w, None);
        let dir = if from == "livonia" { &w.livo } else { &w.cher };
        outbox(dir, file, r#"{"uid":"nouveau="}"#);
        e.tick(1).unwrap();
        let h = e.journal.home(&uid("nouveau=")).unwrap().unwrap();
        assert_eq!(h.map.as_ref().map(|m| m.as_str()), Some(from));
        assert_eq!(marker(&w.livo, "nouveau=").unwrap()["map_id"].as_str(), Some(from));
        assert_eq!(marker(&w.cher, "nouveau=").unwrap()["map_id"].as_str(), Some(from));
    // No row created anywhere: DayZ will create it on the assigned map.
        assert!(!rows(&w.cher.join("storage_1")).iter().chain(rows(&w.livo.join("storage_1")).iter()).any(|r| r.0 == "nouveau="));
    }
}

#[test]
fn character_on_two_maps_gives_a_conflict() {
    let w = world("home-conflict");
    // Same player present on both sides (dead row included: it counts).
    std::fs::remove_file(w.livo.join("storage_1/players.db")).unwrap();
    make_db(&w.livo.join("storage_1"), &[("carol=", true, b"C"), ("dave=", true, b"D"), ("erin=", false, b""), (UID, false, b"")]);
    let mut e = engine(&w, None);
    outbox(&w.cher, "hello_1.json", &format!(r#"{{"uid":"{UID}"}}"#));
    e.tick(1).unwrap();
    assert_eq!(e.journal.home(&uid(UID)).unwrap().unwrap().map, None);
    let m = marker(&w.cher, UID).unwrap();
    assert_eq!((m["conflict"].as_bool(), m["map_id"].as_str(), m["port"].as_u64()), (Some(true), Some(""), Some(0)));
}

#[test]
fn incomplete_probe_decides_nothing() {
    let w = world("home-probe-ko");
    // Livonia's database unreadable (missing): we cannot know whether the character is there.
    std::fs::remove_file(w.livo.join("storage_1/players.db")).unwrap();
    let mut e = engine(&w, None);
    outbox(&w.cher, "hello_1.json", r#"{"uid":"nouveau="}"#);
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    assert_eq!(e.journal.home(&uid("nouveau=")).unwrap(), None);
    assert!(marker(&w.cher, "nouveau=").is_none());
    assert!(w.cher.join("profile/dzbs/state/outbox/hello_1.json").exists(), "message kept for retry");
}

#[test]
fn transfer_switches_residence_before_unlocking() {
    let w = world("home-transfer");
    let mut e = engine(&w, None);
    outbox(&w.cher, "hello_0.json", &format!(r#"{{"uid":"{UID}"}}"#));
    e.tick(50).unwrap();
    assert_eq!(marker(&w.cher, UID).unwrap()["map_id"].as_str(), Some("chernarus"));
    let tid = scenario(&w, &mut e, 4);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    let h = e.journal.home(&uid(UID)).unwrap().unwrap();
    assert_eq!((h.map.as_ref().map(|m| m.as_str()), h.rev), (Some("livonia"), 2));
    for d in [&w.cher, &w.livo] {
        assert_eq!(marker(d, UID).unwrap()["map_id"].as_str(), Some("livonia"));
        assert_eq!(marker(d, UID).unwrap()["rev"].as_i64(), Some(2));
    }
}

#[test]
fn more_recent_marker_never_overwritten() {
    let w = world("home-stale");
    let mut e = engine(&w, None);
    outbox(&w.cher, "hello_0.json", &format!(r#"{{"uid":"{UID}"}}"#));
    e.tick(1).unwrap();
    // A marker of higher revision is already in place (publication replayed late).
    let p = w.livo.join(format!("profile/dzbs/state/homes/{UID}.json"));
    std::fs::write(&p, r#"{"rev":9,"map_id":"livonia","ip":"127.0.0.1","port":2402,"name":"livonia","conflict":false}"#).unwrap();
    e.journal.set_home(&uid(UID), None, 2, "test: forced republication").unwrap();
    e.tick(3).unwrap();
    assert_eq!(marker(&w.livo, UID).unwrap()["rev"].as_i64(), Some(9), "revision 2 refused");
    assert!(!e.journal.home(&uid(UID)).unwrap().unwrap().published, "still to republish");
    assert_eq!(marker(&w.cher, UID).unwrap()["rev"].as_i64(), Some(2), "les autres maps avancent");
}

#[test]
fn request_outside_residence_rejected() {
    let w = world("home-req");
    let mut e = engine(&w, None);
    e.journal.set_home(&uid(UID), Some(&dzbs_core::MapId::new("livonia").unwrap()), 1, "test").unwrap();
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(2).unwrap();
    assert!(e.journal.live().unwrap().is_empty());
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
}

#[test]
fn unpublished_residence_resumed_after_crash() {
    let w = world("home-crash");
    {
        let mut e = engine(&w, None);
        e.journal.set_home(&uid(UID), Some(&dzbs_core::MapId::new("chernarus").unwrap()), 1, "written then crash").unwrap();
    }
    assert!(marker(&w.cher, UID).is_none());
    let mut e = engine(&w, None);
    e.tick(2).unwrap();
    assert!(e.journal.home(&uid(UID)).unwrap().unwrap().published);
    assert_eq!(marker(&w.livo, UID).unwrap()["map_id"].as_str(), Some("chernarus"));
}

#[test]
fn conflict_at_injection_resolved_by_keeping_source() {
    let w = world("resolve");
    // The target already contains ANOTHER character of this player (created by a direct connection).
    std::fs::remove_file(w.livo.join("storage_1/players.db")).unwrap();
    make_db(&w.livo.join("storage_1"), &[("carol=", true, b"C"), (UID, true, b"PERSO NEUF"), ("dave=", true, b"D")]);
    let (oc, ol) = (rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    for t in 1..4 {
        e.tick(t).unwrap();
    }
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{}"}}"#, Tid::from_bytes([1; 16])));
    for t in 4..10 {
        e.tick(t).unwrap();
    }
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::Conflict)));
    assert!(w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    let h = Handler { config: w.config.clone(), busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
    let mut link = MemLink { h, chaos: None, down: Switch::default(), facts: w.facts.clone() };
    crate::resolve::keep_source(&mut e.journal, &mut link, &tid, 20).unwrap();
    // No database touched, locks released, nothing alive anymore; rerunning does nothing.
    assert_eq!((rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1"))), (oc, ol));
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(e.journal.live().unwrap().is_empty());
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.fail_reason, t.lock_token), (Some(FailReason::RolledBack), None));
    assert!(crate::resolve::keep_source(&mut e.journal, &mut link, &tid, 21).unwrap().starts_with("already resolved"));
    e.tick(22).unwrap();
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists(), "le moteur ne repose pas les verrous");
}

#[test]
fn residence_forgotten_then_reassigned() {
    let w = world("home-forget");
    let mut e = engine(&w, None);
    outbox(&w.cher, "hello_1.json", r#"{"uid":"nouveau="}"#);
    e.tick(1).unwrap();
    assert!(marker(&w.livo, "nouveau=").is_some());
    let h = Handler { config: w.config.clone(), busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
    let mut link = MemLink { h, chaos: None, down: Switch::default(), facts: w.facts.clone() };
    let maps = w.config.maps.keys().cloned().collect();
    let r = link.call(None, None, Op::ForgetHome { uid: uid("nouveau="), maps }).unwrap();
    assert!(matches!(r, Reply::Done { .. }), "{r:?}");
    assert!(e.journal.forget_home(&uid("nouveau="), 2, "test").unwrap());
    assert!(marker(&w.cher, "nouveau=").is_none() && marker(&w.livo, "nouveau=").is_none());
    // Reconnection: treated as new, revision restarted at 1 without being blocked by an old marker.
    outbox(&w.cher, "hello_2.json", r#"{"uid":"nouveau="}"#);
    e.tick(3).unwrap();
    assert_eq!(marker(&w.livo, "nouveau=").unwrap()["rev"].as_i64(), Some(1));
}

// ── Compliance before the lock ──

fn lm(s: &str) -> MapId {
    MapId::new(s).unwrap()
}

type Snap = (Vec<Row3>, Vec<Row3>);
type Row3 = (String, i64, Option<Vec<u8>>);

fn refused_file(w: &World) -> PathBuf {
    w.cher.join(format!("profile/dzbs/state/refused/{UID}.json"))
}

fn no_lock(w: &World) -> bool {
    !w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists() && !w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists()
}

/// Chernarus → Livonia travel request, then a few ticks (t = 100…).
fn demande(w: &World, e: &mut Eng, ticks: i64) -> Tid {
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    for t in 0..ticks {
        e.tick(100 + t).unwrap();
    }
    Tid::from_bytes([1; 16])
}

/// The trip is refused: Failed/Rejected, nothing was locked or written, refusal dropped for the mod.
fn assert_refuse(w: &World, e: &Eng, tid: &Tid, avant: &Snap, mot: &str) {
    let t = e.journal.get(tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::Rejected)), "{t:?}");
    assert!(no_lock(w), "no lock placed");
    assert_eq!((rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1"))), *avant, "players.db intactes");
    let f = std::fs::read_to_string(refused_file(w)).unwrap();
    assert!(f.contains(mot), "{f}");
}

fn avant(w: &World) -> Snap {
    (rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1")))
}

#[test]
fn compliant_goes_to_locked() {
    let w = world("conf-ok");
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 3);
    assert_eq!(state(&e, &tid), TransferState::Locked);
    assert!(w.facts.facts_calls() >= 1);
    assert!(w.facts.refused().is_empty() && !refused_file(&w).exists());
}

#[test]
fn target_with_extra_mods_is_compliant() {
    let w = world("conf-plus");
    w.facts.set(&lm("livonia"), Some(vec![("@A", FP_A), ("@Z", "fp-z")]), Some(GAME));
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 3);
    assert_eq!(state(&e, &tid), TransferState::Locked);
}

#[test]
fn mod_absent_on_target_refused_without_touching_anything() {
    let w = world("conf-absent");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![]), Some(GAME));
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 4);
    assert_refuse(&w, &e, &tid, &av, "mod @A absent");
    assert_eq!(w.facts.refused().len(), 1);
    // The following ticks do nothing anymore.
    e.tick(110).unwrap();
    assert_eq!(w.facts.refused().len(), 1);
    assert!(e.journal.live().unwrap().is_empty());
}

#[test]
fn different_fingerprint_refused() {
    let w = world("conf-fp");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![("@A", "autre")]), Some(GAME));
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 4);
    assert_refuse(&w, &e, &tid, &av, "mod @A differs");
}

#[test]
fn different_game_version_refused() {
    let w = world("conf-game");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![("@A", FP_A)]), Some("game-2"));
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 4);
    assert_refuse(&w, &e, &tid, &av, "different game version");
}

#[test]
fn unverifiable_fact_refused() {
    for (tag, src_none) in [("conf-none-dst", false), ("conf-none-src", true)] {
        let w = world(tag);
        let av = avant(&w);
        let m = lm(if src_none { "chernarus" } else { "livonia" });
        w.facts.set(&m, None, Some(GAME));
        let mut e = engine(&w, None);
        let tid = demande(&w, &mut e, 4);
        assert_refuse(&w, &e, &tid, &av, "cannot be verified");
        // Unknown game version: same.
        let w = world(&format!("{tag}-g"));
        let av = avant(&w);
        w.facts.set(&lm("livonia"), Some(vec![("@A", FP_A)]), None);
        let mut e = engine(&w, None);
        let tid = demande(&w, &mut e, 4);
        assert_refuse(&w, &e, &tid, &av, "cannot be verified");
    }
}

#[test]
fn facts_in_retry_stays_pending_then_refused_after_delay() {
    let w = world("conf-retry");
    w.facts.facts_down(true);
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 5);
    assert_eq!(state(&e, &tid), TransferState::Pending);
    assert!(no_lock(&w) && !refused_file(&w).exists());
    // The node comes back before the delay: the trip resumes normally.
    w.facts.facts_down(false);
    e.tick(110).unwrap();
    e.tick(111).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Locked);
    // Another trip: the node stays mute beyond capture_timeout_secs (60): unverifiable refusal.
    let w = world("conf-retry2");
    w.facts.facts_down(true);
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 3);
    e.tick(100 + 61).unwrap();
    assert_refuse(&w, &e, &tid, &avant(&w), "cannot be verified");
}

#[test]
fn refuse_in_retry_stays_pending() {
    let w = world("conf-refuse-retry");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![]), Some(GAME));
    w.facts.refuse_down(true);
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 6);
    assert_eq!(state(&e, &tid), TransferState::Pending);
    assert!(no_lock(&w) && !refused_file(&w).exists());
    w.facts.refuse_down(false);
    e.tick(110).unwrap();
    assert_refuse(&w, &e, &tid, &av, "mod @A absent");
}

#[test]
fn refuse_unexpected_reply_does_not_close() {
    let w = world("conf-refuse-odd");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![]), Some(GAME));
    w.facts.refuse_odd_reply(true);
    let mut e = engine(&w, None);
    let tid = demande(&w, &mut e, 6);
    assert_eq!(state(&e, &tid), TransferState::Pending, "non-Done reply: no closure");
    e.tick(108).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Pending, "still retrying");
    w.facts.refuse_odd_reply(false);
    e.tick(110).unwrap();
    assert_refuse(&w, &e, &tid, &av, "mod @A absent");
}

#[test]
fn relay_crash_between_refuse_and_fail_safe_replay() {
    let w = world("conf-crash");
    let av = avant(&w);
    w.facts.set(&lm("livonia"), Some(vec![]), Some(GAME));
    let tid = Tid::from_bytes([1; 16]);
    {
        let mut e = engine(&w, None);
        // Refuse executed by the node, reply lost: the relay cannot close the transfer.
        w.facts.lose_next_refuse_reply();
        let _ = demande(&w, &mut e, 1);
        assert_eq!(state(&e, &tid), TransferState::Pending);
        assert!(refused_file(&w).exists());
        // The relay dies here.
    }
    let mut e = engine(&w, None);
    e.tick(110).unwrap();
    assert_refuse(&w, &e, &tid, &av, "mod @A absent");
    assert_eq!(std::fs::read_dir(w.cher.join("profile/dzbs/state/refused")).unwrap().count(), 1, "un seul fichier de refus");
}

#[test]
fn conformity_off_keeps_old_behaviour() {
    let mut w = world("conf-off");
    if let Some(r) = w.config.relay.as_mut() {
        r.conformity = dzbs_core::config::Conformity::Off;
    }
    // Totally different target: without the check, the trip happens anyway.
    w.facts.set(&lm("livonia"), None, None);
    let mut e = engine(&w, None);
    let tid = scenario(&w, &mut e, 4);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert_eq!(w.facts.facts_calls(), 0, "no Facts requested");
}

// ── Server control by the Pi (real node, real process) ──

fn wait_for(mut ok: impl FnMut() -> bool) -> bool {
    (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        ok()
    })
}

#[test]
fn the_pi_starts_and_stops_a_server() {
    use dzbs_core::config::ServerControl;
    use dzbs_core::protocol::ServerAction;
    let mut w = world("pilotage");
    // Fake server: a real `sleep` process whose working folder is the Livonia instance.
    let sleep = ["/usr/bin/sleep", "/bin/sleep"].into_iter().find(|p| Path::new(p).exists()).unwrap();
    let ctl = ServerControl { dir: w.livo.clone(), command: vec![sleep.into(), "60".into()], log: "srv.log".into() };
    let livonia = dzbs_core::MapId::new("livonia").unwrap();
    w.config.maps.get_mut(&livonia).unwrap().server = Some(ctl);
    let mut link = MemLink { h: Handler { config: w.config.clone(), busy: Duration::from_millis(50), settle: Duration::from_millis(5) }, chaos: None, down: Switch::default(), facts: w.facts.clone() };
    let mut pids = |a: ServerAction| match link.call(None, None, Op::Server { map: livonia.clone(), action: a }).unwrap() {
        Reply::Server { pids } => pids,
        other => panic!("{other:?}"),
    };
    assert!(pids(ServerAction::Status).is_empty());
    pids(ServerAction::Start);
    assert!(wait_for(|| !pids(ServerAction::Status).is_empty()), "server not started");
    // Already running: no second process.
    pids(ServerAction::Start);
    assert_eq!(pids(ServerAction::Status).len(), 1);
    pids(ServerAction::Stop);
    assert!(wait_for(|| pids(ServerAction::Status).is_empty()), "server not stopped");
    // Map without [server]: explicit refusal.
    let r = link.call(None, None, Op::Server { map: dzbs_core::MapId::new("chernarus").unwrap(), action: ServerAction::Status }).unwrap();
    assert!(matches!(r, Reply::Error { .. }));
}

#[test]
fn acks_of_another_transfer_ignored() {
    // An ack or cancellation replayed from an old transfer does not touch the current transfer.
    let w = world("eng-tid");
    let avant_c = rows(&w.cher.join("storage_1"));
    let mut e = engine(&w, None);
    let tid = Tid::from_bytes([1; 16]);
    let ancien = Tid::from_bytes([9; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Locked);
    outbox(&w.cher, "saved_0.json", &format!(r#"{{"uid":"{UID}","tid":"{ancien}"}}"#));
    outbox(&w.cher, "cancel_0.json", &format!(r#"{{"uid":"{UID}","tid":"{ancien}"}}"#));
    e.tick(3).unwrap();
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.saved_at), (TransferState::Locked, None), "nothing moved");
    assert_eq!(rows(&w.cher.join("storage_1")), avant_c);
    // Ack and cancellation without tid: unreadable, rejected (the mod waits to see the lock).
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}"}}"#));
    outbox(&w.cher, "cancel_1.json", &format!(r#"{{"uid":"{UID}"}}"#));
    for t in 4..9 {
        e.tick(t).unwrap();
    }
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.saved_at), (TransferState::Locked, None));
    outbox(&w.cher, "cancel_2.json", &format!(r#"{{"uid":"{UID}","tid":"{tid}"}}"#));
    e.tick(9).unwrap();
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)));
    assert_eq!(rows(&w.cher.join("storage_1")), avant_c);
}

/// Brings the transfer to Captured (snapshot taken, nothing written on the target).
fn jusqu_a_capture(w: &World, e: &mut Eng) -> Tid {
    let tid = Tid::from_bytes([1; 16]);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    e.tick(1).unwrap();
    e.tick(2).unwrap();
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{tid}"}}"#));
    e.tick(3).unwrap();
    assert_eq!(state(e, &tid), TransferState::Captured);
    tid
}

fn terje(map_dir: &Path) -> PathBuf {
    map_dir.join(format!("terje_storage/profiles/{UID}.dat"))
}

#[test]
fn modified_mod_file_on_source_never_a_lost_character() {
    // Before the fix: the source row was deleted, then the conflict on the file
    // triggered the removal of the target copy → character absent from both maps.
    let w = world("eng-fichier-modifie");
    let oc = others(&w.cher.join("storage_1"));
    let ol = others(&w.livo.join("storage_1"));
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    std::fs::write(terje(&w.cher), b"skills modifies").unwrap();
    for t in 4..10 {
        e.tick(t).unwrap();
    }
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::RolledBack)));
    assert!(has_uid(&w.cher.join("storage_1")), "le perso reste sur la source");
    assert!(!has_uid(&w.livo.join("storage_1")), "aucune copie sur la cible");
    assert_eq!(std::fs::read(terje(&w.cher)).unwrap(), b"skills modifies");
    assert!(!terje(&w.livo).exists(), "mod file removed from the target");
    assert_eq!(others(&w.cher.join("storage_1")), oc);
    assert_eq!(others(&w.livo.join("storage_1")), ol);
}

#[test]
fn resume_after_partial_source_deletion_without_orphan() {
    // Crash between the deletion of the source row and that of its mod files.
    let w = world("eng-orphelin");
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    let snap = e.journal.snapshot(&tid).unwrap();
    std::fs::write(terje(&w.livo), b"skills").unwrap();
    Connection::open(w.livo.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, ?2)", rusqlite::params![UID, snap.blob]).unwrap();
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("DELETE FROM Players WHERE UID = ?1", [UID]).unwrap();
    assert!(terje(&w.cher).exists());
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    assert!(!terje(&w.cher).exists(), "source mod file removed on resume");
    assert_eq!(std::fs::read(terje(&w.livo)).unwrap(), b"skills");
}

#[test]
fn resume_after_arrival_does_not_reopen_gate() {
    // Crash after Open, before the switch to Injected; the player arrives in the meantime, the game
    // records their position and the mod leaves its ack (the arrival order stays in place).
    let w = world("eng-porte");
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    let snap = e.journal.snapshot(&tid).unwrap();
    std::fs::write(terje(&w.livo), b"skills").unwrap();
    std::fs::remove_file(terje(&w.cher)).unwrap();
    Connection::open(w.livo.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, ?2)", rusqlite::params![UID, snap.blob]).unwrap();
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("DELETE FROM Players WHERE UID = ?1", [UID]).unwrap();
    let porte = w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json"));
    std::fs::create_dir_all(porte.parent().unwrap()).unwrap();
    std::fs::write(&porte, format!(r#"{{"tid":"{tid}","gate":"l_to_c","x":1.0,"y":2.0,"z":3.0}}"#)).unwrap();
    arrive(&w.livo, &tid);
    e.tick(4).unwrap();
    save_position(&w.livo);
    let avant = rows(&w.livo.join("storage_1"));
    for t in 5..8 {
        e.tick(t).unwrap();
    }
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Completed, None), "pas de faux conflit");
    assert!(!porte.exists(), "gate removed at closure, never reopened");
    assert_eq!(rows(&w.livo.join("storage_1")), avant, "arrived player's row intact");
    assert!(!has_uid(&w.cher.join("storage_1")));
}

#[test]
fn unrecorded_arrival_does_not_close() {
    // Arrival ack without the new position in the database (Save() not written yet),
    // after a periodic save PRIOR to arrival (row already different from the snapshot).
    let w = world("eng-save");
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    let porte = w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json"));
    assert!(porte.exists());
    save_position(&w.livo);
    outbox(&w.livo, "arrived_1.json", &format!(r#"{{"uid":"{UID}","tid":"{tid}"}}"#));
    for t in 5..9 {
        e.tick(t).unwrap();
    }
    assert_eq!(state(&e, &tid), TransferState::Injected, "closure deferred");
    assert!(porte.exists(), "gate kept: a reconnection replays the arrival");
    assert!(w.livo.join("profile/dzbs/state/outbox/arrived_1.json").exists(), "ack kept");
    // The database finally receives the position: closure.
    save_position(&w.livo);
    e.tick(9).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert!(!porte.exists());
}

/// Exactly one copy of the traveller across both maps, the other players byte-for-byte intact.
fn one_copy_others_intact(w: &World, oc: &[(String, i64, Option<Vec<u8>>)], ol: &[(String, i64, Option<Vec<u8>>)]) {
    let n = [&w.cher, &w.livo].iter().map(|d| rows(&d.join("storage_1")).iter().filter(|r| r.0 == UID).count()).sum::<usize>();
    assert_eq!(n, 1, "the player exists exactly once");
    assert_eq!(others(&w.cher.join("storage_1")), oc);
    assert_eq!(others(&w.livo.join("storage_1")), ol);
}

#[test]
fn node_crash_inside_inject_files_written_row_missing() {
    // Inject writes the mod files then the row: crash in between. The target holds the files
    // without the row, the source is intact; the resume must finish the trip without a duplicate.
    let w = world("eng-coupure-inject");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    std::fs::write(terje(&w.livo), b"skills").unwrap();
    assert!(!has_uid(&w.livo.join("storage_1")));
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    assert!(!has_uid(&w.cher.join("storage_1")));
    assert!(!terje(&w.cher).exists());
    assert_eq!(std::fs::read(terje(&w.livo)).unwrap(), b"skills");
    one_copy_others_intact(&w, &oc, &ol);
}

#[test]
fn crash_between_inject_and_source_deletion() {
    // Inject complete (files + row on the target, gate closed), crash before DeleteSource:
    // two rows, one of them unplayable. The resume deletes the source and opens the gate.
    let w = world("eng-coupure-delete");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    let snap = e.journal.snapshot(&tid).unwrap();
    std::fs::write(terje(&w.livo), b"skills").unwrap();
    Connection::open(w.livo.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, ?2)", rusqlite::params![UID, snap.blob]).unwrap();
    let porte = w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json"));
    assert!(!porte.exists(), "gate still closed while both rows exist");
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    assert!(porte.exists());
    assert!(!terje(&w.cher).exists());
    one_copy_others_intact(&w, &oc, &ol);
}

#[test]
fn unreadable_arrival_ack_dropped_then_next_connection_closes() {
    // The arrival ack is unreadable 3 times in a row: rejected. The transfer is not lost: it stays
    // Injected with the locks and the arrival order kept, and the next connection (arrival replayed
    // by the mod, new ack) closes it.
    let w = world("eng-ack-illisible");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    let porte = w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json"));
    save_position(&w.livo);
    outbox(&w.livo, "arrived_1.json", "{\"uid\":");
    for t in 5..12 {
        e.tick(t).unwrap();
    }
    assert!(!w.livo.join("profile/dzbs/state/outbox/arrived_1.json").exists(), "unreadable ack rejected");
    assert_eq!(state(&e, &tid), TransferState::Injected, "never closed without proof of arrival");
    assert!(porte.exists(), "gate kept: the next connection replays the arrival");
    assert!(w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    // Next connection: arrival replayed, new ack, then the mod's repeated Save().
    arrive(&w.livo, &tid);
    e.tick(12).unwrap();
    save_position(&w.livo);
    e.tick(13).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert!(!porte.exists());
    one_copy_others_intact(&w, &oc, &ol);
}

/// Conflict "absent from both maps": the source row and its mod file vanished after the capture.
fn absent_from_both(tag: &str) -> (World, Eng, Tid, MemLink) {
    absent_from_both_in(world(tag))
}

fn absent_from_both_in(w: World) -> (World, Eng, Tid, MemLink) {
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("DELETE FROM Players WHERE UID = ?1", [UID]).unwrap();
    std::fs::remove_file(terje(&w.cher)).unwrap();
    e.tick(4).unwrap();
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.state, t.fail_reason), (TransferState::Failed, Some(FailReason::Conflict)));
    let h = Handler { config: w.config.clone(), busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
    let link = MemLink { h, chaos: None, down: Switch::default(), facts: w.facts.clone() };
    (w, e, tid, link)
}

#[test]
fn absent_from_both_restored_from_the_snapshot() {
    let (w, mut e, tid, mut link) = absent_from_both("restore");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let snap = e.journal.snapshot(&tid).unwrap();
    // Dry run: checks only.
    let msg = crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 20, false).unwrap();
    assert!(msg.starts_with("dry run"), "{msg}");
    assert!(!has_uid(&w.cher.join("storage_1")) && !terje(&w.cher).exists());
    assert_eq!(e.journal.get(&tid).unwrap().fail_reason, Some(FailReason::Conflict));
    // Write: row and mod file back on the source, locks released, residence unchanged.
    crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 21, true).unwrap();
    assert_eq!(row_data(&w.cher), Some(snap.blob.clone()));
    assert_eq!(std::fs::read(terje(&w.cher)).unwrap(), b"skills");
    assert!(!has_uid(&w.livo.join("storage_1")));
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    let t = e.journal.get(&tid).unwrap();
    assert_eq!((t.fail_reason, t.lock_token), (Some(FailReason::RolledBack), None));
    assert_ne!(e.journal.home(&t.uid).unwrap().and_then(|h| h.map), Some(t.target.clone()));
    assert_eq!(others(&w.cher.join("storage_1")), oc);
    assert_eq!(others(&w.livo.join("storage_1")), ol);
    // Rerun: refused, nothing rewritten.
    assert!(crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 22, true).is_err());
    e.tick(23).unwrap();
    assert_eq!(row_data(&w.cher), Some(snap.blob));
}

#[test]
fn restore_refused_when_a_mandatory_file_differs() {
    let (w, mut e, tid, mut link) = absent_from_both("restore-fichier");
    std::fs::write(terje(&w.cher), b"autre contenu").unwrap();
    assert!(crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 20, true).is_err());
    assert!(!has_uid(&w.cher.join("storage_1")), "no row written when a file conflicts");
    assert_eq!(std::fs::read(terje(&w.cher)).unwrap(), b"autre contenu");
    let t = e.journal.get(&tid).unwrap();
    assert_eq!(t.fail_reason, Some(FailReason::Conflict));
    assert!(t.lock_token.is_some(), "locks kept");
}

#[test]
fn restore_refused_when_a_third_map_holds_the_player() {
    let sak = tmpdir("restore-sakhal");
    std::fs::create_dir_all(sak.join("storage_1")).unwrap();
    std::fs::create_dir_all(sak.join("profile/dzbs/state/outbox")).unwrap();
    make_db(&sak.join("storage_1"), &[("frank=", true, b"F"), (UID, true, b"AUTRE PERSO"), ("gina=", true, b"G")]);
    let extra = format!(
        "\n[maps.sakhal]\nmission_dir = \"{s}/mission\"\nstorage_dir = \"{s}/storage_1\"\nprofile_dir = \"{s}/profile\"\naddress = \"127.0.0.1\"\nport = 2502\n\n[[gates]]\nid = \"c_to_s\"\nmap = \"chernarus\"\nlinks_to = \"sakhal\"\nposition = [7.0, 8.0, 9.0]\n\n[[gates]]\nid = \"s_to_c\"\nmap = \"sakhal\"\nlinks_to = \"chernarus\"\nposition = [1.0, 1.0, 1.0]\n",
        s = sak.display()
    );
    let (w, mut e, tid, mut link) = absent_from_both_in(world_on("restore-trois", false, &extra));
    let r = crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 20, true);
    assert!(matches!(&r, Err(crate::resolve::ResolveError::Refused(m)) if m.contains("sakhal")), "{r:?}");
    assert!(!has_uid(&w.cher.join("storage_1")));
    assert_eq!(e.journal.get(&tid).unwrap().fail_reason, Some(FailReason::Conflict));
}

#[test]
fn restore_refused_when_a_map_holds_the_player() {
    let (w, mut e, tid, mut link) = absent_from_both("restore-refus");
    // A new character appeared on the target in the meantime: nothing is written.
    Connection::open(w.livo.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, X'4E4555')", [UID]).unwrap();
    let before = (rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1")));
    for write in [false, true] {
        let r = crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 20, write);
        assert!(matches!(r, Err(crate::resolve::ResolveError::Refused(_))), "{r:?}");
    }
    assert_eq!((rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1"))), before);
    assert_eq!(e.journal.get(&tid).unwrap().fail_reason, Some(FailReason::Conflict));
}

#[test]
fn restore_after_lost_write_reply_completes() {
    // The row is back on the source (lost reply, or restored by hand) but its mod file is missing:
    // the rerun writes the file back before closing.
    let (w, mut e, tid, mut link) = absent_from_both("restore-reprise");
    let snap = e.journal.snapshot(&tid).unwrap();
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, ?2)", rusqlite::params![UID, snap.blob]).unwrap();
    let msg = crate::resolve::restore_source(&mut e.journal, &mut link, &all_maps(&w), &tid, 20, true).unwrap();
    assert!(msg.starts_with("restored"), "{msg}");
    assert_eq!(rows(&w.cher.join("storage_1")).iter().filter(|r| r.0 == UID).count(), 1);
    assert_eq!(std::fs::read(terje(&w.cher)).unwrap(), b"skills", "missing mod file written back");
    assert_eq!(e.journal.get(&tid).unwrap().lock_token, None);
}

fn direct_link(w: &World) -> (MemLink, Switch) {
    let h = Handler { config: w.config.clone(), busy: Duration::from_millis(50), settle: Duration::from_millis(5) };
    let down = Switch::default();
    (MemLink { h, chaos: None, down: down.clone(), facts: w.facts.clone() }, down)
}

#[test]
fn audit_reports_discrepancies_and_writes_nothing() {
    let w = world("audit");
    let mut e = engine(&w, None);
    let tid = scenario(&w, &mut e, 4);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    let maps: Vec<MapId> = w.config.maps.keys().cloned().collect();
    let (mut link, down) = direct_link(&w);
    // After a clean trip: residence on Livonia, character on Livonia only.
    let rep = crate::audit::run(&e.journal, &mut link, &maps).unwrap();
    assert_eq!((rep.checked, rep.findings.len(), rep.in_transit.len()), (1, 0, 0));
    // A copy reappears on Chernarus (restored by hand): duplicate reported, nothing written.
    Connection::open(w.cher.join("storage_1/players.db")).unwrap().execute("INSERT INTO Players (Alive, UID, Data) VALUES (1, ?1, X'41')", [UID]).unwrap();
    let before = (rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1")));
    let rep = crate::audit::run(&e.journal, &mut link, &maps).unwrap();
    assert!(matches!(rep.findings.as_slice(), [crate::audit::Finding::Duplicate { maps, .. }] if maps.len() == 2), "{:?}", rep.findings);
    assert_eq!((rows(&w.cher.join("storage_1")), rows(&w.livo.join("storage_1"))), before);
    // An unreachable map stops the audit: never reported as "absent".
    down.set(true);
    assert!(crate::audit::run(&e.journal, &mut link, &maps).is_err());
}

#[test]
fn audit_lists_open_trips_without_judging_them() {
    let w = world("audit-transit");
    let mut e = engine(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    let maps: Vec<MapId> = w.config.maps.keys().cloned().collect();
    let (mut link, _) = direct_link(&w);
    let rep = crate::audit::run(&e.journal, &mut link, &maps).unwrap();
    assert!(rep.findings.is_empty(), "{:?}", rep.findings);
    assert!(matches!(rep.in_transit.as_slice(), [(t, found)] if t.tid == tid && found.len() == 1));
}

/// Link whose `Unlock` times out (node unreachable at that precise moment).
struct NoUnlock<'a>(&'a mut MemLink);

impl NodeLink for NoUnlock<'_> {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        if matches!(op, Op::Unlock { .. }) {
            return Err(LinkError::Timeout);
        }
        self.0.call(tid, token, op)
    }
}

#[test]
fn restore_with_failed_unlock_finished_by_keep_source() {
    let (w, mut e, tid, mut link) = absent_from_both("restore-unlock");
    let snap = e.journal.snapshot(&tid).unwrap();
    let r = crate::resolve::restore_source(&mut e.journal, &mut NoUnlock(&mut link), &all_maps(&w), &tid, 20, true);
    assert!(matches!(&r, Err(crate::resolve::ResolveError::Node(m)) if m.contains("--keep-source")), "{r:?}");
    assert_eq!(row_data(&w.cher), Some(snap.blob.clone()), "row restored before the unlock");
    assert!(w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists(), "locks still there");
    // The advertised follow-up releases the locks without writing anything.
    let msg = crate::resolve::keep_source(&mut e.journal, &mut link, &tid, 21).unwrap();
    assert!(msg.starts_with("resolved"), "{msg}");
    assert!(!w.cher.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    assert_eq!(e.journal.get(&tid).unwrap().lock_token, None);
    assert_eq!(row_data(&w.cher), Some(snap.blob));
}

fn all_maps(w: &World) -> Vec<MapId> {
    w.config.maps.keys().cloned().collect()
}

fn row_data(map_dir: &Path) -> Option<Vec<u8>> {
    rows(&map_dir.join("storage_1")).into_iter().find(|r| r.0 == UID).and_then(|r| r.2)
}

#[test]
fn relay_restarted_after_arrival_ack_still_closes() {
    // The fingerprint reference is lost on restart; the mod's repeated Save() calls are enough.
    let w = world("eng-redemarrage");
    let tid = {
        let mut e = engine(&w, None);
        let tid = jusqu_a_capture(&w, &mut e);
        e.tick(4).unwrap();
        arrive(&w.livo, &tid);
        e.tick(5).unwrap();
        save_position(&w.livo); // second Save() seen by nobody: the relay dies
        tid
    };
    let mut e = engine(&w, None);
    e.tick(6).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected, "new reference taken");
    save_position(&w.livo); // next repeated Save()
    e.tick(7).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert!(!w.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json")).exists());
    assert_eq!(rows(&w.livo.join("storage_1")).iter().filter(|r| r.0 == UID).count(), 1);
    assert!(!has_uid(&w.cher.join("storage_1")));
}

// ── Several PCs: Chernarus on "pca", Livonia on "pcb" (one node per PC) ──

fn compte(w: &World) -> usize {
    rows(&w.cher.join("storage_1")).iter().filter(|r| r.0 == UID).count() + rows(&w.livo.join("storage_1")).iter().filter(|r| r.0 == UID).count()
}

#[test]
fn two_pc_nominal_trip() {
    let w = world_multi("multi-ok");
    assert_eq!(w.config.host_commands().len(), 2, "two hosts configured");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let mut e = engine(&w, None);
    let tid = scenario(&w, &mut e, 4);
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert!(!has_uid(&w.cher.join("storage_1")));
    let l = rows(&w.livo.join("storage_1"));
    assert_eq!(l.iter().filter(|r| r.0 == UID).map(|r| r.2.clone()).next(), Some(Some(b"INVENTAIRE\xA0\xA0".to_vec())));
    assert_eq!((others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1"))), (oc, ol));
    assert!(w.livo.join(format!("terje_storage/profiles/{UID}.dat")).exists());
    for d in [&w.cher, &w.livo] {
        assert!(!d.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
    }
}

#[test]
fn two_pc_cuts_over_25_seeds_never_a_duplicate() {
    for seed in 1..=25u64 {
        let w = world_multi(&format!("multi-seed{seed}"));
        let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
        let mut e = engine(&w, Some(seed.wrapping_mul(0x2545_F491_4F6C_DD1D)));
        // Every multi-PC operation requires two replies: more attempts per second.
        let tid = scenario_n(&w, &mut e, 40, 3);
        // Two PCs each losing one reply in two: the database fingerprint may only be taken
        // after the first save. The mod repeats `Save()` every 5 s until closure.
        let mut t = 10_000;
        for _ in 0..5 {
            if state(&e, &tid) == TransferState::Completed {
                break;
            }
            save_position(&w.livo);
            for _ in 0..40 {
                t += 1;
                e.tick(t).unwrap();
            }
        }
        assert_eq!(state(&e, &tid), TransferState::Completed, "graine {seed}");
        assert_eq!(compte(&w), 1, "seed {seed}: the player must exist exactly once");
        assert_eq!((others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1"))), (oc, ol), "graine {seed}");
    }
}

#[test]
fn two_pc_relay_crash_after_capture_then_resume() {
    let w = world_multi("multi-crash");
    let tid = {
        let mut e = engine(&w, None);
        jusqu_a_capture(&w, &mut e)
    };
    let mut e = engine(&w, None);
    e.tick(4).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Injected);
    assert!(!has_uid(&w.cher.join("storage_1")));
    assert!(has_uid(&w.livo.join("storage_1")));
}

#[test]
fn target_pc_off_after_capture_resumes_on_power_on() {
    let w = world_multi("multi-cible-off");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let (mut e, sw) = engine_down(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    sw["pcb"].set(true);
    for t in 10..20 {
        let _ = e.tick(t);
    }
    // Nothing written on the target, the original stays at the source: a single copy.
    assert_eq!(state(&e, &tid), TransferState::Captured);
    assert!(has_uid(&w.cher.join("storage_1")) && !has_uid(&w.livo.join("storage_1")));
    sw["pcb"].set(false);
    for t in 20..24 {
        e.tick(t).unwrap();
    }
    assert_eq!(state(&e, &tid), TransferState::Injected);
    arrive(&w.livo, &tid);
    e.tick(30).unwrap();
    save_position(&w.livo);
    e.tick(31).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert_eq!(compte(&w), 1);
    assert_eq!((others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1"))), (oc, ol));
}

#[test]
fn target_pc_off_at_request_nothing_leaves() {
    let w = world_multi("multi-demande-off");
    let (mut e, sw) = engine_down(&w, None);
    sw["pcb"].set(true);
    outbox(&w.cher, "req_1.json", &format!(r#"{{"uid":"{UID}","gate":"c_to_l"}}"#));
    let tid = Tid::from_bytes([1; 16]);
    for t in 1..6 {
        let _ = e.tick(t);
    }
    // `Locked` is only an intention in the journal: capture requires the lock placed on BOTH PCs.
    outbox(&w.cher, "saved_1.json", &format!(r#"{{"uid":"{UID}","tid":"{tid}"}}"#));
    for t in 6..12 {
        let _ = e.tick(t);
    }
    let st = e.journal.get(&tid).ok().map(|x| x.state);
    assert!(matches!(st, None | Some(TransferState::Pending) | Some(TransferState::Locked) | Some(TransferState::Failed)), "{st:?}");
    assert!(e.journal.snapshot(&tid).is_err(), "aucune capture");
    assert!(has_uid(&w.cher.join("storage_1")) && !has_uid(&w.livo.join("storage_1")));
    assert!(!w.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
}

#[test]
fn pc_off_no_residence_decided_blindly() {
    let w = world_multi("multi-source-off");
    let (mut e, sw) = engine_down(&w, None);
    sw["pca"].set(true);
    // Livonia is still read (partial poll), but Chernarus might hold the character: nothing is decided.
    outbox(&w.livo, "hello_1.json", r#"{"uid":"nouveau="}"#);
    for t in 1..4 {
        e.tick(t).unwrap();
    }
    assert!(e.journal.home(&uid("nouveau=")).unwrap().and_then(|h| h.map).is_none());
    assert!(marker(&w.livo, "nouveau=").is_none());
    sw["pca"].set(false);
    for t in 4..7 {
        e.tick(t).unwrap();
    }
    assert_eq!(e.journal.home(&uid("nouveau=")).unwrap().and_then(|h| h.map).map(|m| m.as_str().to_owned()).as_deref(), Some("livonia"));
}

/// Simulated node facts (Op::Facts) and Facts / Refuse failures, shared between all links.
#[derive(Clone, Default)]
pub(crate) struct FakeFacts(Arc<Mutex<FactsState>>);

#[derive(Default)]
struct FactsState {
    table: BTreeMap<MapId, MapFacts>,
    /// Facts: the link fails (Retry on the engine side).
    facts_down: bool,
    /// Refuse: the link fails BEFORE execution.
    refuse_down: bool,
    /// Refuse: executed, reply lost (once).
    refuse_lose_reply: bool,
    /// Refuse: the node answers something other than Done (as long as the option is active).
    refuse_odd_reply: bool,
    facts_calls: u32,
    refused: Vec<(MapId, String)>,
}

pub(crate) const FP_A: &str = "fp-a";
pub(crate) const GAME: &str = "game-1";

impl FakeFacts {
    /// All maps load the @A mod (same fingerprint) and the same executable: compliant.
    pub(crate) fn conformes(config: &Config) -> Self {
        let f = FakeFacts::default();
        for m in config.maps.keys() {
            f.set(m, Some(vec![("@A", FP_A)]), Some(GAME));
        }
        f
    }

    fn st(&self) -> std::sync::MutexGuard<'_, FactsState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set(&self, map: &MapId, mods: Option<Vec<(&str, &str)>>, game: Option<&str>) {
        let mods = mods.map(|v| v.into_iter().map(|(n, f)| ModFact { name: n.into(), fingerprint: f.into() }).collect());
        self.st().table.insert(map.clone(), MapFacts { map: map.clone(), mods, game: game.map(Into::into), origin: "running".into() });
    }

    pub(crate) fn facts_down(&self, v: bool) {
        self.st().facts_down = v;
    }
    pub(crate) fn refuse_down(&self, v: bool) {
        self.st().refuse_down = v;
    }
    pub(crate) fn lose_next_refuse_reply(&self) {
        self.st().refuse_lose_reply = true;
    }
    pub(crate) fn refuse_odd_reply(&self, v: bool) {
        self.st().refuse_odd_reply = v;
    }
    pub(crate) fn facts_calls(&self) -> u32 {
        self.st().facts_calls
    }
    pub(crate) fn refused(&self) -> Vec<(MapId, String)> {
        self.st().refused.clone()
    }

    fn lose_refuse_reply(&self) -> bool {
        std::mem::take(&mut self.st().refuse_lose_reply)
    }

    /// Facts answered from the table; Refuse traced (then executed by the real node, unless failing).
    pub(crate) fn intercept(&self, op: &Op) -> Result<Option<Reply>, LinkError> {
        let mut st = self.st();
        match op {
            Op::Facts { maps } => {
                if st.facts_down {
                    return Err(LinkError::Timeout);
                }
                st.facts_calls += 1;
                let maps = maps.iter().map(|m| st.table.get(m).cloned().unwrap_or(MapFacts { map: m.clone(), mods: None, game: None, origin: "config".into() })).collect();
                Ok(Some(Reply::Facts { maps }))
            }
            Op::Refuse { map, reason, .. } => {
                if st.refuse_down {
                    return Err(LinkError::Timeout);
                }
                st.refused.push((map.clone(), reason.clone()));
                if st.refuse_odd_reply {
                    return Ok(Some(Reply::Mods { actions: vec![] }));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}

/// Shared switch ("cut" link): `Send`, required by the router's parallel Poll.
#[derive(Clone, Default)]
struct Switch(Arc<AtomicBool>);

impl Switch {
    fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    fn set(&self, v: bool) {
        self.0.store(v, Ordering::SeqCst)
    }
}

// ── Gate occupancy (smoke of the opposite gate) ──

fn occ_file(map_dir: &Path, gate: &str) -> Option<serde_json::Value> {
    std::fs::read(map_dir.join("profile/dzbs/state/occupancy").join(format!("{gate}.json"))).ok().map(|b| serde_json::from_slice(&b).unwrap())
}

fn outbox_vide(map_dir: &Path) -> bool {
    std::fs::read_dir(map_dir.join("profile/dzbs/state/outbox")).unwrap().next().is_none()
}

#[test]
fn occupancy_published_on_opposite_map_then_acknowledged() {
    let w = world("occ-ok");
    let mut e = engine(&w, None);
    outbox(&w.cher, "occ_c_to_l.json", r#"{"gate":"c_to_l","count":2}"#);
    e.tick(1).unwrap();
    // Chernarus's zone (gate c_to_l) feeds the opposite gate: l_to_c, on Livonia.
    let f = occ_file(&w.livo, "l_to_c").expect("fichier d'occupation");
    assert_eq!(f["count"], 2);
    assert!(f["utc"].as_u64().unwrap() > 0);
    assert!(occ_file(&w.cher, "c_to_l").is_none() && occ_file(&w.cher, "l_to_c").is_none());
    assert!(outbox_vide(&w.cher));
    // Back to zero: the file follows.
    outbox(&w.cher, "occ_c_to_l.json", r#"{"gate":"c_to_l","count":0}"#);
    e.tick(2).unwrap();
    assert_eq!(occ_file(&w.livo, "l_to_c").unwrap()["count"], 0);
}

#[test]
fn invalid_occupancy_or_from_another_map_rejected() {
    let w = world("occ-hostile");
    let mut e = engine(&w, None);
    // Gate of the other map, unknown gate, absurd number, extra field, trapped path.
    outbox(&w.cher, "occ_a.json", r#"{"gate":"l_to_c","count":1}"#);
    outbox(&w.cher, "occ_b.json", r#"{"gate":"nulle_part","count":1}"#);
    outbox(&w.cher, "occ_c.json", r#"{"gate":"c_to_l","count":4000000}"#);
    outbox(&w.cher, "occ_d.json", r#"{"gate":"c_to_l","count":1,"x":1}"#);
    outbox(&w.cher, "occ_e.json", r#"{"gate":"../../etc","count":1}"#);
    for t in 1..=4 {
        e.tick(t).unwrap();
    }
    assert!(outbox_vide(&w.cher));
    assert!(occ_file(&w.livo, "l_to_c").is_none() && occ_file(&w.cher, "c_to_l").is_none() && occ_file(&w.cher, "l_to_c").is_none());
    assert!(!w.livo.join("profile/dzbs/state/occupancy").exists() || std::fs::read_dir(w.livo.join("profile/dzbs/state/occupancy")).unwrap().next().is_none());
}

#[test]
fn failed_occupancy_publication_does_not_affect_a_transfer() {
    let w = world_multi("occ-panne");
    let (oc, ol) = (others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1")));
    let (mut e, sw) = engine_down(&w, None);
    let tid = jusqu_a_capture(&w, &mut e);
    sw["pcb"].set(true);
    outbox(&w.cher, "occ_c_to_l.json", r#"{"gate":"c_to_l","count":1}"#);
    for t in 100..110 {
        e.tick(t).unwrap(); // never an error reported to the engine
    }
    // Message kept for retry; the transfer did not move.
    assert!(!outbox_vide(&w.cher));
    assert_eq!(state(&e, &tid), TransferState::Captured);
    assert!(has_uid(&w.cher.join("storage_1")) && !has_uid(&w.livo.join("storage_1")));
    // Beyond 60 s unreachable: dropped (acknowledged), without accumulation.
    for t in [120, 150, 175] {
        e.tick(t).unwrap();
    }
    assert!(outbox_vide(&w.cher));
    assert!(occ_file(&w.livo, "l_to_c").is_none());
    // The transfer resumes and ends normally.
    sw["pcb"].set(false);
    for t in 200..204 {
        e.tick(t).unwrap();
    }
    assert_eq!(state(&e, &tid), TransferState::Injected);
    arrive(&w.livo, &tid);
    e.tick(210).unwrap();
    save_position(&w.livo);
    e.tick(211).unwrap();
    assert_eq!(state(&e, &tid), TransferState::Completed);
    assert_eq!(compte(&w), 1);
    assert_eq!((others(&w.cher.join("storage_1")), others(&w.livo.join("storage_1"))), (oc, ol));
}

#[test]
fn occupancy_publication_succeeds_when_map_returns() {
    let w = world_multi("occ-retour");
    let (mut e, sw) = engine_down(&w, None);
    sw["pcb"].set(true);
    outbox(&w.cher, "occ_c_to_l.json", r#"{"gate":"c_to_l","count":3}"#);
    e.tick(1).unwrap();
    e.tick(5).unwrap();
    assert!(!outbox_vide(&w.cher) && occ_file(&w.livo, "l_to_c").is_none());
    sw["pcb"].set(false);
    e.tick(20).unwrap(); // within 60 s: republished
    assert_eq!(occ_file(&w.livo, "l_to_c").unwrap()["count"], 3);
    assert!(outbox_vide(&w.cher));
}
