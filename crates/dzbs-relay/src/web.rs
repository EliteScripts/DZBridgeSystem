//! `dzbs-relay web`: admin dashboard (cluster globe + `dzbs` commands).
//!
//! Security, by design:
//! - listens on a loopback address ONLY (refused otherwise): reached through an SSH
//!   tunnel (`ssh -L 8080:127.0.0.1:8080 root@pi`), no port open on the network;
//! - `Host` header restricted to localhost (against DNS rebinding);
//! - actions via POST with the `X-DZBS: 1` header and a local origin: a third-party page open
//!   in the admin's browser cannot trigger them (non-simple header → CORS preflight,
//!   which is never answered);
//! - command whitelist, validated arguments, run WITHOUT a shell (`dzbs-relay` itself),
//!   one at a time; `resolve` and `home --set/--forget` stay on the command line.
//! - server state: ONE SSH session kept open and polled every 15 s (no
//!   connection per request: the host's firewall limits connections).

use crate::link::NodeLink;
use dzbs_core::config::Config;
use dzbs_core::protocol::{Op, Reply, ServerAction};
use dzbs_core::MapId;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

const STATUS_EVERY: Duration = Duration::from_secs(15);
const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 4 * 1024;
/// Connections handled at the same time; beyond that, closed at once (no thread created).
const MAX_CONN: usize = 16;

static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Slot reserved among `MAX_CONN`, released when handling ends.
struct Slot;

impl Slot {
    fn take() -> Option<Slot> {
        use std::sync::atomic::Ordering::SeqCst;
        if ACTIVE.fetch_add(1, SeqCst) >= MAX_CONN {
            ACTIVE.fetch_sub(1, SeqCst);
            return None;
        }
        Some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct Asset {
    path: &'static str,
    mime: &'static str,
    body: &'static [u8],
}

const ASSETS: &[Asset] = &[
    Asset { path: "/", mime: "text/html; charset=utf-8", body: include_bytes!("../web/index.html") },
    Asset { path: "/app.js", mime: "text/javascript; charset=utf-8", body: include_bytes!("../web/app.js") },
    Asset { path: "/three.module.min.js", mime: "text/javascript; charset=utf-8", body: include_bytes!("../web/three.module.min.js") },
    Asset { path: "/world.json", mime: "application/json", body: include_bytes!("../web/world.json") },
    Asset { path: "/fonts/BebasNeue-Regular.ttf", mime: "font/ttf", body: include_bytes!("../web/fonts/BebasNeue-Regular.ttf") },
    Asset { path: "/fonts/BarlowCondensed-Regular.ttf", mime: "font/ttf", body: include_bytes!("../web/fonts/BarlowCondensed-Regular.ttf") },
    Asset { path: "/fonts/BarlowCondensed-SemiBold.ttf", mime: "font/ttf", body: include_bytes!("../web/fonts/BarlowCondensed-SemiBold.ttf") },
];

/// State of a server as seen by the last poll.
#[derive(Clone, Default)]
struct MapState {
    online: Option<bool>,
    detail: String,
    at: u64,
}

struct Shared {
    /// Reloaded after a transport change (`host … transport … --write`).
    config: RwLock<Arc<Config>>,
    config_path: PathBuf,
    state: Mutex<BTreeMap<MapId, MapState>>,
    /// One command at a time.
    busy: Mutex<()>,
}

impl Shared {
    fn cfg(&self) -> Arc<Config> {
        match self.config.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// Re-reads config.toml (after a write); on failure, the old config stays in place.
    fn reload(&self) {
        match Config::load(&self.config_path) {
            Ok(c) => {
                if let Ok(mut g) = self.config.write() {
                    *g = Arc::new(c);
                }
            }
            Err(e) => warn!(err = %e, "config not reloaded"),
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn run(config: Config, config_path: PathBuf, listen: SocketAddr, link: impl NodeLink + Send + 'static) -> anyhow::Result<()> {
    anyhow::ensure!(listen.ip().is_loopback(), "{listen}: listening outside loopback refused (127.0.0.1 / ::1); use an SSH tunnel");
    let listener = TcpListener::bind(listen).map_err(|e| anyhow::anyhow!("{listen}: {e}"))?;
    let shared = Arc::new(Shared { config: RwLock::new(Arc::new(config)), config_path, state: Mutex::new(BTreeMap::new()), busy: Mutex::new(()) });
    let s = shared.clone();
    std::thread::spawn(move || poll_status(&s, link));
    info!(%listen, "dashboard ready (tunnel: ssh -L {}:127.0.0.1:{} …)", listen.port(), listen.port());
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let Some(slot) = Slot::take() else {
                    drop(stream); // too many connections: closed without reply
                    continue;
                };
                let s = shared.clone();
                std::thread::spawn(move || {
                    let _slot = slot;
                    if let Err(e) = handle(&s, stream) {
                        warn!(err = %e, "dashboard request");
                    }
                });
            }
            Err(e) => warn!(err = %e, "connection refused"),
        }
    }
    Ok(())
}

fn poll_status(s: &Shared, mut link: impl NodeLink) {
    loop {
        let cfg = s.cfg();
        let maps: Vec<MapId> = cfg.maps.iter().filter(|(id, m)| m.server.is_some() && !cfg.is_ftp_map(id)).map(|(id, _)| id.clone()).collect();
        for map in maps {
            let st = match link.call(None, None, Op::Server { map: map.clone(), action: ServerAction::Status }) {
                Ok(Reply::Server { pids }) => MapState { online: Some(!pids.is_empty()), detail: if pids.is_empty() { "stopped".into() } else { "running".into() }, at: now() },
                Ok(other) => MapState { online: None, detail: format!("unexpected reply: {other:?}"), at: now() },
                Err(e) => MapState { online: None, detail: format!("unreachable: {e}"), at: now() },
            };
            if let Ok(mut g) = s.state.lock() {
                g.insert(map, st);
            }
        }
        std::thread::sleep(STATUS_EVERY);
    }
}

/// HTTP request reduced to what the dashboard needs.
#[derive(Debug, PartialEq)]
struct Req {
    method: String,
    path: String,
    host: String,
    origin: Option<String>,
    dzbs: bool,
    body: Vec<u8>,
}

fn read_req(r: &mut impl BufRead) -> Result<Req, (u16, &'static str)> {
    let mut head = Vec::new();
    let mut lines = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = r.by_ref().take((MAX_HEAD - head.len().min(MAX_HEAD)) as u64).read_until(b'\n', &mut line).map_err(|_| (400, "lecture"))?;
        if n == 0 || !line.ends_with(b"\n") {
            return Err((431, "header too long or incomplete"));
        }
        head.extend_from_slice(&line);
        let l = String::from_utf8(line).map_err(|_| (400, "header not UTF-8"))?;
        let l = l.trim_end_matches(['\r', '\n']).to_owned();
        if l.is_empty() {
            break;
        }
        lines.push(l);
    }
    let mut first = lines.first().ok_or((400, "empty request"))?.split(' ');
    let (method, path) = (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
    let mut req = Req { method, path, host: String::new(), origin: None, dzbs: false, body: Vec::new() };
    let mut len = 0usize;
    for l in lines.iter().skip(1) {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => req.host = v.to_owned(),
            "origin" => req.origin = Some(v.to_owned()),
            "x-dzbs" => req.dzbs = v == "1",
            "content-length" => len = v.parse().map_err(|_| (400, "Content-Length"))?,
            _ => {}
        }
    }
    if len > MAX_BODY {
        return Err((413, "corps trop long"));
    }
    req.body = vec![0; len];
    r.read_exact(&mut req.body).map_err(|_| (400, "corps incomplet"))?;
    Ok(req)
}

/// Local `Host` only (with or without port).
fn local_host(host: &str) -> bool {
    let h = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    matches!(h, "127.0.0.1" | "localhost" | "::1")
}

/// Action requested by the dashboard (strict deserialisation).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    cmd: String,
    #[serde(default)]
    map: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    write: bool,
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    address: Option<String>,
    /// `set`: `key=value` pairs of the settings panel.
    #[serde(default)]
    pairs: Vec<String>,
    #[serde(default)]
    undo: bool,
}

/// Whitelist: `dzbs-relay` arguments for an action, or refusal.
fn args_for(a: &Action, config: &Config) -> Result<Vec<String>, String> {
    let w = |mut v: Vec<String>| {
        if a.write {
            v.push("--write".into());
        }
        v
    };
    match a.cmd.as_str() {
        "list" => Ok(vec!["list".into()]),
        "events" => Ok(vec!["events".into()]),
        "audit" => Ok(vec!["audit".into()]),
        "backup" => Ok(vec!["backup".into()]),
        "mods" => Ok(w(vec!["mods".into(), "sync".into()])),
        "config" => Ok(w(vec!["config".into(), "sync".into()])),
        "game" => Ok(w(vec!["game".into(), "sync".into()])),
        "cluster" => match a.action.as_deref() {
            Some(x @ ("restart" | "update")) => Ok(w(vec!["cluster".into(), x.into()])),
            _ => Err("cluster: restart or update".into()),
        },
        "server" => {
            let map = MapId::new(a.map.as_deref().unwrap_or_default()).map_err(|e| format!("map: {e}"))?;
            if !config.maps.get(&map).is_some_and(|m| m.server.is_some()) {
                return Err(format!("map {map}: missing or without [server]"));
            }
            if config.is_ftp_map(&map) {
                return Err(format!("map {map}: FTP host, server cannot be driven"));
            }
            let action = a.action.as_deref().unwrap_or_default();
            if !matches!(action, "status" | "start" | "stop") {
                return Err("action: status, start or stop".into());
            }
            Ok(vec!["server".into(), map.to_string(), action.into()])
        }
        "host" => {
            let id = a.host.as_deref().unwrap_or_default();
            if !dzbs_core::config::valid_host_id(id) || !config.hosts.contains_key(id) {
                return Err(format!("unknown host {id:?}"));
            }
            if let Some(addr) = a.address.as_deref() {
                if a.transport.is_some() || !crate::hostedit::valid_address(addr) {
                    return Err("address: one setting at a time; letters, digits and . - _ @ : / [ ] only".into());
                }
                return Ok(w(vec!["host".into(), id.into(), "address".into(), addr.into()]));
            }
            let t = a.transport.as_deref().unwrap_or_default();
            if !matches!(t, "ssh" | "ftp") {
                return Err("transport: ssh or ftp".into());
            }
            Ok(w(vec!["host".into(), id.into(), "transport".into(), t.into()]))
        }
        "set" => {
            if a.undo {
                return if a.pairs.is_empty() { Ok(w(vec!["set".into(), "--undo".into()])) } else { Err("--undo takes no key=value".into()) };
            }
            if a.pairs.is_empty() || a.pairs.len() > 64 {
                return Err("set: 1 to 64 key=value".into());
            }
            for p in &a.pairs {
                crate::cfgedit::check_pair(p)?;
            }
            let mut v = vec!["set".to_owned()];
            v.extend(a.pairs.iter().cloned());
            Ok(w(v))
        }
        "home" => {
            let uid = dzbs_core::Uid::new(a.uid.as_deref().unwrap_or_default()).map_err(|e| format!("uid: {e}"))?;
            Ok(vec!["home".into(), uid.to_string()])
        }
        other => Err(format!("command not allowed: {other}")),
    }
}

fn respond(stream: &mut TcpStream, code: u16, mime: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn json(stream: &mut TcpStream, code: u16, v: &serde_json::Value) -> std::io::Result<()> {
    respond(stream, code, "application/json", v.to_string().as_bytes())
}

fn handle(s: &Shared, mut stream: TcpStream) -> anyhow::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let req = match read_req(&mut reader) {
        Ok(r) => r,
        Err((code, why)) => return Ok(json(&mut stream, code, &serde_json::json!({ "error": why }))?),
    };
    if !local_host(&req.host) {
        return Ok(json(&mut stream, 403, &serde_json::json!({ "error": "non-local host" }))?);
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => Ok(json(&mut stream, 200, &state_json(s))?),
        ("GET", p) => match ASSETS.iter().find(|a| a.path == p) {
            Some(a) => Ok(respond(&mut stream, 200, a.mime, a.body)?),
            None => Ok(json(&mut stream, 404, &serde_json::json!({ "error": "introuvable" }))?),
        },
        ("POST", "/api/run") => {
            let origin_ok = req.origin.as_deref().map_or(true, |o| o.strip_prefix("http://").is_some_and(|h| h == req.host));
            if !req.dzbs || !origin_ok {
                return Ok(json(&mut stream, 403, &serde_json::json!({ "error": "request not from the dashboard" }))?);
            }
            let action: Action = match serde_json::from_slice(&req.body) {
                Ok(a) => a,
                Err(e) => return Ok(json(&mut stream, 400, &serde_json::json!({ "error": format!("action: {e}") }))?),
            };
            let args = match args_for(&action, &s.cfg()) {
                Ok(a) => a,
                Err(e) => return Ok(json(&mut stream, 400, &serde_json::json!({ "error": e }))?),
            };
            let Ok(_guard) = s.busy.try_lock() else {
                return Ok(json(&mut stream, 409, &serde_json::json!({ "error": "a command is already running" }))?);
            };
            info!(?args, "dashboard: command");
            let exe = std::env::current_exe()?;
            let out = Command::new(exe).arg("--config").arg(&s.config_path).args(&args).env("NO_COLOR", "1").output()?;
            if matches!(args.first().map(String::as_str), Some("host" | "set")) && action.write && out.status.success() {
                s.reload();
            }
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            Ok(json(&mut stream, 200, &serde_json::json!({ "ok": out.status.success(), "cmd": format!("dzbs {}", args.join(" ")), "out": text }))?)
        }
        _ => Ok(json(&mut stream, 405, &serde_json::json!({ "error": "method not allowed" }))?),
    }
}

/// Address shown in the dashboard: `user@host` (last element of `node_command`) or the `ftp_url`. Never a secret
/// (credentials are refused in `ftp_url`; the SSH key is a path elsewhere in the command).
fn host_address(h: &dzbs_core::config::HostConfig) -> String {
    match h.transport {
        dzbs_core::config::Transport::Ftp => h.ftp_url.clone().unwrap_or_default(),
        dzbs_core::config::Transport::Ssh => h.node_command.last().cloned().unwrap_or_default(),
    }
}

fn state_json(s: &Shared) -> serde_json::Value {
    let st = s.state.lock().map(|g| g.clone()).unwrap_or_default();
    let cfg = s.cfg();
    let hosts: Vec<serde_json::Value> = cfg
        .hosts
        .iter()
        .map(|(id, h)| serde_json::json!({ "id": id, "transport": h.transport.as_str(), "address": host_address(h), "os": h.os.map(|o| if o == dzbs_core::config::HostOs::Windows { "windows" } else { "linux" }) }))
        .collect();
    let maps: Vec<serde_json::Value> = cfg
        .maps
        .iter()
        .map(|(id, m)| {
            let x = st.get(id).cloned().unwrap_or_default();
            serde_json::json!({
                "id": id.as_str(), "name": m.name.clone().unwrap_or_else(|| id.to_string()), "world": m.world(),
                "hub": m.hub, "geo": m.geo, "managed": m.server.is_some() && !cfg.is_ftp_map(id),
                "host": cfg.host_of(id), "transport": cfg.transport_of(&cfg.host_of(id)).as_str(),
                "online": x.online, "detail": x.detail, "checked": x.at,
            })
        })
        .collect();
    let mut links: Vec<(String, String)> = cfg.gates.iter().map(|g| {
        let (a, b) = (g.map.to_string(), g.links_to.to_string());
        if a < b { (a, b) } else { (b, a) }
    }).collect();
    links.sort();
    links.dedup();
    let has_prev = crate::hostedit::prev_path(&s.config_path).is_ok_and(|p| p.is_file());
    serde_json::json!({ "cluster": cfg.cluster.hostname, "hosts": hosts, "maps": maps, "links": links, "now": now(),
                        "settings": crate::cfgedit::values(&cfg), "has_prev": has_prev })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Result<Req, (u16, &'static str)> {
        read_req(&mut BufReader::new(raw.as_bytes()))
    }

    #[test]
    fn request_read_and_limits() {
        let r = parse("POST /api/run HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nX-DZBS: 1\r\nContent-Length: 14\r\n\r\n{\"cmd\":\"list\"}").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), r.dzbs, r.body.len()), ("POST", "/api/run", true, 14));
        assert_eq!(parse(&format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD))).unwrap_err().0, 431);
        assert_eq!(parse("POST / HTTP/1.1\r\nContent-Length: 999999\r\n\r\n").unwrap_err().0, 413);
    }

    #[test]
    fn simultaneous_connections_bounded() {
        let slots: Vec<Slot> = (0..MAX_CONN).map_while(|_| Slot::take()).collect();
        assert_eq!(slots.len(), MAX_CONN);
        assert!(Slot::take().is_none(), "beyond the limit: refused");
        drop(slots);
        assert!(Slot::take().is_some(), "places rendues");
    }

    #[test]
    fn only_a_local_host_is_served() {
        for h in ["127.0.0.1:8080", "localhost", "[::1]:8080", "localhost:1"] {
            assert!(local_host(h), "{h}");
        }
        for h in ["192.0.2.10:8080", "evil.example", "127.0.0.1.evil.example", "", "[::2]"] {
            assert!(!local_host(h), "{h}");
        }
    }

    fn action(json: &str) -> Action {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn command_whitelist() {
        let c = Config::parse(include_str!("../../../config.example.toml")).unwrap();
        assert_eq!(args_for(&action(r#"{"cmd":"config","write":true}"#), &c).unwrap(), ["config", "sync", "--write"]);
        assert_eq!(args_for(&action(r#"{"cmd":"audit","write":true}"#), &c).unwrap(), ["audit"], "read-only: --write ignored");
        assert_eq!(args_for(&action(r#"{"cmd":"events"}"#), &c).unwrap(), ["events"]);
        assert_eq!(args_for(&action(r#"{"cmd":"server","map":"chernarus","action":"status"}"#), &c).unwrap(), ["server", "chernarus", "status"]);
        for bad in [
            r#"{"cmd":"resolve"}"#,
            r#"{"cmd":"run"}"#,
            r#"{"cmd":"server","map":"chernarus","action":"rm -rf"}"#,
            r#"{"cmd":"server","map":"../x","action":"status"}"#,
            r#"{"cmd":"server","map":"inconnue","action":"status"}"#,
            r#"{"cmd":"home","uid":"a b"}"#,
        ] {
            assert!(args_for(&action(bad), &c).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Action>(r#"{"cmd":"list","set":"x"}"#).is_err(), "unknown field refused");
    }

    #[test]
    fn set_command_whitelisted() {
        let c = Config::parse(include_str!("../../../config.example.toml")).unwrap();
        assert_eq!(args_for(&action(r#"{"cmd":"set","pairs":["missile.enabled=true"],"write":true}"#), &c).unwrap(), ["set", "missile.enabled=true", "--write"]);
        assert_eq!(args_for(&action(r#"{"cmd":"set","undo":true}"#), &c).unwrap(), ["set", "--undo"]);
        for bad in [r#"{"cmd":"set","pairs":["relay.journal_path=/x"]}"#, r#"{"cmd":"set","pairs":["game.cooldown_secs=1\nx"]}"#, r#"{"cmd":"set","pairs":[]}"#, r#"{"cmd":"set","undo":true,"pairs":["missile.enabled=true"]}"#] {
            assert!(args_for(&action(bad), &c).is_err(), "{bad}");
        }
    }

    #[test]
    fn host_command_whitelisted() {
        let c = Config::parse(
            "gates = []\n[maps.m]\nhub = true\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/s\"\nprofile_dir = \"/x/p\"\nhost = \"pca\"\n[hosts.pca]\nnode_command = [\"ssh\", \"a\"]\n",
        )
        .unwrap();
        assert_eq!(args_for(&action(r#"{"cmd":"host","host":"pca","transport":"ftp"}"#), &c).unwrap(), ["host", "pca", "transport", "ftp"]);
        assert_eq!(args_for(&action(r#"{"cmd":"host","host":"pca","transport":"ssh","write":true}"#), &c).unwrap(), ["host", "pca", "transport", "ssh", "--write"]);
        assert_eq!(args_for(&action(r#"{"cmd":"host","host":"pca","address":"me@pc.example.net","write":true}"#), &c).unwrap(), ["host", "pca", "address", "me@pc.example.net", "--write"]);
        for bad in [
            r#"{"cmd":"host","host":"pca","address":"-oProxyCommand=x"}"#,
            r#"{"cmd":"host","host":"pca","address":"a b@c"}"#,
            r#"{"cmd":"host","host":"pca","address":"a@b","transport":"ftp"}"#,
            r#"{"cmd":"host","host":"pca","transport":"sftp"}"#,
            r#"{"cmd":"host","host":"pca","transport":"ftp --config /etc/passwd"}"#,
            r#"{"cmd":"host","host":"pca;rm","transport":"ftp"}"#,
            r#"{"cmd":"host","host":"../pca","transport":"ftp"}"#,
            r#"{"cmd":"host","host":"inconnu","transport":"ftp"}"#,
            r#"{"cmd":"host","transport":"ftp"}"#,
            r#"{"cmd":"host","host":"pca"}"#,
        ] {
            assert!(args_for(&action(bad), &c).is_err(), "{bad}");
        }
    }
}
