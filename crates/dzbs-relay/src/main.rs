//! dzbs-relay: transfer coordinator (Raspberry Pi).

mod admin;
mod audit;
mod backup;
mod engine;
mod ftp;
mod ftpsync;
mod cfgedit;
mod hostedit;
mod journal;
mod link;
mod mods;
mod resolve;
mod route;
mod web;

#[cfg(test)]
mod bot_tests;
#[cfg(test)]
mod engine_tests;

use anyhow::Context;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser)]
#[command(name = "dzbs-relay", about = "Relay de transfert de joueurs DZBridgeSystem")]
struct Cli {
    /// TOML configuration file.
    #[arg(long)]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Runs the transfer loop (service).
    Run,
    /// Lists the transfers in progress and the conflicts.
    List,
    /// Trip history from the journal (append-only): one trip, or the most recent events.
    Events {
        /// Only this trip (tid column of `list`).
        #[arg(long)]
        tid: Option<String>,
        /// Number of most recent events shown.
        #[arg(long, default_value_t = 30)]
        last: u32,
    },
    /// Read-only audit: residence and open trips of every known player against each map's
    /// players.db. Writes nothing; exit code 1 if a discrepancy is found.
    Audit,
    /// Resolves a conflicted transfer (checks the data before acting).
    Resolve {
        /// Transfer identifier (tid column of `list`).
        tid: String,
        /// The player keeps the character of the departure map.
        #[arg(long, conflicts_with = "keep_target")]
        keep_source: bool,
        /// The source row was archived and removed: the player keeps the target's character.
        #[arg(long, conflicts_with = "restore_source")]
        keep_target: bool,
        /// The character is on no map: write the journal snapshot back to the source
        /// (dry run without --write).
        #[arg(long, conflicts_with = "keep_source")]
        restore_source: bool,
        /// With --restore-source: actually write (otherwise only check and report).
        #[arg(long, requires = "restore_source")]
        write: bool,
    },
    /// Drives a map's DayZ server: status | start | stop (same rule as in game:
    /// stop refused during a transfer touching the map).
    Server {
        /// Map identifier (e.g. chernarus).
        map: String,
        #[arg(value_parser = ["status", "start", "stop"])]
        action: String,
    },
    /// Pi mods: `sync` copies Mods/ and Keys/ to the host, then links them into each instance
    /// and sets `-mod=` (Mods.list). Dry run without `--write`. Takes effect on next start.
    Mods {
        #[arg(value_parser = ["sync"])]
        action: String,
        #[arg(long)]
        write: bool,
    },
    /// Server configuration kept on the Pi: `sync` applies hostname and TimeLogin to the
    /// Pi's copy, then pushes it to each host (never storage_* nor players.db). Dry run
    /// without `--write`. Takes effect on each server's next start.
    Config {
        #[arg(value_parser = ["sync"])]
        action: String,
        #[arg(long)]
        write: bool,
    },
    /// Admin dashboard (globe + commands), on 127.0.0.1 only: reach it through
    /// an SSH tunnel, e.g. `ssh -L 8080:127.0.0.1:8080 root@pi` then http://localhost:8080.
    Web {
        #[arg(long, default_value = "127.0.0.1:8080")]
        listen: std::net::SocketAddr,
    },
    /// Consistent hot copy of the journal (VACUUM INTO, integrity_check, rotation). Folder:
    /// `--to`, otherwise `[relay] backup_dir`. With `backup_rsync_dest` (without `--to`), also sends the copy.
    Backup {
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Host link: `host <id> transport <ssh|ftp>` or `host <id> address <user@host|ftps://host>`. FTP = rented hosting (mods, keys and
    /// administration only, no travel). Only edits the `transport` line of
    /// `[hosts.<id>]`; dry run without `--write`; timestamped backup of the config.
    Host {
        /// Host identifier (`[hosts.<id>]`).
        id: String,
        #[arg(value_parser = ["transport", "address"])]
        what: String,
        /// `transport`: ssh or ftp. `address`: `user@host` (SSH) or `ftps://host[:port]` (FTP).
        value: String,
        #[arg(long)]
        write: bool,
    },
    /// `game sync`: computes each map's server.json and TimeLogin from THIS config (the Pi's)
    /// and writes them on its machine. Dry run without `--write`. Effective at the next start.
    Game {
        #[arg(value_parser = ["sync"])]
        action: String,
        #[arg(long)]
        write: bool,
    },
    /// Whole cluster: `restart` (stop every map, waiting for each save, then start them) or
    /// `update` (mods sync, game sync, then restart). Refused while a transfer is in progress.
    /// Without `--write`: only the plan.
    Cluster {
        #[arg(value_parser = ["restart", "update"])]
        action: String,
        #[arg(long)]
        write: bool,
    },
    /// Settings panel: `set key=value…` (whitelisted keys, see cfgedit) or `set --undo`
    /// (restores config.prev.toml). Validated before writing; dry run without `--write`.
    Set {
        pairs: Vec<String>,
        #[arg(long)]
        undo: bool,
        #[arg(long)]
        write: bool,
    },
    /// Shows a player's residence map; `--set <map>` sets it (conflict resolution).
    /// The other map's players.db row stays in place, inert: the player is no longer admitted there.
    Home {
        /// Player UID (as in players.db).
        uid: String,
        /// Residence map to set.
        #[arg(long)]
        set: Option<String>,
        /// Forgets the residence and removes the markers (player treated as new).
        #[arg(long, conflicts_with = "set")]
        forget: bool,
    },
}

fn now() -> anyhow::Result<i64> {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).context("system clock before 1970")?.as_secs();
    i64::try_from(s).context("horloge hors limites")
}

/// How long `server <map> stop` waits for the DayZ server to save and quit.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let cli = Cli::parse();
    // Config editing: neither journal nor already-loaded config (it may be the one to repair).
    if let Cmd::Host { id, what, value, write } = &cli.cmd {
        for l in hostedit::run(&cli.config, id, what, value, *write, u64::try_from(now()?).unwrap_or_default())? {
            println!("{l}");
        }
        return Ok(());
    }
    if let Cmd::Set { pairs, undo, write } = &cli.cmd {
        for l in cfgedit::run(&cli.config, pairs, *undo, *write, u64::try_from(now()?).unwrap_or_default())? {
            println!("{l}");
        }
        return Ok(());
    }
    let config = dzbs_core::config::Config::load(&cli.config).with_context(|| format!("config {}", cli.config.display()))?;
    let relay = config.relay.clone().context("section [relay] absente de la config")?;
    let journal = journal::Journal::open(&relay.journal_path).with_context(|| format!("journal {}", relay.journal_path.display()))?;
    match cli.cmd {
        Cmd::Host { .. } | Cmd::Set { .. } => Ok(()), // handled above
        Cmd::List => {
            // The TTL is never applied by the mod: a lock ignored while the relay is still writing
            // would allow two playable copies. It only serves here to flag a relay that no longer
            // renews (stopped, or node unreachable): restart `run`, or `resolve` a conflict.
            let t_now = now()?;
            for t in journal.live()? {
                let expired = match t.lock_expires_at {
                    Some(x) if x < t_now => format!("  [lock not renewed for {} s: relay stopped or node unreachable]", t_now - x),
                    _ => String::new(),
                };
                println!(
                    "{}  {}  {} -> {}  {:?}{}{}",
                    t.tid,
                    t.uid,
                    t.source,
                    t.target,
                    t.state,
                    t.fail_reason.map(|r| format!(" ({r:?})")).unwrap_or_default(),
                    expired
                );
            }
            if let Some(dir) = &relay.backup_dir {
                let limit = i64::try_from(relay.backup_every_hours.saturating_mul(7200)).unwrap_or(i64::MAX);
                match backup::latest(dir, t_now) {
                    Ok(Some((p, age))) if age > limit => println!("WARNING: last journal backup too old ({}, {})", backup::age_text(age), p.display()),
                    Ok(Some((p, age))) => println!("last journal backup: {} ago ({})", backup::age_text(age), p.display()),
                    Ok(None) => println!("WARNING: no journal backup in {}", dir.display()),
                    Err(e) => println!("WARNING: unreadable backups: {e:#}"),
                }
            }
            Ok(())
        }
        Cmd::Backup { to } => {
            let dir = to.clone().or_else(|| relay.backup_dir.clone()).context("no folder: --to or [relay] backup_dir")?;
            drop(journal);
            let f = backup::run(&relay.journal_path, &dir, relay.backup_keep, now()?)?;
            println!("backup: {}", f.display());
            if let (None, Some(dest)) = (&to, &relay.backup_rsync_dest) {
                backup::rsync(&f, dest, &relay.backup_rsync_ssh)?;
                println!("sent to {dest}");
            }
            Ok(())
        }
        Cmd::Events { tid, last } => {
            let tid = tid.map(|t| dzbs_core::Tid::new(&t)).transpose().map_err(|e| anyhow::anyhow!("tid: {e}"))?;
            for e in journal.events(tid.as_ref(), last)? {
                println!("{}  {}  {} -> {}  {}", e.at, e.tid, e.from.as_deref().unwrap_or("-"), e.to, e.detail);
            }
            Ok(())
        }
        Cmd::Audit => {
            let mut link = nodes(&config, &relay);
            let maps: Vec<dzbs_core::MapId> = config.maps.keys().cloned().collect();
            let rep = audit::run(&journal, &mut link, &maps)?;
            for (t, found) in &rep.in_transit {
                let found: Vec<String> = found.iter().map(ToString::to_string).collect();
                println!("IN-TRANSIT {}  {}  {} -> {}  {:?}  on [{}]", t.uid, t.tid, t.source, t.target, t.state, found.join(", "));
            }
            for f in &rep.findings {
                println!("{f}");
            }
            println!("{} players checked, {} in transit, {} discrepancies", rep.checked, rep.in_transit.len(), rep.findings.len());
            anyhow::ensure!(rep.findings.is_empty(), "{} discrepancies: see above", rep.findings.len());
            Ok(())
        }
        Cmd::Resolve { tid, keep_source, keep_target, restore_source, write } => {
            anyhow::ensure!(keep_source || keep_target || restore_source, "specify --keep-source, --keep-target or --restore-source");
            let mut journal = journal;
            let tid = dzbs_core::Tid::new(&tid).map_err(|e| anyhow::anyhow!("tid: {e}"))?;
            let mut link = nodes(&config, &relay);
            let msg = if restore_source {
                resolve::restore_source(&mut journal, &mut link, &config.maps.keys().cloned().collect::<Vec<_>>(), &tid, now()?, write)?
            } else if keep_target {
                resolve::keep_target(&mut journal, &mut link, &tid, now()?)?
            } else {
                resolve::keep_source(&mut journal, &mut link, &tid, now()?)?
            };
            println!("{msg}");
            Ok(())
        }
        Cmd::Home { uid, set, forget } => {
            let mut journal = journal;
            let uid = dzbs_core::Uid::new(&uid).map_err(|e| anyhow::anyhow!("uid: {e}"))?;
            if forget {
                use link::NodeLink;
                anyhow::ensure!(!journal.live()?.iter().any(|t| t.uid == uid), "transfer in progress for this player: resolve it first");
                let mut link = nodes(&config, &relay);
                let maps = config.maps.keys().filter(|m| !config.is_ftp_map(m)).cloned().collect();
                match link.call(None, None, dzbs_core::protocol::Op::ForgetHome { uid: uid.clone(), maps }) {
                    Ok(dzbs_core::protocol::Reply::Done { .. }) => {}
                    other => anyhow::bail!("markers not removed, journal unchanged: {other:?}"),
                }
                let gone = journal.forget_home(&uid, now()?, "admin")?;
                println!("{uid}: markers removed, residence {}", if gone { "forgotten" } else { "already absent" });
                return Ok(());
            }
            if let Some(map) = set {
                let map = dzbs_core::MapId::new(&map).map_err(|e| anyhow::anyhow!("map: {e}"))?;
                anyhow::ensure!(config.maps.contains_key(&map), "map {map} absente de la config");
                anyhow::ensure!(!config.is_ftp_map(&map), "map {map}: FTP host, the residence cannot be set there (travel requires an SSH host)");
                anyhow::ensure!(!journal.live()?.iter().any(|t| t.uid == uid), "transfer in progress for this player: resolve it first");
                journal.set_home(&uid, Some(&map), now()?, "set by the admin")?;
                println!("residence set: {map} (published by the relay on the next tick)");
            }
            match journal.home(&uid)? {
                None => println!("{uid}: no residence"),
                Some(h) => println!(
                    "{uid}: {} (rev. {}, {})",
                    h.map.map_or_else(|| "CONFLIT".into(), |m| m.to_string()),
                    h.rev,
                    if h.published { "published" } else { "to publish" }
                ),
            }
            Ok(())
        }
        Cmd::Mods { action: _, write } => {
            use dzbs_core::protocol::{Op, Reply};
            use link::NodeLink;
            let m = config.mods.as_ref().ok_or_else(|| anyhow::anyhow!("no [mods] section in the config"))?;
            let p = mods::plan(&m.pi_dir)?;
            for w in &p.warnings {
                println!("warning: {w}");
            }
            println!("mods loaded: {}", if p.mods.is_empty() { "none".to_owned() } else { p.mods.join(";") });
            println!("keys: {}", p.keys.len());
            for (host, hc) in config.ftp_hosts() {
                let rep = ftpsync::sync_mods(hc, &m.pi_dir, write).map_err(|e| anyhow::anyhow!("[{host}] FTP: {e}"))?;
                println!("[{host}] FTP{}: {} upload(s), {} deletion(s), {} unchanged", if write { "" } else { " (dry run)" }, if write { rep.uploaded } else { rep.lines.iter().filter(|l| l.starts_with("new") || l.starts_with("updated")).count() }, if write { rep.deleted } else { rep.lines.iter().filter(|l| l.starts_with("deleted")).count() }, rep.unchanged);
                for l in rep.lines.iter().take(20) {
                    println!("  {l}");
                }
                if rep.lines.len() > 20 {
                    println!("  …");
                }
                anyhow::ensure!(rep.errors.is_empty(), "[{host}] FTP: {}", rep.errors.join("; "));
                println!("[{host}] FTP: to set in the host's control panel (the rented server does not read our config):");
                println!("  -mod={}", p.mods.join(";"));
            }
            for host in config.host_commands().into_keys() {
                let hm = config.mods_for(&host).ok_or_else(|| anyhow::anyhow!("no [mods] section in the config"))?;
                let changes = mods::rsync(&hm, write).map_err(|e| anyhow::anyhow!("[{host}] {e}"))?;
                println!("[{host}] copy{}: {} change(s)", if write { "" } else { " (dry run)" }, changes.len());
                for c in changes.iter().take(20) {
                    println!("  {c}");
                }
                if changes.len() > 20 {
                    println!("  …");
                }
            }
            if config.host_commands().is_empty() {
                println!("instances: no SSH host (nothing to link)");
                println!("{}", if write { "Done." } else { "Dry run: rerun with --write to apply." });
                return Ok(());
            }
            let mut link = nodes(&config, &relay);
            match link.call(None, None, Op::Mods { mods: p.mods, keys: p.keys, write }) {
                Ok(Reply::Mods { actions }) if actions.is_empty() => println!("instances: already up to date"),
                Ok(Reply::Mods { actions }) => actions.iter().for_each(|a| println!("{a}")),
                other => anyhow::bail!("node: failed: {other:?}"),
            }
            println!("{}", if write { "Done. Takes effect on each server's next start." } else { "Dry run: rerun with --write to apply." });
            Ok(())
        }
        Cmd::Config { action: _, write } => {
            let (units, warnings) = admin::plan(&config)?;
            for w in &warnings {
                println!("warning: {w}");
            }
            let stamp = u64::try_from(now()?).unwrap_or_default();
            for l in admin::prepare(&config, write, stamp)? {
                println!("Pi: {l}{}", if write { "" } else { " (dry run)" });
            }
            for u in &units {
                let a = config.admin_for(&u.host).context("[admin] absente")?;
                if let Some(hc) = config.hosts.get(&u.host).filter(|h| h.transport == dzbs_core::config::Transport::Ftp) {
                    let rep = ftpsync::sync_admin(hc, &a, &u.dir, write).map_err(|e| anyhow::anyhow!("[{}] {} (FTP): {e}", u.host, u.dir))?;
                    let maps: Vec<&str> = u.maps.iter().map(|m| m.as_str()).collect();
                    println!("[{}] {}/ ({}) FTP: {} change(s){}", u.host, u.dir, maps.join(", "), rep.lines.iter().filter(|l| !l.starts_with("attention")).count(), if write { "" } else { " (dry run)" });
                    for c in rep.lines.iter().take(20) {
                        println!("  {c}");
                    }
                    if rep.lines.len() > 20 {
                        println!("  …");
                    }
                    anyhow::ensure!(rep.errors.is_empty(), "[{}] {} (FTP): {}", u.host, u.dir, rep.errors.join("; "));
                    continue;
                }
                let changes = admin::rsync(&a, &u.dir, write).map_err(|e| anyhow::anyhow!("[{}] {}: {e}", u.host, u.dir))?;
                let maps: Vec<&str> = u.maps.iter().map(|m| m.as_str()).collect();
                println!("[{}] {}/ ({}): {} change(s){}", u.host, u.dir, maps.join(", "), changes.len(), if write { "" } else { " (dry run)" });
                for c in changes.iter().take(20) {
                    println!("  {c}");
                }
                if changes.len() > 20 {
                    println!("  …");
                }
            }
            println!("{}", if write { "Done. Takes effect on each server's next start." } else { "Dry run: rerun with --write to apply." });
            Ok(())
        }
        Cmd::Server { map, action } => {
            use dzbs_core::protocol::{Op, Reply, ServerAction};
            use link::NodeLink;
            let map = dzbs_core::MapId::new(&map).map_err(|e| anyhow::anyhow!("map: {e}"))?;
            anyhow::ensure!(config.maps.get(&map).is_some_and(|m| m.server.is_some()), "map {map}: missing or without [server]");
            anyhow::ensure!(!config.is_ftp_map(&map), "map {map}: FTP host, server cannot be driven (SSH host required)");
            let action = match action.as_str() {
                "start" => ServerAction::Start,
                "stop" => ServerAction::Stop,
                _ => ServerAction::Status,
            };
            if action == ServerAction::Stop {
                let busy = journal.live()?.iter().filter(|t| t.source == map || t.target == map).count();
                anyhow::ensure!(busy == 0, "{busy} transfer(s) in progress on {map}: retry afterwards");
            }
            let mut link = nodes(&config, &relay);
            let mut reply = link.call(None, None, Op::Server { map: map.clone(), action });
            // A stop only sends the close request: DayZ saves, then quits a few seconds later.
            // Wait for the exit so that "stopped" is true, without ever forcing it.
            if action == ServerAction::Stop {
                let until = std::time::Instant::now() + STOP_WAIT;
                while matches!(&reply, Ok(Reply::Server { pids }) if !pids.is_empty()) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    reply = link.call(None, None, Op::Server { map: map.clone(), action: ServerAction::Status });
                }
            }
            match reply {
                Ok(Reply::Server { pids }) if pids.is_empty() => println!("{map}: stopped"),
                Ok(Reply::Server { pids }) if action == ServerAction::Stop => {
                    println!("{map}: still stopping after {} s (PID {pids:?}): check again with status", STOP_WAIT.as_secs())
                }
                Ok(Reply::Server { pids }) => println!("{map}: running (PID {pids:?})"),
                other => anyhow::bail!("{map}: failed: {other:?}"),
            }
            Ok(())
        }
        Cmd::Cluster { action, write } => {
            let maps: Vec<String> = config.maps.iter().filter(|(id, m)| m.server.is_some() && !config.is_ftp_map(id)).map(|(id, _)| id.to_string()).collect();
            let busy = journal.live()?.len();
            anyhow::ensure!(busy == 0, "{busy} transfer(s) in progress: retry afterwards");
            drop(journal);
            let mut steps: Vec<Vec<String>> = Vec::new();
            if action == "update" {
                steps.push(vec!["mods".into(), "sync".into(), "--write".into()]);
                steps.push(vec!["game".into(), "sync".into(), "--write".into()]);
            }
            steps.extend(maps.iter().map(|m| vec!["server".into(), m.clone(), "stop".into()]));
            steps.extend(maps.iter().map(|m| vec!["server".into(), m.clone(), "start".into()]));
            if !write {
                steps.iter().for_each(|st| println!("plan: dzbs {}", st.join(" ")));
                println!("Dry run: rerun with --write to apply.");
                return Ok(());
            }
            let exe = std::env::current_exe()?;
            for st in &steps {
                println!("$ dzbs {}", st.join(" "));
                let out = std::process::Command::new(&exe).arg("--config").arg(&cli.config).args(st).output()?;
                print!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                // A failed stop must not lead to a start on top of a running server: stop here.
                anyhow::ensure!(out.status.success(), "step failed, cluster {action} stopped here");
            }
            println!("Cluster {action}: done.");
            Ok(())
        }
        Cmd::Game { action: _, write } => {
            use dzbs_core::protocol::{Op, Reply};
            use link::NodeLink;
            drop(journal);
            let mut link = nodes(&config, &relay);
            let mut failed = 0;
            for (id, m) in &config.maps {
                if m.server.is_none() || config.is_ftp_map(id) {
                    continue;
                }
                let data = match dzbs_node::gamecfg::render(&config, id) {
                    Ok(d) => String::from_utf8_lossy(&d).into_owned(),
                    Err(e) => {
                        println!("{id}: {e}");
                        failed += 1;
                        continue;
                    }
                };
                match link.call(None, None, Op::Game { map: id.clone(), server_json: data, time_login: config.login_secs(id), write }) {
                    Ok(Reply::Game { actions }) if actions.is_empty() => println!("{id}: up to date"),
                    Ok(Reply::Game { actions }) => actions.iter().for_each(|a| println!("{a}")),
                    other => {
                        println!("{id}: failed: {other:?}");
                        failed += 1;
                    }
                }
            }
            println!("{}", if write { "Done. Takes effect on each server's next start." } else { "Dry run: rerun with --write to apply." });
            anyhow::ensure!(failed == 0, "{failed} map(s) not updated");
            Ok(())
        }
        Cmd::Web { listen } => {
            drop(journal);
            let link = nodes(&config, &relay);
            web::run(config, cli.config.clone(), listen, link)
        }
        Cmd::Run => {
            let link = nodes(&config, &relay);
            let mut eng = engine::Engine::new(journal, config.without_ftp_maps(), link, Box::new(engine::random_tid));
            let period = Duration::from_millis(relay.poll_interval_ms);
            tracing::info!("relay started");
            let mut auto = AutoBackup::default();
            loop {
                auto.step(&relay, now()?);
                if let Err(e) = eng.tick(now()?) {
                    // Journal error: local state uncertain, we stop (systemd restarts, clean recovery).
                    tracing::error!(%e, "journal error: stopping");
                    return Err(e.into());
                }
                std::thread::sleep(period);
            }
        }
    }
}

/// One SSH link per host (connection on first request), routed by map.
fn nodes(config: &dzbs_core::config::Config, relay: &dzbs_core::config::RelayConfig) -> route::Router<link::SshLink> {
    let t = Duration::from_secs(relay.node_timeout_secs);
    let ct = Duration::from_secs(relay.connect_timeout_secs);
    let links = config.host_commands().into_iter().map(|(h, c)| (h, link::SshLink::new(c, t).with_connect_timeout(ct))).collect();
    let map_host = config.maps.keys().filter(|m| !config.is_ftp_map(m)).map(|m| (m.clone(), config.host_of(m))).collect();
    route::Router::new(links, map_host)
}

/// Automatic journal backup: checked once a minute, never fatal.
/// The rsync runs in a thread (a mute host must not freeze transfers).
#[derive(Default)]
struct AutoBackup {
    next_check: i64,
    sender: Option<std::thread::JoinHandle<()>>,
}

impl AutoBackup {
    fn step(&mut self, relay: &dzbs_core::config::RelayConfig, t: i64) {
        let Some(dir) = &relay.backup_dir else { return };
        if t < self.next_check {
            return;
        }
        self.next_check = t + 60;
        let every = i64::try_from(relay.backup_every_hours.saturating_mul(3600)).unwrap_or(i64::MAX);
        let due = match backup::latest(dir, t) {
            Ok(Some((_, age))) => age >= every,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(%e, "sauvegardes illisibles");
                self.next_check = t + 600;
                return;
            }
        };
        if !due {
            return;
        }
        match backup::run(&relay.journal_path, dir, relay.backup_keep, t) {
            Ok(f) => {
                tracing::info!(file = %f.display(), "journal backed up");
                if let Some(dest) = relay.backup_rsync_dest.clone() {
                    if self.sender.as_ref().is_some_and(|h| !h.is_finished()) {
                        tracing::warn!("previous rsync still running: copy not sent");
                        return;
                    }
                    let ssh = relay.backup_rsync_ssh.clone();
                    self.sender = Some(std::thread::spawn(move || match backup::rsync(&f, &dest, &ssh) {
                        Ok(()) => tracing::info!("backup sent off the Pi"),
                        Err(e) => tracing::warn!(%e, "backup upload failed"),
                    }));
                }
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "journal backup failed");
                self.next_check = t + 600;
            }
        }
    }
}
