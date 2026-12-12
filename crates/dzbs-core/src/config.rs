//! TOML configuration shared by relay/node. No hard-coded value: maps, paths and gates
//! come from here, and the star topology is checked at load time.

use crate::ids::{GateId, MapId};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading the config: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML config: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("config inconsistent: {0}")]
    Invalid(String),
}

/// `[missile]`: launch site in game, countdown and reload. Off unless `enabled = true`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MissileConfig {
    pub enabled: bool,
    /// Smoke at the foot of the missile before lift-off.
    pub countdown_secs: u32,
    /// A new missile stands on the site after this delay.
    pub reload_secs: u32,
    /// Launch sites, at most one per map, far from the gates (`MISSILE_MIN_GATE_M`).
    pub sites: Vec<MissileSite>,
}

impl Default for MissileConfig {
    fn default() -> Self {
        MissileConfig { enabled: false, countdown_secs: 20, reload_secs: 300, sites: Vec::new() }
    }
}

/// Minimum horizontal distance between a launch site and any gate (bed or arrival point) of its map.
pub const MISSILE_MIN_GATE_M: f32 = 500.0;

/// `[[missile.sites]]`: where a map's missile stands, and what the place is (shown in game).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissileSite {
    pub map: MapId,
    /// Name of the place, e.g. "Pavlovo missile base".
    pub name: String,
    /// Foot of the missile [x, altitude, z] (DayZ `vector` order).
    pub position: [f32; 3],
    /// Heading in degrees: the launch control building stands behind the missile.
    #[serde(default)]
    pub heading: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub relay: Option<RelayConfig>,
    /// In-game mod settings (common to all maps).
    #[serde(default)]
    pub game: GameConfig,
    /// Travel duration according to the real distance between maps.
    #[serde(default)]
    pub travel: TravelConfig,
    /// Inter-map missile (optional, off by default).
    #[serde(default)]
    pub missile: MissileConfig,
    /// Settings common to all of the cluster's servers.
    #[serde(default)]
    pub cluster: ClusterConfig,
    /// Cluster admins (SteamID64), kept on the Pi. No in-game command.
    #[serde(default)]
    pub admins: AdminsConfig,
    /// Client mod: addresses offered in the "WORLDS" menu.
    #[serde(default)]
    pub client: ClientConfig,
    /// Cluster mods kept on the Pi, deployed to each server (`dzbs-relay mods sync`).
    pub mods: Option<ModsConfig>,
    /// Server configuration kept on the Pi (`dzbs-relay config sync`): serverDZ.cfg,
    /// ban/whitelist, mission XML. Never `storage_*` (players.db belongs to the game).
    pub admin: Option<AdminConfig>,
    /// Machines hosting the servers (one per PC or VPS with SSH and dzbs-node).
    /// Absent: a single host, `[relay] node_command`.
    #[serde(default)]
    pub hosts: BTreeMap<String, HostConfig>,
    /// Mod files specific to a player, transferred with them (in addition to the built-in Terje
    /// and Inedia). See `PlayerFile`.
    #[serde(default)]
    pub player_files: Vec<PlayerFile>,
    pub maps: BTreeMap<MapId, MapConfig>,
    pub gates: Vec<Gate>,
}

/// Root of a player file: `profile` = the map's `profile_dir`, `storage` = `storage_dir`,
/// `terje` = `terje_dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayerFileRoot {
    Profile,
    Storage,
    Terje,
}

fn yes() -> bool {
    true
}

/// `[[player_files]]` entry: path template of a file specific to ONE player.
/// `path`: segments separated by `/` (1 to 4), the LAST containing exactly once `{uid}` or
/// `{uid_trim}` (uid without trailing `=`); a preceding segment may be `*` (a single folder
/// level). Never `..`, never an absolute path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerFile {
    pub root: PlayerFileRoot,
    pub path: String,
    /// `true` (default): a different file already on the target blocks the transfer.
    /// `false`: non-blocking conflict (the target's file is never overwritten).
    #[serde(default = "yes")]
    pub required: bool,
    /// `true`: index file, non-blocking conflict (equivalent to `required = false`).
    #[serde(default)]
    pub soft: bool,
}

impl PlayerFile {
    /// Non-blocking conflict?
    pub fn is_soft(&self) -> bool {
        self.soft || !self.required
    }

    /// Validates the path template.
    pub fn check(&self) -> Result<(), String> {
        let segs: Vec<&str> = self.path.split('/').collect();
        if !(1..=4).contains(&segs.len()) {
            return Err(format!("{:?}: 1 to 4 segments separated by /", self.path));
        }
        let last = segs.len() - 1;
        for (i, s) in segs.iter().enumerate() {
            let ok_chars = |t: &str| !t.is_empty() && t.len() <= 100 && !t.starts_with('.') && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'=' | b'-'));
            if i == last {
                if s.matches("{uid}").count() + s.matches("{uid_trim}").count() != 1 {
                    return Err(format!("{:?}: the last segment must contain exactly one {{uid}} or {{uid_trim}}", self.path));
                }
                if !ok_chars(&s.replace("{uid_trim}", "X").replace("{uid}", "X")) {
                    return Err(format!("{:?}: invalid last segment ([A-Za-z0-9._=-] around the marker, no leading dot)", self.path));
                }
            } else if *s != "*" && !ok_chars(s) {
                return Err(format!("{:?}: invalid segment {s:?} ([A-Za-z0-9._=-] or *, no leading dot)", self.path));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GameConfig {
    /// Travel refused if the player took damage more recently than this delay.
    pub combat_window_secs: u32,
    /// Minimum delay between two travel requests from the same player.
    pub cooldown_secs: u32,
    /// Beyond this, the player is told the relay is slow.
    pub lock_notice_secs: u32,
    /// Max distance to the sign to offer the "Travel" action.
    pub action_radius_m: f32,
    /// Delay between two client connection attempts (client mod).
    pub retry_secs: u32,
    /// Max number of client attempts.
    pub retry_max: u32,
    /// Player refused at connection (other map, conflict): disconnected after this delay at the latest.
    pub refuse_timeout_secs: u32,
    /// Relay heartbeat (`relay_alive.json`) considered recent by the mod up to this age.
    /// Beyond it, an unknown player is only accepted on the hub (otherwise redirected to it).
    pub relay_alive_secs: u32,
}

impl Default for GameConfig {
    fn default() -> Self {
        GameConfig { combat_window_secs: 30, cooldown_secs: 60, lock_notice_secs: 15, action_radius_m: 3.0, retry_secs: 3, retry_max: 60, refuse_timeout_secs: 5, relay_alive_secs: 60 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TravelConfig {
    /// Fixed time of any trip.
    pub base_secs: u32,
    /// Time added per 1000 km between the `geo` positions of the two maps.
    pub secs_per_1000km: f64,
    /// Ceiling.
    pub max_secs: u32,
    /// Floor of the login timer (`TimeLogin` of `db/globals.xml`) written by
    /// `dzbs-node generate`. This timer runs while the relay injects the profile:
    /// too short, and the player arrives before the injection and has to retry.
    pub login_min_secs: u32,
}

/// Admins: SteamID64 (17 digits). The list only exists on the Pi; the relay checks
/// every command received from a server.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminsConfig {
    #[serde(default)]
    pub steam_ids: Vec<String>,
}

impl AdminsConfig {
    pub fn is_admin(&self, steam_id: &str) -> bool {
        valid_steam_id(steam_id) && self.steam_ids.iter().any(|s| s == steam_id)
    }
}

/// SteamID64 of an individual account: 17 digits, prefix 7656119.
pub fn valid_steam_id(s: &str) -> bool {
    s.len() == 17 && s.starts_with("7656119") && s.bytes().all(|b| b.is_ascii_digit())
}

/// Control of a map's DayZ server process by the node (start, stop, status).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerControl {
    /// Instance folder: the server's working directory, and the key used to recognise it.
    /// Absent: the map's folder (a standard DayZ installation).
    #[serde(default)]
    pub dir: PathBuf,
    /// Program then arguments, launched WITHOUT a shell; `command[0]` relative to `dir` or absolute.
    /// Absent: standard command (the map's port, `-mod=` from `[cluster] mod`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Server output, relative to `dir`.
    #[serde(default = "default_server_log")]
    pub log: String,
}

/// True when `program` (path, Linux or Windows separators) names the DayZ server executable.
pub fn is_dayz_server_exe(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    matches!(name.as_str(), "dayzserver" | "dayzserver_x64" | "dayzserver.exe" | "dayzserver_x64.exe")
}

fn default_server_log() -> String {
    "dzbs-server.log".into()
}

/// Settings common to all servers, written by `dzbs-node generate`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterConfig {
    /// Name shown in the server browser (`hostname` of serverDZ.cfg), identical
    /// everywhere: the player joins "the" server, the mod sends them to their map.
    pub hostname: Option<String>,
    /// Description shown in the mod's "WORLDS" menu (written by `mod/pack_mod.py`).
    pub description: Option<String>,
    /// Common root of local maps: each map is a standard DayZ installation in
    /// `{root}/<id>/` (DayZServer, mpmissions/, keys/…); only `profiles/` is added. Absent:
    /// each map gives its paths in full (`mission_dir`, `profile_dir`, …).
    pub root: Option<PathBuf>,
    /// Mod loaded by the default server command (`-mod=`).
    #[serde(rename = "mod")]
    pub mod_name: Option<String>,
}

/// Client mod, written into its config.cpp by `mod/pack_mod.py`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientConfig {
    /// Addresses (IP or host name, without port) offered to the player; they can add their own.
    #[serde(default)]
    pub ips: Vec<String>,
}

/// Implicit host when `[hosts]` is absent (cluster on a single machine).
pub const DEFAULT_HOST: &str = "local";

/// Link mode between the relay and a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    /// `dzbs-node` reached over SSH: travel, server, mods, administration.
    #[default]
    Ssh,
    /// Rented hosting (FTP only): sync of mods, keys and administration. No travel.
    Ftp,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Ssh => "ssh",
            Transport::Ftp => "ftp",
        }
    }
}

/// Host system (informative).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostOs {
    Linux,
    Windows,
}

/// A cluster machine: reached by the relay over SSH (`dzbs-node serve --host <id>` on the host)
/// or, for rented hosting, over FTP (mods, keys and administration only).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    /// `ssh` (default) or `ftp`.
    #[serde(default)]
    pub transport: Transport,
    /// Host system (informative).
    pub os: Option<HostOs>,
    /// Full SSH command to this machine's node (ignored with `ftp`, kept to switch back).
    #[serde(default)]
    pub node_command: Vec<String>,
    /// FTP: `ftps://host[:port]/` (implicit TLS), `ftpes://host[:port]/` (AUTH TLS) or `ftp://` with `ftp_insecure`.
    pub ftp_url: Option<String>,
    /// FTP: allows plain `ftp://` (the password would travel unencrypted).
    #[serde(default)]
    pub ftp_insecure: bool,
    /// FTP: netrc file (mode 0600) with the credentials. Never a password in this config.
    pub ftp_netrc: Option<PathBuf>,
    /// FTP: remote mods folder (default `/`).
    pub ftp_mods_dir: Option<String>,
    /// FTP: remote folder for `.bikey` keys (default `/keys`).
    pub ftp_keys_dir: Option<String>,
    /// FTP: remote folder receiving the administration of its maps.
    pub ftp_admin_dir: Option<String>,
    /// Mods copy on this machine (default: `[mods] host_dir`).
    pub mods_host_dir: Option<PathBuf>,
    /// Mods rsync destination for this machine (default: `[mods] rsync_dest`).
    pub mods_rsync_dest: Option<String>,
    /// Administration root on this machine (default: `[admin] host_dir`).
    pub admin_host_dir: Option<PathBuf>,
    /// Administration rsync destination (default: `[admin] rsync_dest`).
    pub admin_rsync_dest: Option<String>,
}

/// Accepted FTP URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FtpScheme {
    /// `ftps://`: TLS from the connection.
    Ftps,
    /// `ftpes://`: `ftp://` then mandatory AUTH TLS.
    Ftpes,
    /// `ftp://`: plain (requires `ftp_insecure`).
    Plain,
}

/// Splits `ftp_url`: scheme, then `host[:port]` (no credentials or stray path).
pub fn parse_ftp_url(url: &str) -> Result<(FtpScheme, String), String> {
    let (scheme, rest) = if let Some(r) = url.strip_prefix("ftps://") {
        (FtpScheme::Ftps, r)
    } else if let Some(r) = url.strip_prefix("ftpes://") {
        (FtpScheme::Ftpes, r)
    } else if let Some(r) = url.strip_prefix("ftp://") {
        (FtpScheme::Plain, r)
    } else {
        return Err("ftp_url: ftps://, ftpes:// or ftp:// expected".into());
    };
    let auth = rest.trim_end_matches('/');
    let ok = !auth.is_empty()
        && auth.len() <= 260
        && auth.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b':' || b == b'[' || b == b']');
    if !ok || auth.contains("//") {
        return Err("ftp_url: host[:port] only (no credentials, path or space); credentials go in ftp_netrc".into());
    }
    Ok((scheme, auth.to_owned()))
}

/// Remote path: absolute, without `..`, without `//`, without control characters (nor `\\`): never
/// a newline in an FTP command.
pub fn valid_remote_path(p: &str) -> bool {
    let Some(rest) = p.strip_prefix('/') else { return false };
    p.len() <= 400
        && !p.chars().any(|c| c.is_control() || c == '\\')
        && (rest.is_empty() || rest.split('/').all(|seg| !seg.is_empty() && seg != ".." && seg != "."))
}

impl HostConfig {
    pub fn ftp_mods_dir(&self) -> &str {
        self.ftp_mods_dir.as_deref().unwrap_or("/")
    }
    pub fn ftp_keys_dir(&self) -> &str {
        self.ftp_keys_dir.as_deref().unwrap_or("/keys")
    }
}

/// Cluster administration kept on the Pi: `pi_dir` mirrors `host_dir` (same
/// subfolders, e.g. `Chernarus/serverDZ.cfg`, `Chernarus/mpmissions/…`). The Pi is the source.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    pub pi_dir: PathBuf,
    /// Host administration root: the maps' `mission_dir` and `server_cfg` are stored there.
    pub host_dir: PathBuf,
    /// `user@host:` (key restricted to `rrsync -wo <host_dir>`) or local path equal to `host_dir`.
    pub rsync_dest: String,
    #[serde(default)]
    pub rsync_ssh: Vec<String>,
}

/// Host identifier: lowercase letters, digits, `_`, `-` (1 to 32).
pub fn valid_host_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Mods kept on the Pi and deployed to the servers.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModsConfig {
    /// Pi: `Mods/` (`@Mod` folders), `Keys/` (`*.bikey`) and `Mods.list` (order of `-mod=`).
    pub pi_dir: PathBuf,
    /// Host: copy received by rsync (`Mods/`, `Keys/`), target of each instance's links.
    pub host_dir: PathBuf,
    /// rsync destination: `user@host:` (key restricted to `rrsync -wo <host_dir>`),
    /// or local path equal to `host_dir` (single-machine test bench).
    pub rsync_dest: String,
    /// ssh command passed to rsync (`-e`), without spaces in the elements. Empty: non-interactive ssh for a remote destination (LAN or WireGuard), nothing for a local destination.
    #[serde(default)]
    pub rsync_ssh: Vec<String>,
}

/// Remote rsync destination (`user@host:path`, `host:`) and not a local path.
pub fn rsync_is_remote(dest: &str) -> bool {
    dest.find(':').is_some_and(|i| i > 0 && !dest[..i].contains('/'))
}

/// rsync's `-e` option: `ssh` as written in the config, otherwise, for a remote destination, an ssh
/// without prompts or infinite waits (local network or WireGuard tunnel: the address is enough).
/// Local destination: nothing, rsync copies directly without ssh.
pub fn rsync_ssh_cmd(ssh: &[String], dest: &str) -> Option<String> {
    if !ssh.is_empty() {
        return Some(ssh.join(" "));
    }
    rsync_is_remote(dest).then(|| "ssh -o BatchMode=yes -o ConnectTimeout=10".to_owned())
}

/// Absolute path whatever the OS reading the config: Unix (`/srv/x`) or Windows (`C:\\x`,
/// `C:/x`, `\\\\host\\share`) is absolute everywhere (the Linux relay validates Windows
/// host paths, and the Windows node validates the Pi's paths).
pub fn abs_path(p: &std::path::Path) -> bool {
    if p.is_absolute() {
        return true;
    }
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    s.starts_with('/') || s.starts_with("\\\\") || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
}

/// Mod folder name: `@` then letters, digits, `_`, `-`, `.` (without `..`).
pub fn valid_mod_name(s: &str) -> bool {
    s.len() >= 2 && s.len() <= 64 && s.starts_with('@') && !s.contains("..") && s[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// Signing key name: letters, digits, `_`, `-`, `.`, ending in `.bikey`.
pub fn valid_key_name(s: &str) -> bool {
    s.len() > 6 && s.len() <= 96 && s.ends_with(".bikey") && !s.starts_with('.') && !s.contains("..") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// IP or host name without port: letters, digits, `.` and `-` (same rule as the mod).
pub fn valid_host(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

impl Default for TravelConfig {
    fn default() -> Self {
        TravelConfig { base_secs: 5, secs_per_1000km: 5.0, max_secs: 60, login_min_secs: 5 }
    }
}

/// Gate zone protection (departure and arrival).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Protection {
    #[default]
    None,
    /// No damage to players within `zone_radius_m`.
    Safezone,
    /// Walls placed from a file in ObjectSpawner format (`walls`).
    Walls,
}

/// Compliance check of maps before a trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Conformity {
    /// Mods and game version identical to the source, otherwise refusal (default).
    #[default]
    Strict,
    /// No check (not recommended: stuff of an unknown class disappears on arrival).
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayConfig {
    /// "strict" (default) or "off".
    #[serde(default)]
    pub conformity: Conformity,
    /// SQLite journal of transfers (on the Pi).
    pub journal_path: PathBuf,
    /// Lifetime of a lock before mandatory renewal.
    pub lock_ttl_secs: u64,
    /// Full SSH command to the node, e.g. ["ssh", "-i", "/etc/dzbs/key", "dzbs@host"].
    /// Single-host cluster only; with several PCs, use `[hosts.<id>]` (and leave this empty).
    #[serde(default)]
    pub node_command: Vec<String>,
    /// Max delay between the lock and the save ack; beyond it, transfer cancelled (nothing moved).
    #[serde(default = "default_capture_timeout")]
    pub capture_timeout_secs: u64,
    /// Loop period (outbox reading, transfer progress).
    #[serde(default = "default_poll_ms")]
    pub poll_interval_ms: u64,
    /// Max delay of a node reply before considering the session lost.
    #[serde(default = "default_node_timeout")]
    pub node_timeout_secs: u64,
    /// Max delay of the first reply of a fresh session (host off); also serves as ssh `ConnectTimeout`.
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
    /// Folder of journal backups (`dzbs-relay backup`), different from the journal's.
    #[serde(default)]
    pub backup_dir: Option<PathBuf>,
    /// Period of the automatic backup, in hours.
    #[serde(default = "default_backup_every_hours")]
    pub backup_every_hours: u64,
    /// Number of copies kept (rotation).
    #[serde(default = "default_backup_keep")]
    pub backup_keep: usize,
    /// rsync destination off the Pi (latest copy only), e.g. "dzbs-backup@pc:./".
    #[serde(default)]
    pub backup_rsync_dest: Option<String>,
    /// rsync ssh arguments (dedicated key, restricted on the host by `command="rrsync -wo <folder>",restrict`).
    #[serde(default)]
    pub backup_rsync_ssh: Vec<String>,
}

fn default_backup_every_hours() -> u64 {
    6
}
fn default_backup_keep() -> usize {
    28
}
fn default_capture_timeout() -> u64 {
    300
}
fn default_poll_ms() -> u64 {
    1000
}
fn default_node_timeout() -> u64 {
    30
}
fn default_connect_timeout() -> u64 {
    10
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapConfig {
    #[serde(default)]
    pub hub: bool,
    /// Map folder (with `[cluster] root`): default `{root}/<id>`.
    pub dir: Option<PathBuf>,
    /// Mission folder name in `mpmissions/` (e.g. `dayzOffline.chernarusplus`).
    pub mission: Option<String>,
    /// Mission folder (db/globals.xml). Default: `{dir}/mpmissions/{mission}`.
    #[serde(default)]
    pub mission_dir: PathBuf,
    /// Folder containing players.db (storage_N). Default: `{mission_dir}/storage_1`.
    #[serde(default)]
    pub storage_dir: PathBuf,
    /// The server's $profile folder (exchanges with the mod). Default: `{dir}/profiles`.
    #[serde(default)]
    pub profile_dir: PathBuf,
    /// terje_storage folder, if the Terje mod is present.
    pub terje_dir: Option<PathBuf>,
    /// The server's serverDZ.cfg (`hostname` line rewritten if `[cluster] hostname` is set).
    pub server_cfg: Option<PathBuf>,
    /// Name shown to players (travel screen).
    pub name: Option<String>,
    /// Address and game port given to clients to join this map.
    pub address: Option<String>,
    pub port: Option<u16>,
    /// Position on the world map [latitude, longitude]: used for travel time.
    pub geo: Option<[f64; 2]>,
    /// Control of this map's DayZ server (absent: the Pi neither starts nor stops it).
    pub server: Option<ServerControl>,
    /// Machine hosting this server (`[hosts.<id>]`); optional if there is only one host.
    pub host: Option<String>,
}

impl Config {
    /// A map's host: `host`, otherwise the only declared host, otherwise the implicit host.
    pub fn host_of(&self, map: &MapId) -> String {
        if let Some(h) = self.maps.get(map).and_then(|m| m.host.clone()) {
            return h;
        }
        self.hosts.keys().next().cloned().unwrap_or_else(|| DEFAULT_HOST.to_owned())
    }

    /// A host's link (SSH if unknown: implicit host).
    pub fn transport_of(&self, host: &str) -> Transport {
        self.hosts.get(host).map_or(Transport::Ssh, |h| h.transport)
    }

    fn ssh_host_count(&self) -> usize {
        self.hosts.values().filter(|h| h.transport == Transport::Ssh).count()
    }

    /// Hosts reached over FTP.
    pub fn ftp_hosts(&self) -> Vec<(&String, &HostConfig)> {
        self.hosts.iter().filter(|(_, h)| h.transport == Transport::Ftp).collect()
    }

    /// Is the map on an FTP host (hence no travel nor control)?
    pub fn is_ftp_map(&self, map: &MapId) -> bool {
        self.maps.contains_key(map) && self.transport_of(&self.host_of(map)) == Transport::Ftp
    }

    /// Copy without the FTP hosts' maps: what the travel engine and the control see.
    pub fn without_ftp_maps(&self) -> Config {
        let mut c = self.clone();
        c.maps.retain(|id, _| !self.is_ftp_map(id));
        c
    }

    /// SSH command of each host reached over SSH (relay).
    pub fn host_commands(&self) -> BTreeMap<String, Vec<String>> {
        if self.hosts.is_empty() {
            let cmd = self.relay.as_ref().map(|r| r.node_command.clone()).unwrap_or_default();
            return BTreeMap::from([(DEFAULT_HOST.to_owned(), cmd)]);
        }
        self.hosts.iter().filter(|(_, h)| h.transport == Transport::Ssh).map(|(k, h)| (k.clone(), h.node_command.clone())).collect()
    }

    /// Restricts the config to a host's maps (node launched with `--host`); applies its mods settings.
    pub fn only_host(&mut self, host: &str) -> Result<(), ConfigError> {
        if !self.hosts.is_empty() && !self.hosts.contains_key(host) || self.hosts.is_empty() && host != DEFAULT_HOST {
            return Err(ConfigError::Invalid(format!("unknown host: {host}")));
        }
        let keep: Vec<MapId> = self.maps.keys().filter(|id| self.host_of(id) == host).cloned().collect();
        self.maps.retain(|id, _| keep.contains(id));
        self.mods = self.mods_for(host);
        Ok(())
    }

    /// `[admin]` seen from a host: its `admin_host_dir` / `admin_rsync_dest` replace the common values.
    pub fn admin_for(&self, host: &str) -> Option<AdminConfig> {
        let mut a = self.admin.clone()?;
        if let Some(h) = self.hosts.get(host) {
            if let Some(d) = &h.admin_host_dir {
                a.host_dir = d.clone();
            }
            if let Some(d) = &h.admin_rsync_dest {
                a.rsync_dest = d.clone();
            }
        }
        Some(a)
    }

    /// `[mods]` seen from a host: its `mods_host_dir` / `mods_rsync_dest` replace the common values.
    pub fn mods_for(&self, host: &str) -> Option<ModsConfig> {
        let mut m = self.mods.clone()?;
        if let Some(h) = self.hosts.get(host) {
            if let Some(d) = &h.mods_host_dir {
                m.host_dir = d.clone();
            }
            if let Some(d) = &h.mods_rsync_dest {
                m.rsync_dest = d.clone();
            }
        }
        Some(m)
    }
}

impl MapConfig {
    /// The mission's DayZ terrain (`dayzOffline.chernarusplus` → `chernarusplus`), lowercase:
    /// the client mod derives the map's image and name from it (travel screen, browser maps).
    pub fn world(&self) -> String {
        let dir = self.mission_dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        dir.rsplit('.').next().unwrap_or(dir).to_ascii_lowercase()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub id: GateId,
    /// Map where the gate is.
    pub map: MapId,
    /// Map reached by going through this gate.
    pub links_to: MapId,
    /// Arrival position [x, altitude, z] (DayZ `vector` order) on `map`, for whoever comes from `links_to`.
    pub position: [f32; 3],
    /// The gate's bed on `map`: [x, altitude, z, heading in degrees]. The player lies down on it to
    /// leave, and wakes up on it when arriving. `sign` (old sign) is still accepted.
    #[serde(alias = "sign")]
    pub bed: Option<[f32; 4]>,
    /// Time lying down before falling asleep (the mod enforces a minimum for the animation); getting up,
    /// moving away from the bed or being hit cancels.
    #[serde(default)]
    pub departure_secs: u32,
    /// Radius of the gate zone (protection); 0 = no zone.
    #[serde(default)]
    pub zone_radius_m: f32,
    #[serde(default)]
    pub protection: Protection,
    /// Walls file (ObjectSpawner format), relative to the `$profile:dzbs/` folder.
    pub walls: Option<String>,
    /// Smoke next to the bed: visible when players are in the opposite gate's zone.
    #[serde(default = "default_true")]
    pub smoke: bool,
    /// Smoke position relative to the bed [x, y, z] (model frame).
    pub smoke_offset: Option<[f32; 3]>,
    /// Truck wreck (decor) relative to the bed [x, y, z, heading in degrees] (placed on the ground).
    pub wreck_offset: Option<[f32; 4]>,
}

fn default_true() -> bool {
    true
}

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Self, ConfigError> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut c: Config = toml::from_str(text)?;
        c.resolve()?;
        c.validate()?;
        Ok(c)
    }

    /// Completes the paths, address and server control of the maps from `[cluster] root`.
    /// A value written in the map always wins; without `root`, nothing is derived.
    fn resolve(&mut self) -> Result<(), ConfigError> {
        let Some(root) = self.cluster.root.clone() else {
            for (id, m) in &self.maps {
                if m.mission_dir.as_os_str().is_empty() || m.storage_dir.as_os_str().is_empty() || m.profile_dir.as_os_str().is_empty() {
                    return Err(ConfigError::Invalid(format!("map {id}: mission_dir, storage_dir and profile_dir required without `[cluster] root`")));
                }
            }
            return Ok(());
        };
        let mod_name = self.cluster.mod_name.clone().unwrap_or_else(|| "@DZBridgeSystem".into());
        let ftp: Vec<MapId> = self.maps.keys().filter(|id| self.is_ftp_map(id)).cloned().collect();
        for (id, m) in self.maps.iter_mut() {
            if ftp.contains(id) {
                continue;
            }
            let bad = |what: &str| ConfigError::Invalid(format!("map {id}: {what}"));
            let dir = m.dir.clone().unwrap_or_else(|| root.join(id.to_string()));
            if m.mission_dir.as_os_str().is_empty() {
                let mission = m.mission.as_deref().ok_or_else(|| bad("`mission` (or `mission_dir`) required"))?;
                if mission.is_empty() || mission.contains("..") || !mission.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.') {
                    return Err(bad("`mission`: plain folder name expected"));
                }
                m.mission_dir = dir.join("mpmissions").join(mission);
            }
            if m.storage_dir.as_os_str().is_empty() {
                m.storage_dir = m.mission_dir.join("storage_1");
            }
            if m.profile_dir.as_os_str().is_empty() {
                m.profile_dir = dir.join("profiles");
            }
            m.address.get_or_insert_with(|| "127.0.0.1".into());
            let port = m.port;
            let sc = m.server.get_or_insert_with(|| ServerControl { dir: PathBuf::new(), command: vec![], log: default_server_log() });
            if sc.dir.as_os_str().is_empty() {
                sc.dir = dir.clone();
            }
            if sc.command.is_empty() {
                let port = port.ok_or_else(|| bad("`port` required for the default server command"))?;
                sc.command = ["./DayZServer", "-config=serverDZ.cfg", &format!("-port={port}"), "-profiles=profiles", "-dologs", "-adminlog", "-freezecheck", &format!("-mod={mod_name}")]
                    .map(String::from)
                    .to_vec();
            }
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError::Invalid(m));
        let hubs: Vec<&MapId> = self.maps.iter().filter(|(_, m)| m.hub).map(|(k, _)| k).collect();
        if hubs.len() != 1 {
            return bad(format!("exactly one hub required, found {}", hubs.len()));
        }
        let hub = hubs[0];

        for pf in &self.player_files {
            if let Err(e) = pf.check() {
                return bad(format!("[[player_files]]: {e}"));
            }
        }
        let mut ids = BTreeSet::new();
        let mut links = BTreeSet::new();
        for g in &self.gates {
            if !ids.insert(&g.id) {
                return bad(format!("duplicate gate: {}", g.id));
            }
            if !self.maps.contains_key(&g.map) || !self.maps.contains_key(&g.links_to) {
                return bad(format!("gate {}: unknown map", g.id));
            }
            if g.map == g.links_to {
                return bad(format!("gate {}: links a map to itself", g.id));
            }
            if &g.map != hub && &g.links_to != hub {
                return bad(format!("gate {}: outside the star topology", g.id));
            }
            if !g.position.iter().all(|v| v.is_finite()) {
                return bad(format!("gate {}: non-finite position", g.id));
            }
            if let Some(sg) = &g.bed {
                if !sg.iter().all(|v| v.is_finite()) {
                    return bad(format!("gate {}: non-finite bed", g.id));
                }
            }
            let near = |v: &[f32]| v.iter().all(|x| x.is_finite() && x.abs() <= 50.0);
                        let wreck_bad = g.wreck_offset.as_ref().is_some_and(|v| !near(&v[..3]) || !v[3].is_finite());
            if wreck_bad {
                return bad(format!("gate {}: wreck_offset finite, at most 50 m from the bed", g.id));
            }
            if g.departure_secs > 120 || !(0.0..=100.0).contains(&g.zone_radius_m) {
                return bad(format!("gate {}: departure_secs ≤ 120 and zone_radius_m within 0..100", g.id));
            }
            if g.protection != Protection::None && g.zone_radius_m <= 0.0 {
                return bad(format!("gate {}: a protection requires zone_radius_m > 0", g.id));
            }
            match (&g.protection, &g.walls) {
                (Protection::Walls, Some(w)) if valid_walls_name(w) => {}
                (Protection::Walls, _) => return bad(format!("gate {}: protection walls requires walls = \"<name>.json\" ([A-Za-z0-9_-])", g.id)),
                (_, Some(_)) => return bad(format!("gate {}: walls without protection = \"walls\"", g.id)),
                _ => {}
            }
            if !links.insert((&g.map, &g.links_to)) {
                return bad(format!("gate {}: two gates for the same link", g.id));
            }
        }
        for (a, b) in &links {
            if !links.contains(&(*b, *a)) {
                return bad(format!("link {a} → {b} without a return gate"));
            }
        }
        for (k, m) in &self.maps {
            // A map on an FTP host does not travel: it has (and cannot have) any gate.
            if !m.hub && !self.is_ftp_map(k) && !links.iter().any(|(a, _)| *a == k) {
                return bad(format!("map {k} without a gate"));
            }
        }
        for (k, m) in &self.maps {
            if let Some([lat, lon]) = m.geo {
                if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                    return bad(format!("map {k}: geo out of bounds"));
                }
            }
            if m.port == Some(0) {
                return bad(format!("map {k}: port 0"));
            }
            if let Some(s) = &m.server {
                let arg_ok = |a: &String| !a.is_empty() && !a.chars().any(|c| c.is_control());
                if s.command.is_empty() || !s.command.iter().all(arg_ok) || !abs_path(&s.dir) {
                    return bad(format!("map {k}: server.dir absolute and server.command non-empty (no empty argument)"));
                }
                if s.log.is_empty() || s.log.contains("..") || s.log.starts_with('/') {
                    return bad(format!("map {k}: server.log relative to server.dir, without .."));
                }
                if !is_dayz_server_exe(&s.command[0]) {
                    return bad(format!(
                        "map {k}: server.command[0] must be the DayZ server (DayZServer, DayZServer_x64 or their .exe), found {:?}",
                        s.command[0]
                    ));
                }
            }
        }
        // Several instances on one machine: each its own folder and its own port.
        let mut seen_dirs = BTreeMap::new();
        let mut seen_ports = BTreeMap::new();
        for (k, m) in &self.maps {
            let host = self.host_of(k);
            if let Some(s) = &m.server {
                if let Some(other) = seen_dirs.insert((host.clone(), s.dir.clone()), k) {
                    return bad(format!("maps {other} and {k}: same server.dir on host {host} (one instance folder per map)"));
                }
            }
            if let Some(p) = m.port {
                if let Some(other) = seen_ports.insert((host.clone(), p), k) {
                    return bad(format!("maps {other} and {k}: same port {p} on host {host}"));
                }
            }
        }
        let ms = &self.missile;
        if !(5..=120).contains(&ms.countdown_secs) || !(30..=86_400).contains(&ms.reload_secs) {
            return bad("[missile]: countdown_secs within [5, 120], reload_secs within [30, 86400]".into());
        }
        let mut site_maps = BTreeSet::new();
        for st in &ms.sites {
            let w = format!("[[missile.sites]] {}", st.map);
            if !self.maps.contains_key(&st.map) {
                return bad(format!("{w}: unknown map"));
            }
            if !site_maps.insert(&st.map) {
                return bad(format!("{w}: one launch site per map"));
            }
            let name_ok = |n: &str| !n.trim().is_empty() && n.chars().count() <= 64 && !n.chars().any(|c| c.is_control() || matches!(c, '"' | '\\'));
            if !name_ok(&st.name) || !st.position.iter().all(|v| v.is_finite()) || !st.heading.is_finite() {
                return bad(format!("{w}: name (1–64 characters, no quote) and finite position/heading required"));
            }
            for g in self.gates.iter().filter(|g| g.map == st.map) {
                let mut points = vec![[g.position[0], g.position[2]]];
                points.extend(g.bed.map(|b| [b[0], b[2]]));
                for [x, z] in points {
                    let d = ((st.position[0] - x).powi(2) + (st.position[2] - z).powi(2)).sqrt();
                    if d < MISSILE_MIN_GATE_M {
                        return bad(format!("{w}: {d:.0} m from gate {}: at least {MISSILE_MIN_GATE_M} m from the travel zones", g.id));
                    }
                }
            }
        }
        let gm = &self.game;
        if !(20..=3600).contains(&gm.relay_alive_secs) {
            return bad("[game]: relay_alive_secs within [20, 3600] (the heartbeat is written every 10 s)".into());
        }
        if gm.retry_secs == 0 || gm.retry_max == 0 || !(2..=60).contains(&gm.refuse_timeout_secs) || !(gm.action_radius_m > 0.0 && gm.action_radius_m <= 10.0) {
            return bad("[game]: retry_secs and retry_max > 0, refuse_timeout_secs within [2, 60], action_radius_m within ]0, 10]".into());
        }
        if let Some(h) = &self.cluster.hostname {
            if h.trim().is_empty() || h.len() > 100 || h.chars().any(|c| c == '"' || c == ';' || c.is_control()) {
                return bad("[cluster] hostname: 1 to 100 characters, no quote, semicolon or line break".into());
            }
        }
        if let Some(d) = &self.cluster.description {
            if d.trim().is_empty() || d.chars().count() > 500 || d.chars().any(|c| c == '"' || c == ';' || c.is_control()) {
                return bad("[cluster] description: 1 to 500 characters, no quote, semicolon or line break".into());
            }
        }
        if let Some(h) = self.client.ips.iter().find(|h| !valid_host(h)) {
            return bad(format!("[client] ips: {h:?} invalid (IP or host name, without port)"));
        }
        if let Some(bad_id) = self.admins.steam_ids.iter().find(|s| !valid_steam_id(s)) {
            return bad(format!("[admins] steam_ids: {bad_id:?} is not a SteamID64 (17 digits, 7656119…)"));
        }
        let t = &self.travel;
        if !(t.secs_per_1000km.is_finite() && t.secs_per_1000km >= 0.0) || t.max_secs < t.base_secs || t.max_secs > 600 || t.login_min_secs > 60 {
            return bad("[travel]: secs_per_1000km ≥ 0, base_secs ≤ max_secs ≤ 600, login_min_secs ≤ 60 (0 = no loading time)".into());
        }
        if let Some(a) = &self.admin {
            if !abs_path(&a.pi_dir) || !abs_path(&a.host_dir) {
                return bad("[admin]: pi_dir and host_dir must be absolute".into());
            }
            if a.rsync_dest.is_empty() || a.rsync_dest.starts_with('-') || a.rsync_ssh.iter().any(|x| x.is_empty() || x.contains(char::is_whitespace)) {
                return bad("[admin]: rsync_dest non-empty (no option), rsync_ssh without spaces in its elements".into());
            }
        }
        if let Some(r) = &self.relay {
            if let Some(d) = &r.backup_dir {
                let jdir = r.journal_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
                if !abs_path(d) || d.components().any(|c| matches!(c, std::path::Component::ParentDir)) || d == jdir || d == &r.journal_path {
                    return bad("[relay] backup_dir: absolute path, without .., different from the journal folder".into());
                }
            }
            if r.backup_every_hours == 0 || r.backup_keep == 0 {
                return bad("[relay] backup_every_hours and backup_keep must be > 0".into());
            }
            if r.backup_rsync_dest.as_deref().is_some_and(|x| x.is_empty() || x.starts_with('-')) || r.backup_rsync_ssh.iter().any(|x| x.is_empty() || x.contains(char::is_whitespace)) {
                return bad("[relay] backup_rsync_dest non-empty (no option), backup_rsync_ssh without spaces in its elements".into());
            }
            if r.backup_rsync_dest.is_some() && r.backup_dir.is_none() {
                return bad("[relay] backup_rsync_dest requires backup_dir".into());
            }
        }
        if let Some(m) = &self.mods {
            if !abs_path(&m.pi_dir) || !abs_path(&m.host_dir) {
                return bad("[mods]: pi_dir and host_dir must be absolute".into());
            }
            if m.rsync_dest.is_empty() || m.rsync_dest.starts_with('-') || m.rsync_ssh.iter().any(|a| a.is_empty() || a.contains(char::is_whitespace)) {
                return bad("[mods]: rsync_dest non-empty (no option), rsync_ssh without spaces in its elements".into());
            }
        }
        for (id, h) in &self.hosts {
            if !valid_host_id(id) {
                return bad(format!("[hosts.{id}]: identifier (a-z 0-9 _ -)"));
            }
            if h.transport == Transport::Ssh && h.node_command.is_empty() {
                return bad(format!("[hosts.{id}]: node_command non-empty (or transport = \"ftp\")"));
            }
            if let Some(u) = &h.ftp_url {
                let (scheme, _) = parse_ftp_url(u).map_err(|e| ConfigError::Invalid(format!("[hosts.{id}] {e}")))?;
                if scheme == FtpScheme::Plain && !h.ftp_insecure {
                    return bad(format!("[hosts.{id}]: plain ftp:// refused (the password would travel unencrypted); use ftps:// or ftpes://, or ftp_insecure = true"));
                }
            }
            if h.ftp_netrc.as_ref().is_some_and(|p| !abs_path(p)) {
                return bad(format!("[hosts.{id}]: ftp_netrc must be an absolute path"));
            }
            for d in [&h.ftp_mods_dir, &h.ftp_keys_dir, &h.ftp_admin_dir].into_iter().flatten() {
                if !valid_remote_path(d) {
                    return bad(format!("[hosts.{id}]: invalid FTP folder {d:?} (absolute, without .., without control characters)"));
                }
            }
            if h.transport == Transport::Ftp {
                if h.ftp_url.is_none() || h.ftp_netrc.is_none() {
                    return bad(format!("[hosts.{id}]: transport = \"ftp\" requires ftp_url and ftp_netrc"));
                }
                if h.ftp_mods_dir() == h.ftp_keys_dir() {
                    return bad(format!("[hosts.{id}]: ftp_mods_dir and ftp_keys_dir must differ"));
                }
                continue; // mods/admin over FTP: no rsync destination
            }
            if h.mods_host_dir.as_ref().is_some_and(|d| !abs_path(d)) || h.mods_rsync_dest.as_ref().is_some_and(|d| d.is_empty() || d.starts_with('-')) {
                return bad(format!("[hosts.{id}]: mods_host_dir absolute, mods_rsync_dest non-empty"));
            }
            // Several PCs: without their own destination, all would receive the mods in the same place.
            if self.mods.is_some() && self.ssh_host_count() > 1 && h.mods_rsync_dest.is_none() {
                return bad(format!("[hosts.{id}]: mods_rsync_dest required with [mods] and several hosts"));
            }
            if h.admin_host_dir.as_ref().is_some_and(|d| !abs_path(d)) || h.admin_rsync_dest.as_ref().is_some_and(|d| d.is_empty() || d.starts_with('-')) {
                return bad(format!("[hosts.{id}]: admin_host_dir absolute, admin_rsync_dest non-empty"));
            }
            if self.admin.is_some() && self.ssh_host_count() > 1 && h.admin_rsync_dest.is_none() {
                return bad(format!("[hosts.{id}]: admin_rsync_dest required with [admin] and several hosts"));
            }
        }
        for (id, m) in &self.maps {
            match (&m.host, self.hosts.len()) {
                (Some(h), 0) if h != DEFAULT_HOST => return bad(format!("[maps.{id}] host = {h:?} without a [hosts.{h}] section")),
                (Some(h), n) if n > 0 && !self.hosts.contains_key(h) => return bad(format!("[maps.{id}] host = {h:?}: unknown host")),
                (None, n) if n > 1 => return bad(format!("[maps.{id}]: specify host (several hosts declared)")),
                _ => {}
            }
        }
        // A trip modifies players.db: impossible over FTP (whole file replaced while the
        // server is using it: corruption, players rolled back).
        for g in &self.gates {
            for m in [&g.map, &g.links_to] {
                if self.is_ftp_map(m) {
                    return bad(format!("gate {}: map {m} is on FTP host {}; travel requires an SSH host (dzbs-node)", g.id, self.host_of(m)));
                }
            }
        }
        if let Some(r) = &self.relay {
            if r.lock_ttl_secs < 10 {
                return bad("lock_ttl_secs must be at least 10".into());
            }
            match (self.hosts.is_empty(), r.node_command.is_empty()) {
                (true, true) => return bad("node_command empty (or declare [hosts.<id>])".into()),
                (false, false) => return bad("[relay] node_command and [hosts] are mutually exclusive: put each command in its [hosts.<id>]".into()),
                _ => {}
            }
            if r.capture_timeout_secs < 30 || r.poll_interval_ms < 100 || r.node_timeout_secs < 5 {
                return bad("relay delays too short".into());
            }
        }
        Ok(())
    }

    /// Travel duration from `from` to `to`, in seconds, according to the distance between their `geo`.
    /// Without `geo` on one of the two maps: `base_secs`.
    pub fn travel_secs(&self, from: &MapId, to: &MapId) -> u32 {
        let t = &self.travel;
        let (Some(a), Some(b)) = (self.maps.get(from).and_then(|m| m.geo), self.maps.get(to).and_then(|m| m.geo)) else {
            return t.base_secs;
        };
        let extra = haversine_km(a, b) / 1000.0 * t.secs_per_1000km;
        // extra is finite and ≥ 0 (validated); the ceiling bounds the conversion.
        let total = f64::from(t.base_secs) + extra.round();
        if total >= f64::from(t.max_secs) {
            t.max_secs
        } else {
            total as u32
        }
    }

    /// Login timer of map `to` (`TimeLogin`), in seconds: the shortest trip leading to it,
    /// without going below `login_min_secs`. Without an incoming gate: `login_min_secs`.
    pub fn login_secs(&self, to: &MapId) -> u32 {
        let shortest = self.gates.iter().filter(|g| &g.links_to == to).map(|g| self.travel_secs(&g.map, to)).min();
        shortest.unwrap_or(0).max(self.travel.login_min_secs)
    }

    /// Client-side wait before connecting: the trip minus the target's login timer,
    /// which elapses anyway (and serves as the relay's injection window).
    pub fn client_wait_secs(&self, from: &MapId, to: &MapId) -> u32 {
        self.travel_secs(from, to).saturating_sub(self.login_secs(to))
    }

    /// Arrival gate on `to` for a player coming from `from` (the return gate).
    pub fn arrival_gate(&self, from: &MapId, to: &MapId) -> Option<&Gate> {
        self.gates.iter().find(|g| &g.map == to && &g.links_to == from)
    }

    /// Departure gate used on `from` towards `to`.
    pub fn departure_gate(&self, from: &MapId, to: &MapId) -> Option<&Gate> {
        self.gates.iter().find(|g| &g.map == from && &g.links_to == to)
    }
}

/// Wall file name: `<[A-Za-z0-9_-]+>.json`, without a folder.
fn valid_walls_name(w: &str) -> bool {
    w.strip_suffix(".json").is_some_and(|b| !b.is_empty() && b.len() <= 64 && b.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
}

/// Great-circle distance in km between two [lat, lon] points in degrees.
pub fn haversine_km(a: [f64; 2], b: [f64; 2]) -> f64 {
    const R: f64 = 6371.0;
    let (la1, la2) = (a[0].to_radians(), b[0].to_radians());
    let (dla, dlo) = ((b[0] - a[0]).to_radians(), (b[1] - a[1]).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().clamp(0.0, 1.0).asin()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[maps.chernarus]
hub = true
mission_dir = "/m/c"
storage_dir = "/m/c/storage_1"
profile_dir = "/p/c"

[maps.livonia]
mission_dir = "/m/l"
storage_dir = "/m/l/storage_2"
profile_dir = "/p/l"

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
"#;

    fn map(s: &str) -> MapId {
        match MapId::new(s) {
            Ok(m) => m,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn valid_config_and_gates() -> Result<(), ConfigError> {
        let c = Config::parse(BASE)?;
        let arr = c.arrival_gate(&map("chernarus"), &map("livonia"));
        assert_eq!(arr.map(|g| g.id.as_str()), Some("l_to_c"));
        let dep = c.departure_gate(&map("chernarus"), &map("livonia"));
        assert_eq!(dep.map(|g| g.position), Some([1.0, 2.0, 3.0]));
        Ok(())
    }

    fn rejet(extra: &str, base: &str) {
        let txt = format!("{base}{extra}");
        assert!(Config::parse(&txt).is_err(), "should have been refused: {extra}");
    }

    #[test]
    fn several_pcs_routing_and_mods_per_host() -> Result<(), ConfigError> {
        let txt = BASE.replace("hub = true\n", "hub = true\nhost = \"pca\"\n").replace("[maps.livonia]\n", "[maps.livonia]\nhost = \"pcb\"\n");
        let hosts = r#"
[mods]
pi_dir = "/srv/dzbs"
host_dir = "/commun"
rsync_dest = "commun:"

[hosts.pca]
node_command = ["ssh", "a"]
mods_rsync_dest = "a:"

[hosts.pcb]
node_command = ["ssh", "b"]
mods_host_dir = "/b/mods"
mods_rsync_dest = "b:"
"#;
        let mut c = Config::parse(&format!("{txt}{hosts}"))?;
        assert_eq!((c.host_of(&map("chernarus")), c.host_of(&map("livonia"))), ("pca".to_owned(), "pcb".to_owned()));
        assert_eq!(c.host_commands().len(), 2);
        let b = c.mods_for("pcb").map(|m| (m.host_dir, m.rsync_dest));
        assert_eq!(b, Some((PathBuf::from("/b/mods"), "b:".to_owned())));
        assert_eq!(c.mods_for("pca").map(|m| m.host_dir), Some(PathBuf::from("/commun")));
        c.only_host("pcb")?;
        assert_eq!(c.maps.keys().cloned().collect::<Vec<_>>(), vec![map("livonia")]);
        assert_eq!(c.mods.as_ref().map(|m| m.host_dir.clone()), Some(PathBuf::from("/b/mods")));
        assert!(c.only_host("inconnu").is_err());
        // Without its own destination, two PCs would receive the mods in the same place.
        assert!(Config::parse(&format!("{txt}{}", hosts.replacen("mods_rsync_dest = \"a:\"\n", "", 1))).is_err());
        // Map on an undeclared host.
        assert!(Config::parse(&format!("{}{hosts}", txt.replace("\"pcb\"", "\"pcc\""))).is_err());
        Ok(())
    }

    #[test]
    fn ftp_host_valid_and_refused() -> Result<(), ConfigError> {
        let carte = BASE.replace("[maps.livonia]\n", "[maps.livonia]\nhost = \"loue\"\n").replace("hub = true\n", "hub = true\nhost = \"pc\"\n");
        let ftp = "\n[hosts.pc]\nnode_command = [\"ssh\", \"a\"]\n[hosts.loue]\ntransport = \"ftp\"\nftp_url = \"ftps://h.example:990/\"\nftp_netrc = \"/etc/dzbs/ftp.netrc\"\nos = \"windows\"\n";
        // BASE's gates link the two maps: one is on an FTP host, flat refusal.
        let Err(e) = Config::parse(&format!("{carte}{ftp}")) else { panic!("gate to FTP host accepted") };
        assert!(e.to_string().contains("requires an SSH host"), "{e}");
        // Without a gate to it, the FTP host is accepted; it has no SSH link.
        let seule = BASE.replace("[maps.livonia]\n", "[maps.livonia]\nhost = \"pc\"\n").replace("hub = true\n", "hub = true\nhost = \"pc\"\n");
        let mut c = Config::parse(&format!("{seule}{ftp}\n[maps.badlands]\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/storage_1\"\nprofile_dir = \"/x/p\"\nhost = \"loue\"\n"))?;
        assert_eq!(c.host_commands().keys().collect::<Vec<_>>(), ["pc"]);
        assert_eq!(c.transport_of("loue"), Transport::Ftp);
        assert_eq!(c.hosts["loue"].ftp_keys_dir(), "/keys");
        assert!(c.is_ftp_map(&map("badlands")) && !c.is_ftp_map(&map("livonia")));
        assert!(!c.without_ftp_maps().maps.contains_key(&map("badlands")));
        c.only_host("pc")?;
        // Refused: plain ftp://, credentials in the URL, relative netrc, trapped URL or folder.
        let base = format!("{seule}\n[hosts.pc]\nnode_command = [\"ssh\", \"a\"]\n[hosts.loue]\ntransport = \"ftp\"\nftp_netrc = \"/n\"\n");
        let maps = "\n[maps.badlands]\nmission_dir = \"/x/m\"\nstorage_dir = \"/x/m/storage_1\"\nprofile_dir = \"/x/p\"\nhost = \"loue\"\n";
        let ok = |extra: &str| Config::parse(&format!("{base}{extra}{maps}"));
        assert!(ok("ftp_url = \"ftps://h/\"\n").is_ok());
        assert!(ok("ftp_url = \"ftpes://h:21/\"\n").is_ok());
        assert!(ok("ftp_url = \"ftp://h/\"\n").is_err(), "plain without ftp_insecure");
        assert!(ok("ftp_url = \"ftp://h/\"\nftp_insecure = true\n").is_ok());
        assert!(ok("ftp_url = \"ftps://u:mdp@h/\"\n").is_err(), "credentials in the URL");
        assert!(ok("ftp_url = \"sftp://h/\"\n").is_err());
        assert!(ok("").is_err(), "ftp_url requis");
        assert!(ok("ftp_url = \"ftps://h/\"\nftp_mods_dir = \"/a/../b\"\n").is_err());
        assert!(ok("ftp_url = \"ftps://h/\"\nftp_admin_dir = \"/a\\nDELE x\"\n").is_err(), "retour ligne");
        assert!(ok("ftp_url = \"ftps://h/\"\nftp_keys_dir = \"/\"\n").is_err(), "mods and keys mixed up");
        assert!(Config::parse(&format!("{}{maps}", base.replace("ftp_netrc = \"/n\"", "ftp_netrc = \"n\"") + "ftp_url = \"ftps://h/\"\n")).is_err(), "netrc relatif");
        Ok(())
    }

    #[test]
    fn remote_paths() {
        for ok in ["/", "/keys", "/a/b-c/@Mod_1"] {
            assert!(valid_remote_path(ok), "{ok}");
        }
        for bad in ["", "keys", "/a/../b", "/a//b", "/a/", "/a\nb", "/a\rDELE x", "/a\\b", "/./a", "/a\0"] {
            assert!(!valid_remote_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn cluster_description() -> Result<(), ConfigError> {
        let c = Config::parse(&format!("{BASE}\n[cluster]\ndescription = \"Hub Chernarus, 3 destinations.\"\n"))?;
        assert_eq!(c.cluster.description.as_deref(), Some("Hub Chernarus, 3 destinations."));
        rejet("\n[cluster]\ndescription = \"a\\\"b\"\n", BASE);
        rejet("\n[cluster]\ndescription = \"a;b\"\n", BASE);
        rejet("\n[cluster]\ndescription = \"  \"\n", BASE);
        Ok(())
    }

    #[test]
    fn refuses_link_without_return() {
        let sans_retour = BASE.replace("links_to = \"chernarus\"", "links_to = \"livonia\"");
        assert!(Config::parse(&sans_retour).is_err());
    }

    #[test]
    fn refuses_unknown_field_and_double_hub() {
        rejet("\n[inconnu]\nx = 1\n", BASE);
        assert!(Config::parse(&BASE.replace("[maps.livonia]", "[maps.livonia]\nhub = true")).is_err());
    }

    #[test]
    fn refuse_spoke_to_spoke() {
        let extra = r#"
[maps.sakhal]
mission_dir = "/m/s"
storage_dir = "/m/s/storage_3"
profile_dir = "/p/s"

[[gates]]
id = "s_to_l"
map = "sakhal"
links_to = "livonia"
position = [0.0, 0.0, 0.0]
"#;
        rejet(extra, BASE);
    }

    #[test]
    fn travel_time_by_distance() -> Result<(), ConfigError> {
        // Paris → Moscou ≈ 2487 km.
        let d = haversine_km([48.8566, 2.3522], [55.7558, 37.6173]);
        assert!((d - 2487.0).abs() < 10.0, "{d}");
        let geo = BASE.replace("profile_dir = \"/p/c\"", "profile_dir = \"/p/c\"\ngeo = [48.8566, 2.3522]").replace("profile_dir = \"/p/l\"", "profile_dir = \"/p/l\"\ngeo = [55.7558, 37.6173]");
        let c = Config::parse(&format!("[travel]\nbase_secs = 5\nsecs_per_1000km = 4.0\nmax_secs = 60\n{geo}"))?;
        assert_eq!(c.travel_secs(&map("chernarus"), &map("livonia")), 15); // 5 + 2.487 × 4 ≈ 15
        let plafond = Config::parse(&format!("[travel]\nbase_secs = 5\nsecs_per_1000km = 400.0\nmax_secs = 60\n{geo}"))?;
        assert_eq!(plafond.travel_secs(&map("chernarus"), &map("livonia")), 60);
        // Sans geo : temps de base.
        assert_eq!(Config::parse(BASE)?.travel_secs(&map("chernarus"), &map("livonia")), 5);
        Ok(())
    }

    #[test]
    fn login_timer_by_distance() -> Result<(), ConfigError> {
        let geo = BASE.replace("profile_dir = \"/p/c\"", "profile_dir = \"/p/c\"\ngeo = [48.8566, 2.3522]").replace("profile_dir = \"/p/l\"", "profile_dir = \"/p/l\"\ngeo = [55.7558, 37.6173]");
        // 15 s trip: the target's login timer equals the trip.
        let c = Config::parse(&format!("[travel]\nbase_secs = 5\nsecs_per_1000km = 4.0\nlogin_min_secs = 5\n{geo}"))?;
        assert_eq!((c.login_secs(&map("livonia")), c.client_wait_secs(&map("chernarus"), &map("livonia"))), (15, 0));
        // Trip shorter than the floor: the floor wins.
        let court = Config::parse(&format!("[travel]\nbase_secs = 1\nsecs_per_1000km = 0.0\nlogin_min_secs = 5\n{geo}"))?;
        assert_eq!((court.login_secs(&map("livonia")), court.client_wait_secs(&map("chernarus"), &map("livonia"))), (5, 0));
        assert!(Config::parse(&format!("[travel]\nlogin_min_secs = 61\n{geo}")).is_err());
        // Without loading time: TimeLogin 0, no client-side wait.
        let zero = Config::parse(&format!("[travel]\nbase_secs = 0\nsecs_per_1000km = 0.0\nlogin_min_secs = 0\n{geo}"))?;
        assert_eq!((zero.login_secs(&map("livonia")), zero.client_wait_secs(&map("chernarus"), &map("livonia"))), (0, 0));
        Ok(())
    }

    #[test]
    fn gate_options_validated() {
        let g = |extra: &str| BASE.replacen("position = [1.0, 2.0, 3.0]", &format!("position = [1.0, 2.0, 3.0]\n{extra}"), 1);
        assert!(Config::parse(&g("sign = [1.0, 2.0, 3.0, 90.0]\ndeparture_secs = 10\nzone_radius_m = 10.0\nprotection = \"walls\"\nwalls = \"murs_c-l.json\"")).is_ok());
        assert!(Config::parse(&g("departure_secs = 121")).is_err(), "countdown too long");
        assert!(Config::parse(&g("protection = \"safezone\"")).is_err(), "protection sans rayon");
        assert!(Config::parse(&g("zone_radius_m = 5.0\nprotection = \"walls\"\nwalls = \"../x.json\"")).is_err(), "chemin de murs");
        assert!(Config::parse(&g("walls = \"a.json\"")).is_err(), "murs sans protection walls");
        assert!(Config::parse(&g("object = \"bus\"")).is_err(), "single object: the bed");
        assert!(Config::parse(&g("bunker = \"dzbs_bunker.json\"")).is_err(), "bunker removed: unknown option");
        assert!(Config::parse(&g("bed = [1.0, 2.0, 3.0, 90.0]")).is_ok());
        assert!(Config::parse(&g("wreck_offset = [-5.0, 0.0, 1.0, 90.0]")).is_ok());
        assert!(Config::parse(&g("barrel_offset = [1.0, 0.0, 0.0]")).is_err(), "barrel removed: unknown field");
        assert!(Config::parse(&g("wreck_offset = [0.0, 0.0, 0.0, nan]")).is_err(), "cap non fini");
        assert!(Config::parse(&g("bed = [1.0, 2.0, 3.0, 90.0]\nsign = [1.0, 2.0, 3.0, 90.0]")).is_err(), "lit en double");
    }

    #[test]
    fn admins_and_server_control_validated() -> Result<(), ConfigError> {
        let c = Config::parse(&format!("[admins]\nsteam_ids = [\"76561198000000001\"]\n{BASE}"))?;
        assert!(c.admins.is_admin("76561198000000001"));
        assert!(!c.admins.is_admin("76561198000000002") && !c.admins.is_admin(""));
        assert!(Config::parse(&format!("[admins]\nsteam_ids = [\"123\"]\n{BASE}")).is_err());
        assert_eq!(Config::parse(&format!("[client]\nips = [\"203.0.113.7\", \"dz.example.org\"]\n{BASE}"))?.client.ips.len(), 2);
        for bad_ip in ["203.0.113.7:2302", "", "a b", "x\\\"y"] {
            assert!(Config::parse(&format!("[client]\nips = [{bad_ip:?}]\n{BASE}")).is_err(), "{bad_ip}");
        }
        let srv = |extra: &str| BASE.replacen("profile_dir = \"/p/c\"", &format!("profile_dir = \"/p/c\"\n{extra}"), 1);
        assert!(Config::parse(&srv("server = { dir = \"/srv/c\", command = [\"./DayZServer\", \"-port=2302\"] }"))?.maps[&map("chernarus")].server.is_some());
        assert!(Config::parse(&srv("server = { dir = \"srv/c\", command = [\"./DayZServer\"] }")).is_err(), "dossier relatif");
        assert!(Config::parse(&srv("server = { dir = \"/srv/c\", command = [] }")).is_err(), "commande vide");
        assert!(Config::parse(&srv("server = { dir = \"/srv/c\", command = [\"x\"], log = \"../x\" }")).is_err(), "journal hors dossier");
        assert!(Config::parse(&srv("server = { dir = \"/srv/c\", command = [\"./bash\"] }")).is_err(), "not the DayZ server");
        assert!(Config::parse(&srv("server = { dir = \"/srv/c\", command = [\"/opt/dayz/DayZServer\"] }")).is_ok());
        Ok(())
    }

    #[test]
    fn missile_off_by_default_and_bounded() -> Result<(), ConfigError> {
        let c = Config::parse(BASE)?;
        assert!(!c.missile.enabled && c.missile.countdown_secs == 20 && c.missile.reload_secs == 300);
        assert!(Config::parse(&format!("[missile]\nenabled = true\n{BASE}"))?.missile.enabled);
        assert!(Config::parse(&format!("[missile]\ncountdown_secs = 1\n{BASE}")).is_err());
        assert!(Config::parse(&format!("[missile]\nreload_secs = 5\n{BASE}")).is_err());
        assert!(Config::parse(&format!("[missile]\nspeed = 3\n{BASE}")).is_err(), "unknown key");
        Ok(())
    }

    #[test]
    fn missile_sites_far_from_gates() -> Result<(), ConfigError> {
        let base = Config::parse(BASE)?;
        let g = base.gates.first().expect("BASE has a gate").clone();
        let site = |dx: f32, name: &str| {
            format!(
                "{BASE}\n[[missile.sites]]\nmap = \"{}\"\nname = \"{name}\"\nposition = [{}, 0.0, {}]\n",
                g.map,
                g.position[0] + dx,
                g.position[2]
            )
        };
        assert_eq!(Config::parse(&site(800.0, "North base"))?.missile.sites.len(), 1);
        let e = Config::parse(&site(100.0, "Too close")).unwrap_err().to_string();
        assert!(e.contains("travel zones"), "{e}");
        assert!(Config::parse(&site(800.0, "a\\\"b")).is_err(), "quote in name");
        let two = format!("{}\n[[missile.sites]]\nmap = \"{}\"\nname = \"x\"\nposition = [0.0, 0.0, 0.0]\n", site(800.0, "A"), g.map);
        assert!(Config::parse(&two).is_err(), "one site per map");
        Ok(())
    }

    #[test]
    fn dayz_server_executable_names() {
        for ok in ["./DayZServer", "DayZServer_x64", r"C:\DayZ\DayZServer_x64.exe", "/srv/d/dayzserver.exe"] {
            assert!(is_dayz_server_exe(ok), "{ok}");
        }
        for bad in ["./DayZ", "DayZServer.sh", r"C:\DayZServer\start.bat", "", "/srv/DayZServer/"] {
            assert!(!is_dayz_server_exe(bad), "{bad}");
        }
    }

    #[test]
    fn versioned_example_valid() -> Result<(), ConfigError> {
        let c = Config::parse(include_str!("../../../config.example.toml"))?;
        assert!(c.relay.is_some() && c.gates.iter().all(|g| g.bed.is_some()));
        Ok(())
    }

    #[test]
    fn player_files_valid_and_defaults() -> Result<(), ConfigError> {
        let pf = |t: &str| Config::parse(&format!("{BASE}\n[[player_files]]\n{t}\n"));
        let c = pf("root = \"profile\"\npath = \"ExpansionMod/Quests/PlayerData/{uid_trim}.json\"")?;
        let e = &c.player_files[0];
        assert!(e.root == PlayerFileRoot::Profile && e.required && !e.soft && !e.is_soft());
        assert!(pf("root = \"storage\"\npath = \"inedia/*/playerstorage/{uid_trim}.bin\"\nsoft = true")?.player_files[0].is_soft());
        assert!(pf("root = \"terje\"\npath = \"x/{uid}.dat\"\nrequired = false")?.player_files[0].is_soft());
        assert!(pf("root = \"profile\"\npath = \"a/*/b/pre_{uid}.json\"").is_ok());
        Ok(())
    }

    #[test]
    fn player_files_strict_refusals() {
        let pf = |t: &str| Config::parse(&format!("{BASE}\n[[player_files]]\n{t}\n"));
        for path in [
            "x/y.json", "x/{uid}/{uid}", "{uid}{uid_trim}", "x/{uid}{uid}", "../{uid}", "/abs/{uid}", "a/../{uid}", "a//{uid}", "{uid}/x.json",
            "**/{uid}", "a/**/{uid}", "*/*{uid}", "a/b*/{uid}", "a\\\\{uid}", ".h/{uid}", "a/.{uid}", "a/{UID}", "a/{uid}/", "", "a/b/c/d/{uid}", "a/{ uid }", "a/$x/{uid}", "a/{uid}.js on",
        ] {
            assert!(pf(&format!("root = \"profile\"\npath = {path:?}")).is_err(), "{path:?} should have been refused");
        }
        assert!(pf("root = \"autre\"\npath = \"a/{uid}\"").is_err(), "racine inconnue");
        assert!(pf("root = \"profile\"\npath = \"a/{uid}\"\nextra = 1").is_err(), "unknown key");
        assert!(pf("root = \"profile\"").is_err(), "path absent");
    }

    #[test]
    fn refuses_non_finite_position() {
        assert!(Config::parse(&BASE.replace("[1.0, 2.0, 3.0]", "[nan, 2.0, 3.0]")).is_err());
    }

    const MINI: &str = r#"
[cluster]
root = "/srv/dev"
mod = "@Test"

[maps.chernarus]
hub = true
mission = "dayzOffline.chernarusplus"
port = 2302

[maps.livonia]
mission = "dayzOffline.enoch"
port = 2402
storage_dir = "/ailleurs/storage_9"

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
"#;

    #[test]
    fn root_derives_server_paths_and_command() {
        let c = Config::parse(MINI).unwrap();
        let m = &c.maps[&map("chernarus")];
        assert_eq!(m.mission_dir, PathBuf::from("/srv/dev/chernarus/mpmissions/dayzOffline.chernarusplus"));
        assert_eq!(m.storage_dir, m.mission_dir.join("storage_1"));
        assert_eq!(m.profile_dir, PathBuf::from("/srv/dev/chernarus/profiles"));
        assert_eq!(m.address.as_deref(), Some("127.0.0.1"));
        let sc = m.server.as_ref().unwrap();
        assert_eq!(sc.dir, PathBuf::from("/srv/dev/chernarus"));
        assert!(sc.command.contains(&"-port=2302".to_string()) && sc.command.contains(&"-mod=@Test".to_string()));
    }

    #[test]
    fn explicit_value_wins() {
        let c = Config::parse(MINI).unwrap();
        assert_eq!(c.maps[&map("livonia")].storage_dir, PathBuf::from("/ailleurs/storage_9"));
    }

    #[test]
    fn root_requires_mission_and_port() {
        let sans_mission = MINI.replace("mission = \"dayzOffline.enoch\"\n", "");
        assert!(Config::parse(&sans_mission).is_err());
        let sans_port = MINI.replace("port = 2402\n", "");
        assert!(Config::parse(&sans_port).is_err());
        let evasion = MINI.replace("dayzOffline.enoch", "../x");
        assert!(Config::parse(&evasion).is_err());
    }

    #[test]
    fn rsync_local_or_remote() {
        assert!(rsync_is_remote("root@10.8.0.2:/srv/x/") && rsync_is_remote("hote:"));
        assert!(!rsync_is_remote("/srv/x/") && !rsync_is_remote("./a:b/") && !rsync_is_remote(":x"));
        assert_eq!(rsync_ssh_cmd(&[], "/srv/x/"), None);
        assert!(rsync_ssh_cmd(&[], "u@h:").unwrap().contains("BatchMode=yes"));
        assert_eq!(rsync_ssh_cmd(&["ssh".into(), "-p2222".into()], "u@h:").unwrap(), "ssh -p2222");
    }
}
