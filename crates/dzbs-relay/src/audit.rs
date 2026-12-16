//! Read-only audit: compares the journal (residences, open trips) with the real rows of every map.
//!
//! Writes nothing, neither to the journal nor to any map. Checks every player the journal knows
//! (residence or open trip); a player who never went through the relay is not listed.

use crate::journal::{Journal, JournalError, Transfer};
use crate::link::NodeLink;
use dzbs_core::protocol::{Op, Reply};
use dzbs_core::{MapId, Uid};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("node: {0}")]
    Node(String),
}

/// One discrepancy between the journal and the maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// No open trip, yet the character is on several maps.
    Duplicate { uid: Uid, maps: Vec<MapId> },
    /// No open trip and the character is on no map.
    Absent { uid: Uid, home: Option<MapId> },
    /// No open trip, one character, not on the residence map (`None`: residence in conflict).
    OffHome { uid: Uid, home: Option<MapId>, found: MapId },
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let home = |h: &Option<MapId>| h.as_ref().map_or_else(|| "none (conflict)".to_owned(), ToString::to_string);
        match self {
            Finding::Duplicate { uid, maps } => {
                let maps: Vec<String> = maps.iter().map(ToString::to_string).collect();
                write!(f, "DUPLICATE  {uid}  on {}", maps.join(", "))
            }
            Finding::Absent { uid, home: h } => write!(f, "ABSENT     {uid}  on no map (residence {})", home(h)),
            Finding::OffHome { uid, home: h, found } => write!(f, "OFF-HOME   {uid}  on {found} (residence {})", home(h)),
        }
    }
}

/// Verdict for one player, from the maps holding a row for them.
pub fn classify(uid: &Uid, home: Option<&MapId>, found: &[MapId]) -> Option<Finding> {
    match found {
        [] => Some(Finding::Absent { uid: uid.clone(), home: home.cloned() }),
        [one] if Some(one) == home => None,
        [one] => Some(Finding::OffHome { uid: uid.clone(), home: home.cloned(), found: one.clone() }),
        many => Some(Finding::Duplicate { uid: uid.clone(), maps: many.to_vec() }),
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub checked: usize,
    pub findings: Vec<Finding>,
    /// Open trips (not judged: their rows legitimately move), with the maps holding the player.
    pub in_transit: Vec<(Transfer, Vec<MapId>)>,
}

/// Probes every map for each player known to the journal. A map that does not answer stops the
/// audit: an unreachable map must never read as "absent".
pub fn run<L: NodeLink>(journal: &Journal, link: &mut L, maps: &[MapId]) -> Result<Report, AuditError> {
    let homes: BTreeMap<Uid, Option<MapId>> = journal.homes()?.into_iter().map(|h| (h.uid, h.map)).collect();
    let live = journal.live()?;
    let uids: BTreeSet<Uid> = homes.keys().cloned().chain(live.iter().map(|t| t.uid.clone())).collect();
    let mut rep = Report::default();
    for uid in uids {
        let rows = match link.call(None, None, Op::Probe { uid: uid.clone(), maps: maps.to_vec() }) {
            Ok(Reply::Probe { rows }) => rows,
            Ok(other) => return Err(AuditError::Node(format!("unexpected reply to Probe: {other:?}"))),
            Err(e) => return Err(AuditError::Node(format!("{uid}: {e}"))),
        };
        // Same maps, same order (the router keeps the requested order): no map missing or repeated.
        if !rows.iter().map(|r| &r.map).eq(maps.iter()) {
            return Err(AuditError::Node(format!("{uid}: incomplete probe ({} of {} maps)", rows.len(), maps.len())));
        }
        let found: Vec<MapId> = rows.into_iter().filter(|r| r.row.is_some()).map(|r| r.map).collect();
        rep.checked += 1;
        if let Some(t) = live.iter().find(|t| t.uid == uid) {
            rep.in_transit.push((t.clone(), found));
            continue;
        }
        rep.findings.extend(classify(&uid, homes.get(&uid).cloned().flatten().as_ref(), &found));
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> MapId {
        MapId::new(s).unwrap()
    }

    #[test]
    fn classify_each_case() {
        let u = Uid::new("abc=").unwrap();
        let (c, l) = (m("chernarus"), m("livonia"));
        assert_eq!(classify(&u, Some(&c), std::slice::from_ref(&c)), None);
        assert_eq!(classify(&u, Some(&c), &[]), Some(Finding::Absent { uid: u.clone(), home: Some(c.clone()) }));
        assert_eq!(classify(&u, Some(&c), std::slice::from_ref(&l)), Some(Finding::OffHome { uid: u.clone(), home: Some(c.clone()), found: l.clone() }));
        assert_eq!(classify(&u, None, std::slice::from_ref(&l)), Some(Finding::OffHome { uid: u.clone(), home: None, found: l.clone() }));
        assert_eq!(classify(&u, Some(&c), &[c.clone(), l.clone()]), Some(Finding::Duplicate { uid: u, maps: vec![c, l] }));
    }
}
