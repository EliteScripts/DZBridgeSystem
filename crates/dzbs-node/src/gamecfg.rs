//! Generates `<profile_dir>/dzbs/server.json`, the config read by the mod, from the TOML.
//! A single source of truth: gates, departures, zones and travel times
//! are derived from the relay's config, never entered twice.

use crate::fsops::{self, FsError, RelPath};
use dzbs_core::config::{Config, MapConfig, Protection};
use dzbs_core::MapId;
use serde::Serialize;

pub const REL: &str = "dzbs/server.json";

#[derive(Debug, thiserror::Error)]
pub enum GameCfgError {
    #[error("gate {0}: {1}")]
    Gate(String, String),
    #[error("map {0}: `address` and `port` required (address given to players)")]
    SelfAddress(String),
    #[error("json: {0}")]
    Json(String),
    #[error(transparent)]
    Fs(#[from] FsError),
}

/// Format expected by `DZBS_ServerConf` (mod): frozen field names.
#[derive(Debug, Serialize, PartialEq)]
pub struct ServerJson {
    pub map_id: String,
    pub self_ip: String,
    pub self_port: u16,
    pub combat_window_ms: u32,
    pub cooldown_ms: u32,
    pub lock_notice_ms: u32,
    pub action_radius: f32,
    pub retry_ms: u32,
    pub retry_max: u32,
    pub refuse_timeout_ms: u32,
    /// Cluster hub: destination of an unknown player when the relay no longer answers.
    /// Empty / 0 if the config has no hub (the mod then accepts as before).
    pub hub_id: String,
    pub hub_name: String,
    pub hub_ip: String,
    pub hub_port: u16,
    /// Max age (s) of the relay heartbeat for the mod.
    pub relay_alive_secs: u32,
    /// Inter-map missile: launch site placed and action offered only if enabled.
    pub missile_enabled: bool,
    pub missile_countdown_ms: u32,
    pub missile_reload_ms: u32,
    /// This map's launch site (0 or 1 entry; array for the mod's JSON loader).
    pub missile_sites: Vec<MissileSiteJson>,
    /// DayZ terrain of each cluster map (image and name on the client, redirections included).
    pub worlds: Vec<WorldJson>,
    pub gates: Vec<GateJson>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct MissileSiteJson {
    pub name: String,
    pub pos: [f32; 3],
    pub heading: f32,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct WorldJson {
    pub map_id: String,
    pub world: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct GateJson {
    pub id: String,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub departure_ms: u32,
    pub zone_radius: f32,
    pub protection: Protection,
    pub walls: String,
    /// Occupancy smoke of the opposite gate, and its offset from the bed.
    pub smoke: bool,
    pub smoke_offset: [f32; 3],
    /// Decor around the bed: truck wreck [x, y, z, heading].
    pub wreck_offset: [f32; 4],
    pub dest_name: String,
    pub dest_world: String,
    pub ip: String,
    pub port: u16,
    pub travel_ms: u32,
}

/// Default decor (bed frame); same fallback values in the mod (DZBS_Server.c).
pub const WRECK_OFFSET: [f32; 4] = [-4.5, 0.0, 0.0, 0.0];

fn ms(secs: u32) -> u32 {
    secs.saturating_mul(1000)
}

/// Builds the mod config for map `id`.
pub fn build(config: &Config, id: &MapId) -> Result<ServerJson, GameCfgError> {
    let g = &config.game;
    let mut gates = Vec::new();
    for gate in config.gates.iter().filter(|x| &x.map == id) {
        let err = |m: &str| GameCfgError::Gate(gate.id.to_string(), m.to_owned());
        let [x, y, z, yaw] = gate.bed.ok_or_else(|| err("`bed` missing (bed position)"))?;
        let dest = config.maps.get(&gate.links_to).ok_or_else(|| err("map de destination inconnue"))?;
        let ip = dest.address.clone().ok_or_else(|| err("`address` missing on the destination map"))?;
        let port = dest.port.ok_or_else(|| err("`port` missing on the destination map"))?;
        gates.push(GateJson {
            id: gate.id.to_string(),
            pos: [x, y, z],
            yaw,
            departure_ms: ms(gate.departure_secs),
            zone_radius: gate.zone_radius_m,
            protection: gate.protection,
            walls: gate.walls.clone().unwrap_or_default(),
            smoke: gate.smoke,
            smoke_offset: gate.smoke_offset.unwrap_or([2.0, 0.0, 0.0]),
            wreck_offset: gate.wreck_offset.unwrap_or(WRECK_OFFSET),
            dest_name: dest.name.clone().unwrap_or_else(|| gate.links_to.to_string()),
            dest_world: dest.world(),
            ip,
            port,
            travel_ms: ms(config.client_wait_secs(&gate.map, &gate.links_to)),
        });
    }
    let me = config.maps.get(id).ok_or_else(|| GameCfgError::SelfAddress(id.to_string()))?;
    let (Some(self_ip), Some(self_port)) = (me.address.clone(), me.port) else {
        return Err(GameCfgError::SelfAddress(id.to_string()));
    };
    let hub = config.maps.iter().find(|(_, m)| m.hub);
    let (hub_id, hub_name, hub_ip, hub_port) = match hub {
        Some((k, m)) => (k.to_string(), m.name.clone().unwrap_or_else(|| k.to_string()), m.address.clone().unwrap_or_default(), m.port.unwrap_or(0)),
        None => Default::default(),
    };
    Ok(ServerJson {
        hub_id,
        hub_name,
        hub_ip,
        hub_port,
        relay_alive_secs: g.relay_alive_secs,
        map_id: id.to_string(),
        self_ip,
        self_port,
        combat_window_ms: ms(g.combat_window_secs),
        cooldown_ms: ms(g.cooldown_secs),
        lock_notice_ms: ms(g.lock_notice_secs),
        action_radius: g.action_radius_m,
        retry_ms: ms(g.retry_secs),
        retry_max: g.retry_max,
        refuse_timeout_ms: ms(g.refuse_timeout_secs),
        missile_enabled: config.missile.enabled,
        missile_countdown_ms: ms(config.missile.countdown_secs),
        missile_reload_ms: ms(config.missile.reload_secs),
        missile_sites: config
            .missile
            .sites
            .iter()
            .filter(|st| &st.map == id)
            .map(|st| MissileSiteJson { name: st.name.clone(), pos: st.position, heading: st.heading })
            .collect(),
        worlds: config.maps.iter().map(|(k, m)| WorldJson { map_id: k.to_string(), world: m.world() }).collect(),
        gates,
    })
}

/// Writes server.json if it differs. Returns true if a write is (or would be) needed.
pub fn apply(config: &Config, id: &MapId, map: &MapConfig, write: bool) -> Result<bool, GameCfgError> {
    write_json(map, &render(config, id)?, write)
}

/// server.json as written (pretty JSON + final newline).
pub fn render(config: &Config, id: &MapId) -> Result<Vec<u8>, GameCfgError> {
    let mut data = serde_json::to_vec_pretty(&build(config, id)?).map_err(|e| GameCfgError::Json(e.to_string()))?;
    data.push(b'\n');
    Ok(data)
}

/// Writes `data` as the map's dzbs/server.json if it differs. Returns true if a write is (or would be) needed.
pub fn write_json(map: &MapConfig, data: &[u8], write: bool) -> Result<bool, GameCfgError> {
    let rel = RelPath::new(REL)?;
    if fsops::read_opt(&map.profile_dir, &rel)?.as_deref() == Some(data) {
        return Ok(false);
    }
    if write {
        std::fs::create_dir_all(map.profile_dir.join("dzbs")).map_err(|e| FsError::Io(map.profile_dir.display().to_string(), e))?;
        fsops::write_replace(&map.profile_dir, &rel, data)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    const CFG: &str = r#"
[travel]
base_secs = 5
secs_per_1000km = 4.0
max_secs = 60

[maps.chernarus]
hub = true
mission_dir = "/m/c/dayzOffline.ChernarusPlus"
storage_dir = "/m/c/s"
profile_dir = 'PROFILE' # TOML literal string: Windows "\\" are not escapes there
name = "Chernarus"
address = "10.0.0.1"
port = 2302
geo = [48.8566, 2.3522]

[maps.livonia]
mission_dir = "/m/l/dayzOffline.enoch"
storage_dir = "/m/l/s"
profile_dir = "/p/l"
name = "Livonia"
address = "10.0.0.2"
port = 2402
geo = [55.7558, 37.6173]

[[gates]]
id = "c_to_l"
map = "chernarus"
links_to = "livonia"
position = [1.0, 0.0, 3.0]
bed = [10.0, 20.0, 30.0, 159.0]
departure_secs = 8
zone_radius_m = 10.0
protection = "safezone"

[[gates]]
id = "l_to_c"
map = "livonia"
links_to = "chernarus"
position = [4.0, 0.0, 6.0]
"#;
    #[test]
    fn generates_the_mod_config() {
        let d = tmpdir("gamecfg");
        let c = Config::parse(&CFG.replace("PROFILE", &d.display().to_string())).unwrap();
        let ch = MapId::new("chernarus").unwrap();
        let j = build(&c, &ch).unwrap();
        assert_eq!(j.gates.len(), 1);
        assert_eq!((j.self_ip.as_str(), j.self_port), ("10.0.0.1", 2302));
        let g = &j.gates[0];
        assert_eq!((g.pos, g.yaw, g.port, g.ip.as_str(), g.dest_name.as_str()), ([10.0, 20.0, 30.0], 159.0, 2402, "10.0.0.2", "Livonia"));
        assert_eq!((g.departure_ms, g.protection, g.travel_ms), (8000, Protection::Safezone, 0));
        assert_eq!(g.dest_world, "enoch");
        // Smoke: active by default, default offset; overridable per gate.
        assert_eq!((g.smoke, g.smoke_offset), (true, [2.0, 0.0, 0.0]));
        assert_eq!(g.wreck_offset, WRECK_OFFSET);
        let c2 = Config::parse(&CFG.replace("PROFILE", &d.display().to_string()).replacen("[[gates]]", "[[gates]]\nsmoke = false\nsmoke_offset = [1.0, 0.5, -3.0]", 1)).unwrap();
        let g2 = &build(&c2, &ch).unwrap().gates[0];
        assert_eq!((g2.smoke, g2.smoke_offset), (false, [1.0, 0.5, -3.0]));
        let worlds: Vec<(&str, &str)> = j.worlds.iter().map(|w| (w.map_id.as_str(), w.world.as_str())).collect();
        assert_eq!(worlds, vec![("chernarus", "chernarusplus"), ("livonia", "enoch")]);
        assert_eq!((j.hub_id.as_str(), j.hub_name.as_str(), j.hub_ip.as_str(), j.hub_port, j.relay_alive_secs), ("chernarus", "Chernarus", "10.0.0.1", 2302, 60));
        // 15 s trip: Livonia's login timer.
        assert_eq!(c.login_secs(&MapId::new("livonia").unwrap()), 15);
        let txt = serde_json::to_string(&j).unwrap();
        assert!(txt.contains(r#""departure_ms":8000"#) && txt.contains(r#""protection":"safezone""#), "{txt}");
        // Idempotent write.
        let m = &c.maps[&ch];
        assert!(apply(&c, &ch, m, true).unwrap());
        assert!(!apply(&c, &ch, m, true).unwrap());
        // Gate without a sign: refused with a clear message.
        assert!(matches!(build(&c, &MapId::new("livonia").unwrap()), Err(GameCfgError::Gate(_, _))));
    }

    #[test]
    fn without_hub_hub_fields_are_empty() {
        // Config built without going through validation (which requires a hub): empty hub, port 0.
        let d = tmpdir("gamecfg_nohub");
        let mut c = Config::parse(&CFG.replace("PROFILE", &d.display().to_string())).unwrap();
        for m in c.maps.values_mut() {
            m.hub = false;
        }
        let j = build(&c, &MapId::new("chernarus").unwrap());
        // Chernarus has one less sign-less gate: we only test the hub fields.
        let j = j.unwrap();
        assert_eq!((j.hub_id.as_str(), j.hub_ip.as_str(), j.hub_port), ("", "", 0));
    }
}
