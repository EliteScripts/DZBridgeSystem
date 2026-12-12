//! Link to the node: one persistent `ssh` session (system binary), one request per line.
//! Any anomaly (timeout, cut, invalid reply) kills the session: the outcome of the request
//! is then unknown, and the engine just replays idempotent operations.

use dzbs_core::protocol::{Op, Reply, Request, Response, MAX_LINE, PROTOCOL_VERSION};
use dzbs_core::Tid;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("node session unavailable: {0}")]
    Down(String),
    #[error("no reply from the node within the delay")]
    Timeout,
    #[error("invalid node reply: {0}")]
    Protocol(String),
}

pub trait NodeLink {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError>;
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<std::io::Result<Vec<u8>>>,
}

pub struct SshLink {
    command: Vec<String>,
    timeout: Duration,
    /// First-reply delay of a fresh session (host off: we do not wait `timeout`).
    connect_timeout: Duration,
    session: Option<Session>,
    next_id: u64,
    /// Consecutive failures and the date before which ssh is not relaunched: a failing node
    /// relaunched on every tick triggers the host firewall's connection limit
    /// (e.g. `ufw limit`: 6 per 30 s), which then blocks even a repaired node.
    fails: u32,
    retry_at: Option<Instant>,
}

/// Wait before reconnection no. `fails`: 2, 4, 8, 16, 32 then 60 s.
fn backoff(fails: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(fails.min(6)).min(60))
}

/// Adds right after `ssh` the missing timeout options (argument list, no shell).
pub fn ssh_with_timeouts(command: Vec<String>, connect_secs: u64) -> Vec<String> {
    if command.first().map(String::as_str) != Some("ssh") {
        return command;
    }
    let has = |k: &str| command.iter().any(|a| a.to_ascii_lowercase().contains(&k.to_ascii_lowercase()));
    let mut opts = Vec::new();
    for (k, v) in [("ConnectTimeout", connect_secs.to_string()), ("ServerAliveInterval", "15".into()), ("ServerAliveCountMax", "3".into())] {
        if !has(k) {
            opts.push("-o".to_owned());
            opts.push(format!("{k}={v}"));
        }
    }
    let mut out = Vec::with_capacity(command.len() + opts.len());
    let mut it = command.into_iter();
    out.extend(it.next());
    out.extend(opts);
    out.extend(it);
    out
}

impl SshLink {
    pub fn new(command: Vec<String>, timeout: Duration) -> Self {
        SshLink { command, timeout, connect_timeout: timeout, session: None, next_id: 1, fails: 0, retry_at: None }
    }

    /// Short delay for the first reply of a fresh session; also completes the ssh command
    /// (`ConnectTimeout`, `ServerAlive*`) if the administrator did not set them.
    pub fn with_connect_timeout(mut self, connect: Duration) -> Self {
        self.command = ssh_with_timeouts(std::mem::take(&mut self.command), connect.as_secs());
        self.connect_timeout = connect;
        self
    }

    fn connect(&mut self) -> Result<&mut Session, LinkError> {
        if self.session.is_none() {
            if let Some(t) = self.retry_at {
                let now = Instant::now();
                if now < t {
                    return Err(LinkError::Down(format!("node unreachable, retrying in {} s", (t - now).as_secs() + 1)));
                }
            }
            let (prog, args) = self.command.split_first().ok_or_else(|| LinkError::Down("node_command vide".into()))?;
            let mut child = Command::new(prog)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| LinkError::Down(format!("launch: {e}")))?;
            let stdin = child.stdin.take().ok_or_else(|| LinkError::Down("stdin missing".into()))?;
            let stdout = child.stdout.take().ok_or_else(|| LinkError::Down("stdout missing".into()))?;
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut r = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    let res = Read::take(&mut r, MAX_LINE as u64 + 1).read_until(b'\n', &mut line);
                    let stop = !matches!(res, Ok(n) if n > 0);
                    if tx.send(res.map(|_| line)).is_err() || stop {
                        return;
                    }
                }
            });
            self.session = Some(Session { child, stdin, rx });
        }
        self.session.as_mut().ok_or_else(|| LinkError::Down("session absente".into()))
    }

    fn drop_session(&mut self) {
        if let Some(mut s) = self.session.take() {
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
    }
}

impl Drop for SshLink {
    fn drop(&mut self) {
        self.drop_session();
    }
}

impl NodeLink for SshLink {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = Request { v: PROTOCOL_VERSION, id, tid: tid.cloned(), token, op };
        let mut line = serde_json::to_vec(&req).map_err(|e| LinkError::Protocol(e.to_string()))?;
        line.push(b'\n');
        let timeout = if self.session.is_none() { self.connect_timeout } else { self.timeout };
        let result = (|| {
            let s = self.connect()?;
            s.stdin.write_all(&line).and_then(|_| s.stdin.flush()).map_err(|e| LinkError::Down(format!("write: {e}")))?;
            let raw = match s.rx.recv_timeout(timeout) {
                Ok(Ok(b)) if b.is_empty() => return Err(LinkError::Down("session closed".into())),
                Ok(Ok(b)) if b.len() > MAX_LINE => return Err(LinkError::Protocol("reply too long".into())),
                Ok(Ok(b)) => b,
                Ok(Err(e)) => return Err(LinkError::Down(format!("read: {e}"))),
                Err(RecvTimeoutError::Timeout) => return Err(LinkError::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(LinkError::Down("session closed".into())),
            };
            let resp: Response = serde_json::from_slice(&raw).map_err(|e| LinkError::Protocol(e.to_string()))?;
            if resp.v != PROTOCOL_VERSION || resp.id != id {
                return Err(LinkError::Protocol(format!("reply {} instead of {id}", resp.id)));
            }
            Ok(resp.reply)
        })();
        match &result {
            Ok(_) => {
                self.fails = 0;
                self.retry_at = None;
            }
            Err(_) if self.session.is_some() => {
                self.drop_session();
                self.fails = self.fails.saturating_add(1);
                self.retry_at = Some(Instant::now() + backoff(self.fails));
            }
            Err(_) => {} // refused before connecting: wait in progress, nothing was launched
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_options_added_without_duplicate() {
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let r = ssh_with_timeouts(v(&["ssh", "-T", "h"]), 10);
        assert_eq!(r, v(&["ssh", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-T", "h"]));
        let r = ssh_with_timeouts(v(&["ssh", "-o", "ConnectTimeout=3", "-o", "ServerAliveInterval=5", "h"]), 10);
        assert_eq!(r, v(&["ssh", "-o", "ServerAliveCountMax=3", "-o", "ConnectTimeout=3", "-o", "ServerAliveInterval=5", "h"]));
        assert_eq!(ssh_with_timeouts(v(&["true", "x"]), 10), v(&["true", "x"]));
    }

    #[test]
    fn failing_node_no_reconnection_burst() {
        // The "node" closes immediately (like a node that rejects its config).
        let mut l = SshLink::new(vec!["true".into()], Duration::from_secs(2));
        assert!(matches!(l.call(None, None, Op::Poll), Err(LinkError::Down(_))));
        match l.call(None, None, Op::Poll) {
            Err(LinkError::Down(m)) => assert!(m.contains("retrying in"), "{m}"),
            other => panic!("expected: wait before reconnection, got {other:?}"),
        }
        assert_eq!((backoff(1), backoff(5), backoff(9)), (Duration::from_secs(2), Duration::from_secs(32), Duration::from_secs(60)));
    }
}
