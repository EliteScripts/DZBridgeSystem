//! The map's login timer: `TimeLogin` in `<mission>/db/globals.xml`.
//!
//! The server makes every connecting player wait (`DBWaitLoginTime` state in the RPT) for
//! `TimeLogin` seconds. DZBridgeSystem makes it the travel time: the client connects right
//! away and the relay injects the profile during this countdown.
//! Only the value of the `TimeLogin` line changes; the rest of the file is kept byte for
//! byte. Write: timestamped backup, then atomic replacement.

use crate::fsops::{self, FsError, RelPath};
use dzbs_core::config::MapConfig;

pub const FILE: &str = "db/globals.xml";
const NAME: &str = "name=\"TimeLogin\"";

#[derive(Debug, thiserror::Error)]
pub enum GlobalsError {
    #[error("{FILE} missing from the mission folder")]
    Missing,
    #[error("{FILE}: {0}")]
    Format(String),
    #[error(transparent)]
    Fs(#[from] FsError),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    /// `from`: old value; `backup`: backup of the old file (if written).
    Changed { from: String, written: bool, backup: Option<String> },
}

/// Replaces the value of the single `TimeLogin` line. Returns (text, old value).
pub fn render(xml: &str, secs: u32) -> Result<(String, String), GlobalsError> {
    let hits: Vec<(usize, &str)> = xml.match_indices('\n').map(|(i, _)| i + 1).chain([0]).filter_map(|start| {
        let line = xml[start..].split('\n').next()?;
        line.contains(NAME).then_some((start, line))
    }).collect();
    let [(start, line)] = hits.as_slice() else {
        return Err(GlobalsError::Format(format!("{} TimeLogin line(s), exactly 1 required", hits.len())));
    };
    let bad = || GlobalsError::Format(format!("unexpected TimeLogin line: {}", line.trim()));
    let v0 = line.find("value=\"").ok_or_else(bad)? + "value=\"".len();
    let len = line[v0..].find('"').ok_or_else(bad)?;
    let old = &line[v0..v0 + len];
    if old.is_empty() || !old.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let at = start + v0;
    let out = format!("{}{secs}{}", &xml[..at], &xml[at + len..]);
    Ok((out, old.to_owned()))
}

/// Sets the map's `TimeLogin`; `write = false`: dry run. `stamp` timestamps the backup.
pub fn apply(map: &MapConfig, secs: u32, write: bool, stamp: u64) -> Result<Outcome, GlobalsError> {
    let rel = RelPath::new(FILE)?;
    let current = fsops::read_opt(&map.mission_dir, &rel)?.ok_or(GlobalsError::Missing)?;
    let text = String::from_utf8(current).map_err(|_| GlobalsError::Format("not UTF-8".into()))?;
    let (out, from) = render(&text, secs)?;
    if out == text {
        return Ok(Outcome::Unchanged);
    }
    if !write {
        return Ok(Outcome::Changed { from, written: false, backup: None });
    }
    let b = format!("{FILE}.dzbs-{stamp}.bak");
    fsops::write_new(&map.mission_dir, &RelPath::new(&b)?, text.as_bytes())?;
    fsops::write_replace(&map.mission_dir, &rel, out.as_bytes())?;
    Ok(Outcome::Changed { from, written: true, backup: Some(b) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playersdb::tests::tmpdir;

    const XML: &str = "<variables>\r\n    <var name=\"TimeLogin\" type=\"0\" value=\"15\"/>\r\n    <var name=\"TimeLogout\" type=\"0\" value=\"15\"/>\r\n</variables>\r\n";

    #[test]
    fn only_the_timelogin_value_changes() {
        let (out, old) = render(XML, 7).unwrap();
        assert_eq!(old, "15");
        assert_eq!(out, XML.replacen("value=\"15\"", "value=\"7\"", 1));
        assert!(out.contains("TimeLogout\" type=\"0\" value=\"15\""));
        // Line missing, duplicated or non-numeric value: refused.
        assert!(render("<variables/>", 5).is_err());
        assert!(render(&format!("{XML}{XML}"), 5).is_err());
        assert!(render(&XML.replace("\"15\"/>\r\n    <var name=\"TimeLogout", "\"x\"/>\r\n    <var name=\"TimeLogout"), 5).is_err());
    }

    #[test]
    fn write_backed_up_and_idempotent() {
        let d = tmpdir("globals");
        std::fs::create_dir_all(d.join("db")).unwrap();
        std::fs::write(d.join(FILE), XML).unwrap();
        let m = MapConfig { mission_dir: d.clone(), ..Default::default() };
        assert_eq!(apply(&m, 5, false, 1).unwrap(), Outcome::Changed { from: "15".into(), written: false, backup: None });
        assert_eq!(std::fs::read_to_string(d.join(FILE)).unwrap(), XML);
        let Outcome::Changed { backup: Some(b), .. } = apply(&m, 5, true, 1).unwrap() else { panic!("not written") };
        assert_eq!(std::fs::read_to_string(d.join(&b)).unwrap(), XML);
        assert!(std::fs::read_to_string(d.join(FILE)).unwrap().contains("value=\"5\""));
        assert_eq!(apply(&m, 5, true, 2).unwrap(), Outcome::Unchanged);
    }
}
