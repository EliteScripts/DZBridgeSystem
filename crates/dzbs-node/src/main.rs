//! dzbs-node: local executor on the machine running the DayZ servers.
//! - `dzbs-node serve --config <file.toml> [--host <id>]`: service, fixed by the SSH ForceCommand
//!   (the command requested by the SSH client is ignored);
//! - `dzbs-node generate --config <file.toml> [--write]`: local admin tool, regenerates for
//!   each map dzbs/server.json (mod) and TimeLogin; dry run without `--write`.
//!   cfgplayerspawnpoints.xml is never touched: the first spawn stays the original one.

use dzbs_node::{gamecfg, globals, serve, servercfg};

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

fn usage() -> ExitCode {
    eprintln!("usage: dzbs-node serve --config <file.toml> [--host <id>]\n        dzbs-node generate --config <file.toml> [--write]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (config_path, spawn, host) = match args.as_slice() {
        [cmd, flag, path] if cmd == "serve" && flag == "--config" => (PathBuf::from(path), None, None),
        [cmd, flag, path, h, id] if cmd == "serve" && flag == "--config" && h == "--host" => (PathBuf::from(path), None, Some(id.clone())),
        [cmd, flag, path] if cmd == "generate" && flag == "--config" => (PathBuf::from(path), Some(false), None),
        [cmd, flag, path, w] if cmd == "generate" && flag == "--config" && w == "--write" => (PathBuf::from(path), Some(true), None),
        _ => return usage(),
    };
    let mut config = match dzbs_core::config::Config::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dzbs-node: {e}");
            return ExitCode::from(1);
        }
    };
    // Several PCs: this node only sees its host's maps (same config across the cluster).
    if let Some(h) = host {
        if let Err(e) = config.only_host(&h) {
            eprintln!("dzbs-node: {e}");
            return ExitCode::from(1);
        }
    }
    if let Some(write) = spawn {
        return spawn_cmd(&config, write);
    }
    let handler = serve::Handler { config, busy: Duration::from_secs(5), settle: Duration::from_secs(3) };
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    match serve::serve(&handler, stdin, stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dzbs-node: I/O: {e}");
            ExitCode::from(1)
        }
    }
}

fn spawn_cmd(config: &dzbs_core::config::Config, write: bool) -> ExitCode {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut ok = true;
    for (id, map) in &config.maps {
        match gamecfg::apply(config, id, map, write) {
            Ok(false) => println!("{id}: server.json up to date"),
            Ok(true) if write => println!("{id}: server.json written"),
            Ok(true) => println!("{id}: server.json to regenerate (rerun with --write)"),
            Err(e) => {
                eprintln!("{id}: ERROR server.json: {e}");
                ok = false;
            }
        }
        let login = config.login_secs(id);
        match globals::apply(map, login, write, stamp) {
            Ok(globals::Outcome::Unchanged) => println!("{id}: TimeLogin = {login} s, up to date"),
            Ok(globals::Outcome::Changed { from, written: false, .. }) => println!("{id}: TimeLogin {from} → {login} s (rerun with --write)"),
            Ok(globals::Outcome::Changed { from, backup, .. }) => {
                println!("{id}: TimeLogin {from} → {login} s written{}", backup.map(|b| format!(", old file saved as {b}")).unwrap_or_default())
            }
            Err(e) => {
                eprintln!("{id}: ERROR TimeLogin: {e}");
                ok = false;
            }
        }
        if let (Some(name), Some(cfg)) = (&config.cluster.hostname, &map.server_cfg) {
            match servercfg::apply(cfg, name, write, stamp) {
                Ok(servercfg::Outcome::Unchanged) => println!("{id}: hostname up to date"),
                Ok(servercfg::Outcome::Changed { from, written: false, .. }) => println!("{id}: hostname {from:?} → {name:?} (rerun with --write)"),
                Ok(servercfg::Outcome::Changed { from, backup, .. }) => {
                    println!("{id}: hostname {from:?} → {name:?} written{}", backup.map(|b| format!(", old file saved as {b}")).unwrap_or_default())
                }
                Err(e) => {
                    eprintln!("{id}: ERROR hostname: {e}");
                    ok = false;
                }
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
