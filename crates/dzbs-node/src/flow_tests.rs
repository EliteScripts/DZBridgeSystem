//! End-to-end node tests: full transfer between two multi-player players.db files,
//! replay after a crash, fencing, rollback, and protection of the other players.

use crate::playersdb::tests::{make_db, tmpdir};
use crate::serve::{serve, Handler};
use dzbs_core::config::Config;
use dzbs_core::protocol::{Arrival, Capture, ErrorKind, Op, Reply, Request, Response, PROTOCOL_VERSION};
use dzbs_core::{GateId, MapId, Tid, Uid};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::time::Duration;

const UID: &str = "joueur-transfere=";

struct Env {
    h: Handler,
    cher: PathBuf,
    livo: PathBuf,
}

fn env(tag: &str) -> Env {
    let base = tmpdir(tag);
    let cher = base.join("cher");
    let livo = base.join("livo");
    for d in [&cher, &livo] {
        std::fs::create_dir_all(d.join("storage_1")).unwrap();
        std::fs::create_dir_all(d.join("profile")).unwrap();
        std::fs::create_dir_all(d.join("terje_storage/profiles")).unwrap();
    }
    // Each database contains other players who must never move.
    make_db(&cher.join("storage_1"), &[("alice=", true, b"A-cher"), (UID, true, b"PERSO-COMPLET"), ("bob=", true, b"B-cher")]);
    make_db(&livo.join("storage_1"), &[("carol=", true, b"C-livo"), ("dave=", false, b""), ("erin=", true, b"E-livo")]);
    std::fs::write(cher.join(format!("terje_storage/profiles/{UID}.dat")), b"skills").unwrap();
    let toml = format!(
        r#"
[maps.chernarus]
hub = true
mission_dir = "{c}/mission"
storage_dir = "{c}/storage_1"
profile_dir = "{c}/profile"
terje_dir = "{c}/terje_storage"

[maps.livonia]
mission_dir = "{l}/mission"
storage_dir = "{l}/storage_1"
profile_dir = "{l}/profile"
terje_dir = "{l}/terje_storage"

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
        c = cher.display().to_string().replace('\\', "/"),
        l = livo.display().to_string().replace('\\', "/")
    );
    let config = Config::parse(&toml).unwrap();
    Env { h: Handler { config, busy: Duration::from_millis(50), settle: Duration::from_millis(10) }, cher, livo }
}

fn m(s: &str) -> MapId {
    MapId::new(s).unwrap()
}

fn uid() -> Uid {
    Uid::new(UID).unwrap()
}

fn req(tid: &Tid, token: u64, op: Op) -> Request {
    Request { v: PROTOCOL_VERSION, id: 1, tid: Some(tid.clone()), token: Some(token), op }
}

fn arrival() -> Arrival {
    Arrival { gate: GateId::new("l_to_c").unwrap(), position: [4.0, 5.0, 6.0] }
}

fn all_rows(storage: &Path) -> Vec<(String, i64, Option<Vec<u8>>)> {
    let c = Connection::open(storage.join("players.db")).unwrap();
    let mut st = c.prepare("SELECT UID, Alive, Data FROM Players ORDER BY UID").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn others(storage: &Path) -> Vec<(String, i64, Option<Vec<u8>>)> {
    all_rows(storage).into_iter().filter(|r| r.0 != UID).collect()
}

fn ok_done(r: Reply) -> (bool, Vec<String>) {
    match r {
        Reply::Done { already, soft_skipped } => (already, soft_skipped),
        other => panic!("expected Done, got {other:?}"),
    }
}

fn err_kind(r: Reply) -> ErrorKind {
    match r {
        Reply::Error { kind, .. } => kind,
        other => panic!("expected Error, got {other:?}"),
    }
}

fn capture(e: &Env, tid: &Tid, tok: u64) -> Capture {
    match e.h.handle(&req(tid, tok, Op::Capture { uid: uid(), map: m("chernarus") })) {
        Reply::Captured { capture } => capture,
        other => panic!("capture: {other:?}"),
    }
}

#[test]
fn full_transfer_without_touching_other_players() {
    let e = env("flow-ok");
    let (oc, ol) = (others(&e.cher.join("storage_1")), others(&e.livo.join("storage_1")));
    let tid = Tid::from_bytes([7; 16]);
    ok_done(e.h.handle(&req(&tid, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    let cap = capture(&e, &tid, 1);
    assert_eq!(cap.row.data, b"PERSO-COMPLET");
    assert_eq!(cap.files.len(), 1);
    ok_done(e.h.handle(&req(&tid, 1, Op::Inject { uid: uid(), map: m("livonia"), capture: cap.clone(), arrival: Some(arrival()) })));
    // Replay of the injection after a crash: idempotent.
    assert!(ok_done(e.h.handle(&req(&tid, 1, Op::Inject { uid: uid(), map: m("livonia"), capture: cap.clone(), arrival: Some(arrival()) }))).0);
    ok_done(e.h.handle(&req(&tid, 1, Op::DeleteSource { uid: uid(), map: m("chernarus"), capture: cap.clone() })));
    assert!(ok_done(e.h.handle(&req(&tid, 1, Op::DeleteSource { uid: uid(), map: m("chernarus"), capture: cap.clone() }))).0);

    match e.h.handle(&Request { v: PROTOCOL_VERSION, id: 2, tid: None, token: None, op: Op::Inspect { uid: uid(), source: m("chernarus"), target: m("livonia") } }) {
        Reply::Inspect { source, target, arrival_present } => {
            assert!(source.is_none());
            assert_eq!(target.map(|d| d.len), Some(13));
            assert!(arrival_present);
        }
        other => panic!("{other:?}"),
    }
    assert!(e.livo.join(format!("terje_storage/profiles/{UID}.dat")).exists());
    assert!(!e.cher.join(format!("terje_storage/profiles/{UID}.dat")).exists());
    assert_eq!(others(&e.cher.join("storage_1")), oc);
    assert_eq!(others(&e.livo.join("storage_1")), ol);
    ok_done(e.h.handle(&req(&tid, 1, Op::Unlock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    // Unlocking also removes the remaining arrival order: no re-teleport later.
    assert!(!e.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json")).exists());
    assert!(!e.livo.join(format!("profile/dzbs/state/locks/{UID}.json")).exists());
}

#[test]
fn source_modified_after_capture_never_deleted() {
    let e = env("flow-diverge");
    let tid = Tid::from_bytes([7; 16]);
    ok_done(e.h.handle(&req(&tid, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    let cap = capture(&e, &tid, 1);
    Connection::open(e.cher.join("storage_1/players.db"))
        .unwrap()
        .execute("UPDATE Players SET Data = x'00' WHERE UID = ?1", [UID])
        .unwrap();
    let r = e.h.handle(&req(&tid, 1, Op::DeleteSource { uid: uid(), map: m("chernarus"), capture: cap }));
    assert_eq!(err_kind(r), ErrorKind::Conflict);
    assert_eq!(all_rows(&e.cher.join("storage_1")).len(), 3);
}

#[test]
fn stale_token_blocks_any_mutation() {
    let e = env("flow-fence");
    let (vieux, neuf) = (Tid::from_bytes([1; 16]), Tid::from_bytes([2; 16]));
    ok_done(e.h.handle(&req(&vieux, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    let cap = capture(&e, &vieux, 1);
    ok_done(e.h.handle(&req(&neuf, 2, Op::Lock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    let r = e.h.handle(&req(&vieux, 1, Op::Inject { uid: uid(), map: m("livonia"), capture: cap.clone(), arrival: Some(arrival()) }));
    assert_eq!(err_kind(r), ErrorKind::StaleToken);
    let r = e.h.handle(&req(&vieux, 1, Op::DeleteSource { uid: uid(), map: m("chernarus"), capture: cap }));
    assert_eq!(err_kind(r), ErrorKind::StaleToken);
    assert_eq!(all_rows(&e.livo.join("storage_1")).len(), 3);
    assert_eq!(all_rows(&e.cher.join("storage_1")).len(), 3);
    let r = e.h.handle(&req(&vieux, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus")] }));
    assert_eq!(err_kind(r), ErrorKind::StaleToken);
}

#[test]
fn rollback_closes_gate_and_cleans_target() {
    let e = env("flow-rollback");
    let tid = Tid::from_bytes([7; 16]);
    ok_done(e.h.handle(&req(&tid, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus"), m("livonia")] })));
    let cap = capture(&e, &tid, 1);
    let ol = all_rows(&e.livo.join("storage_1"));
    ok_done(e.h.handle(&req(&tid, 1, Op::Inject { uid: uid(), map: m("livonia"), capture: cap.clone(), arrival: Some(arrival()) })));
    ok_done(e.h.handle(&req(&tid, 1, Op::Rollback { uid: uid(), map: m("livonia"), capture: cap.clone() })));
    assert_eq!(all_rows(&e.livo.join("storage_1")), ol);
    assert!(!e.livo.join(format!("profile/dzbs/state/arrivals/{UID}.json")).exists());
    assert!(!e.livo.join(format!("terje_storage/profiles/{UID}.dat")).exists());
    // The source was never touched.
    assert_eq!(all_rows(&e.cher.join("storage_1")).len(), 3);
}

#[test]
fn unsaved_character_refused() {
    let e = env("flow-notready");
    Connection::open(e.cher.join("storage_1/players.db"))
        .unwrap()
        .execute("UPDATE Players SET Alive = 0, Data = x'' WHERE UID = ?1", [UID])
        .unwrap();
    let tid = Tid::from_bytes([7; 16]);
    ok_done(e.h.handle(&req(&tid, 1, Op::Lock { uid: uid(), maps: vec![m("chernarus")] })));
    let r = e.h.handle(&req(&tid, 1, Op::Capture { uid: uid(), map: m("chernarus") }));
    assert_eq!(err_kind(r), ErrorKind::NotReady);
}

#[test]
fn stdio_loop_invalid_line_closes_session() {
    let e = env("flow-stdio");
    let ok = serde_json::to_string(&Request { v: PROTOCOL_VERSION, id: 42, tid: None, token: None, op: Op::Poll }).unwrap();
    let input = format!("{ok}\n{{\"pirate\":1}}\n{ok}\n");
    let mut out = Vec::new();
    serve(&e.h, input.as_bytes(), &mut out).unwrap();
    let lines: Vec<Response> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2, "the 3rd request must not be processed");
    assert_eq!(lines[0].id, 42);
    assert!(matches!(lines[0].reply, Reply::Outbox { .. }));
    assert!(matches!(lines[1].reply, Reply::Error { kind: ErrorKind::Invalid, .. }));
}

#[test]
fn game_settings_from_the_pi_written_only_for_their_map() {
    let e = env("game-op");
    std::fs::create_dir_all(e.cher.join("mission/db")).unwrap();
    std::fs::write(e.cher.join("mission/db/globals.xml"), "<variables>\n    <var name=\"TimeLogin\" type=\"0\" value=\"15\"/>\n</variables>\n").unwrap();
    let json = "{\n  \"map_id\": \"chernarus\",\n  \"missile_enabled\": true\n}\n".to_string();
    let op = |write: bool, j: &str| Request { v: PROTOCOL_VERSION, id: 1, tid: None, token: None, op: Op::Game { map: m("chernarus"), server_json: j.into(), time_login: 7, write } };
    let target = e.cher.join("profile/dzbs/server.json");
    // Dry run: changes listed, nothing written.
    match e.h.handle(&op(false, &json)) {
        Reply::Game { actions } => assert_eq!(actions.len(), 2, "{actions:?}"),
        other => panic!("{other:?}"),
    }
    assert!(!target.exists());
    match e.h.handle(&op(true, &json)) {
        Reply::Game { actions } => assert_eq!(actions.len(), 2, "{actions:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_to_string(&target).unwrap(), json);
    assert!(std::fs::read_to_string(e.cher.join("mission/db/globals.xml")).unwrap().contains("value=\"7\""));
    // Again: up to date.
    assert!(matches!(e.h.handle(&op(true, &json)), Reply::Game { actions } if actions.is_empty()));
    // A server.json for another map, or not JSON: refused, nothing touched.
    assert_eq!(err_kind(e.h.handle(&op(true, "{\"map_id\":\"livonia\"}"))), ErrorKind::Invalid);
    assert_eq!(err_kind(e.h.handle(&op(true, "not json"))), ErrorKind::Invalid);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), json);
}
