//! Control of a map's DayZ server: status, start, clean stop.
//!
//! Linux: the server is recognised in `/proc` by its working folder AND its executable name,
//! without a PID file: a server launched by hand is seen too, and a PID reused by another
//! program is never mistaken for it. Launch without a shell (`setsid --fork`): the server
//! outlives the node and is not its child (no zombie process).

use dzbs_core::config::ServerControl;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{0}")]
    Failed(String),
}

fn io(what: impl std::fmt::Display) -> impl FnOnce(std::io::Error) -> ServerError {
    let w = what.to_string();
    move |e| ServerError::Io(w, e)
}

/// Expected executable (links resolved) and instance folder (links resolved).
pub(crate) fn identity(ctl: &ServerControl) -> Result<(PathBuf, PathBuf), ServerError> {
    let dir = ctl.dir.canonicalize().map_err(|e| ServerError::Failed(format!("server.dir {}: {e} (wrong instance folder?)", ctl.dir.display())))?;
    if !dir.is_dir() {
        return Err(ServerError::Failed(format!("server.dir {}: not a folder", dir.display())));
    }
    let first = ctl.command.first().ok_or_else(|| ServerError::Failed("server.command empty".into()))?;
    let p = Path::new(first);
    let full = if p.is_absolute() { p.to_path_buf() } else { dir.join(p) };
    let exe = full
        .canonicalize()
        .map_err(|e| ServerError::Failed(format!("DayZ server not found at {}: {e} (expected DayZServer or DayZServer_x64.exe)", full.display())))?;
    if !exe.is_file() {
        return Err(ServerError::Failed(format!("{}: not a file (expected the DayZ server executable)", exe.display())));
    }
    Ok((exe, dir))
}

/// Server processes under `proc_root` (`/proc` in production).
#[cfg(unix)]
pub fn find_in(proc_root: &Path, ctl: &ServerControl) -> Result<Vec<u32>, ServerError> {
    let (exe, dir) = identity(ctl)?;
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
    let mut pids = Vec::new();
    for ent in fs::read_dir(proc_root).map_err(io(proc_root.display()))?.flatten() {
        let Some(pid) = ent.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        // Process of another user or already finished: unreadable, ignored.
        let (Ok(e), Ok(c)) = (fs::read_link(ent.path().join("exe")), fs::read_link(ent.path().join("cwd"))) else {
            continue;
        };
        // Binary replaced while the server runs (update): "<name> (deleted)".
        let same_exe = e == exe || e.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == format!("{name} (deleted)"));
        if c == dir && same_exe {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    Ok(pids)
}

#[cfg(unix)]
pub fn find(ctl: &ServerControl) -> Result<Vec<u32>, ServerError> {
    find_in(Path::new("/proc"), ctl)
}

/// Windows: no `/proc`. Process list via PowerShell (`Get-CimInstance Win32_Process`,
/// CSV output, no user text in the command). Limit: a process's working folder
/// is not readable without the Win32 API; so we compare the executable's FULL PATH.
/// Two instances sharing the same .exe are indistinguishable: only one instance per
/// distinct executable (copy or link of the binary in each instance folder).
#[cfg(windows)]
pub fn find(ctl: &ServerControl) -> Result<Vec<u32>, ServerError> {
    let (exe, _dir) = identity(ctl)?;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("Get-CimInstance Win32_Process | Select-Object ProcessId,ExecutablePath | ConvertTo-Csv -NoTypeInformation")
        .stdin(Stdio::null())
        .output()
        .map_err(io("powershell"))?;
    if !out.status.success() {
        return Err(ServerError::Failed(format!("process list refused ({})", out.status)));
    }
    Ok(pids_from_csv(&String::from_utf8_lossy(&out.stdout), &exe))
}

/// Real arguments of the server's first process under `proc_root` (NUL-separated), `None` if stopped.
#[cfg(unix)]
pub fn cmdline_in(proc_root: &Path, ctl: &ServerControl) -> Result<Option<Vec<String>>, ServerError> {
    for pid in find_in(proc_root, ctl)? {
        let p = proc_root.join(pid.to_string()).join("cmdline");
        // Process gone in the meantime or unreadable: try the next one.
        if let Ok(raw) = fs::read(&p) {
            let args: Vec<String> = raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
            if !args.is_empty() {
                return Ok(Some(args));
            }
        }
    }
    Ok(None)
}

#[cfg(unix)]
pub fn running_cmdline(ctl: &ServerControl) -> Result<Option<Vec<String>>, ServerError> {
    cmdline_in(Path::new("/proc"), ctl)
}

/// Windows: same PowerShell query as `find`, with `CommandLine` added.
#[cfg(windows)]
pub fn running_cmdline(ctl: &ServerControl) -> Result<Option<Vec<String>>, ServerError> {
    let (exe, _dir) = identity(ctl)?;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("Get-CimInstance Win32_Process | Select-Object ProcessId,ExecutablePath,CommandLine | ConvertTo-Csv -NoTypeInformation")
        .stdin(Stdio::null())
        .output()
        .map_err(io("powershell"))?;
    if !out.status.success() {
        return Err(ServerError::Failed(format!("process list refused ({})", out.status)));
    }
    Ok(cmdline_from_csv(&String::from_utf8_lossy(&out.stdout), &exe))
}

/// Fields of a PowerShell CSV line (all quoted, `""` = literal quote).
#[cfg(any(windows, test))]
fn csv_fields(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                cur.push('"');
                it.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Command line (split) of the first process whose `ExecutablePath` is `exe`.
#[cfg(any(windows, test))]
fn cmdline_from_csv(csv: &str, exe: &Path) -> Option<Vec<String>> {
    let want = norm_win(&exe.to_string_lossy());
    csv.lines().find_map(|l| {
        let f = csv_fields(l.trim());
        (f.len() >= 3 && f[0].parse::<u32>().is_ok() && norm_win(&f[1]) == want).then(|| crate::facts::split_cmdline(&f[2])).filter(|a| !a.is_empty())
    })
}

/// Path without the `\\?\` prefix and lowercase (the Windows file system ignores case).
#[cfg(any(windows, test))]
fn norm_win(p: &str) -> String {
    p.trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase()
}

/// PID whose `ExecutablePath` (CSV `"ProcessId","ExecutablePath"`) is exactly `exe`.
#[cfg(any(windows, test))]
fn pids_from_csv(csv: &str, exe: &Path) -> Vec<u32> {
    let want = norm_win(&exe.to_string_lossy());
    let mut pids: Vec<u32> = csv
        .lines()
        .filter_map(|l| {
            let mut f = l.trim().trim_matches('"').splitn(2, "\",\"");
            let pid = f.next()?.parse::<u32>().ok()?;
            let path = f.next()?.trim_end_matches('"');
            (norm_win(path) == want).then_some(pid)
        })
        .collect();
    pids.sort_unstable();
    pids
}

#[cfg(unix)]
fn spawn_detached(ctl: &ServerControl, command: &[String], out: fs::File, err: fs::File) -> Result<(), ServerError> {
    let st = Command::new("setsid")
        .arg("--fork")
        .args(command)
        .current_dir(&ctl.dir)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .status()
        .map_err(io("setsid"))?;
    if !st.success() {
        return Err(ServerError::Failed(format!("launch refused ({st})")));
    }
    Ok(())
}

/// Windows: without a shell, process detached from the SSH session (DETACHED_PROCESS |
/// CREATE_NEW_PROCESS_GROUP). A relative path is resolved from the instance folder
/// (Windows would otherwise resolve it from the node's folder).
#[cfg(windows)]
fn spawn_detached(ctl: &ServerControl, command: &[String], out: fs::File, err: fs::File) -> Result<(), ServerError> {
    use std::os::windows::process::CommandExt;
    let first = command.first().ok_or_else(|| ServerError::Failed("server.command vide".into()))?;
    let p = Path::new(first);
    let exe = if p.is_absolute() { p.to_path_buf() } else { ctl.dir.join(p) };
    Command::new(&exe)
        .args(&command[1..])
        .current_dir(&ctl.dir)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .creation_flags(0x0000_0008 | 0x0000_0200)
        .spawn()
        .map_err(io(exe.display()))?;
    Ok(())
}

/// Starts the server if it is not running. Returns true if it was already running.
pub fn start(ctl: &ServerControl) -> Result<bool, ServerError> {
    if !find(ctl)?.is_empty() {
        return Ok(true);
    }
    let path = ctl.dir.join(&ctl.log);
    let out = OpenOptions::new().create(true).append(true).open(&path).map_err(io(path.display()))?;
    let err = out.try_clone().map_err(io(path.display()))?;
    // `-mod=` completed with the mods deployed from the Pi (`dzbs-mods.list`), if any.
    let command = crate::modsdeploy::with_mods(&ctl.command, &crate::modsdeploy::read_list(&ctl.dir));
    spawn_detached(ctl, &command, out, err)?;
    Ok(false)
}

#[cfg(unix)]
fn term(pid: u32) -> Result<std::process::ExitStatus, ServerError> {
    Command::new("kill").arg("-TERM").arg("--").arg(pid.to_string()).status().map_err(io("kill"))
}

/// Windows: `taskkill /PID` without `/F` (close request, no forced kill).
#[cfg(windows)]
fn term(pid: u32) -> Result<std::process::ExitStatus, ServerError> {
    Command::new("taskkill").arg("/PID").arg(pid.to_string()).status().map_err(io("taskkill"))
}

/// Requests a clean stop (SIGTERM; `taskkill` on Windows). Returns true if the server was already stopped.
pub fn stop(ctl: &ServerControl) -> Result<bool, ServerError> {
    let pids = find(ctl)?;
    for pid in &pids {
        let st = term(*pid)?;
        if !st.success() {
            return Err(ServerError::Failed(format!("stopping process {pid} refused ({st})")));
        }
    }
    Ok(pids.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_windows_exact_match() {
        let csv = "\"ProcessId\",\"ExecutablePath\"\n\"4\",\"\"\n\"100\",\"C:\\DayZ\\chernarus\\DayZServer_x64.exe\"\n\"200\",\"C:\\DayZ\\livonia\\DayZServer_x64.exe\"\n\"300\",\"c:\\dayz\\CHERNARUS\\dayzserver_x64.exe\"\n";
        let exe = Path::new(r"\\?\C:\DayZ\chernarus\DayZServer_x64.exe");
        assert_eq!(pids_from_csv(csv, exe), vec![100, 300]);
    }

    #[test]
    fn csv_windows_command_line() {
        let csv = "\"ProcessId\",\"ExecutablePath\",\"CommandLine\"\n\"100\",\"C:\\DayZ\\DayZServer_x64.exe\",\"\"\"C:\\DayZ\\DayZServer_x64.exe\"\" \"\"-mod=@A;@B\"\" -port=2302\"\n";
        let a = cmdline_from_csv(csv, Path::new(r"C:\DayZ\DayZServer_x64.exe")).unwrap();
        assert_eq!(a[1], "-mod=@A;@B");
        assert_eq!(a.len(), 3);
    }

    #[cfg(unix)]
    mod unix {
    use super::*;
    use crate::playersdb::tests::tmpdir;
    use std::os::unix::fs::symlink;

    fn fake_proc(root: &Path, pid: &str, exe: &Path, cwd: &Path) {
        let p = root.join(pid);
        fs::create_dir_all(&p).unwrap();
        symlink(exe, p.join("exe")).unwrap();
        symlink(cwd, p.join("cwd")).unwrap();
    }

    #[test]
    fn server_recognised_by_folder_and_executable() {
        let d = tmpdir("servers");
        let (inst, other, proc_root) = (d.join("chernarus"), d.join("livonia"), d.join("proc"));
        for x in [&inst, &other, &proc_root] {
            fs::create_dir_all(x).unwrap();
        }
        let bin = d.join("DayZServer_bin");
        fs::write(&bin, b"").unwrap();
        // Each instance has a link to the same binary, as on the dev server.
        symlink(&bin, inst.join("DayZServer")).unwrap();
        let ctl = ServerControl { dir: inst.clone(), command: vec!["./DayZServer".into(), "-port=2302".into()], log: "x.log".into() };
        fake_proc(&proc_root, "100", &bin, &inst); // ours
        fake_proc(&proc_root, "200", &bin, &other); // same binary, other instance
        fake_proc(&proc_root, "300", Path::new("/usr/bin/bash"), &inst); // other program here
        fake_proc(&proc_root, "400", &d.join("DayZServer_bin (deleted)"), &inst); // updated binary
        fs::create_dir_all(proc_root.join("self")).unwrap();
        assert_eq!(find_in(&proc_root, &ctl).unwrap(), vec![100, 400]);
    }
    }
}
