//! Routing of operations to each host's node (several PCs in one cluster).
//!
//! The engine talks to a single `NodeLink`; the router splits each operation by host:
//! - operation on one map: sent to its host;
//! - operation on several maps (locks, residences): one request per host, replies merged.
//!   If a host fails, the error bubbles up; operations being idempotent, the engine simply
//!   replays the whole thing (hosts already served answer "already done");
//! - `Inspect` source/target on two hosts: each half is read on its host;
//! - `Poll`: all reachable hosts; a powered-off PC does not block the other maps.

use crate::link::{LinkError, NodeLink};
use dzbs_core::protocol::{Op, Reply};
use dzbs_core::{MapId, Tid};
use std::collections::{BTreeMap, BTreeSet};
use tracing::{info, warn};

pub struct Router<L: NodeLink + Send> {
    links: BTreeMap<String, L>,
    map_host: BTreeMap<MapId, String>,
    /// Hosts whose last Poll failed: logged once when they go down and once when they return,
    /// not at every tick (a PC asleep for 2 h used to write ~14,000 identical lines).
    down: BTreeSet<String>,
}

impl<L: NodeLink + Send> Router<L> {
    pub fn new(links: BTreeMap<String, L>, map_host: BTreeMap<MapId, String>) -> Self {
        Router { links, map_host, down: BTreeSet::new() }
    }

    fn host(&self, map: &MapId) -> Result<String, LinkError> {
        self.map_host.get(map).cloned().ok_or_else(|| LinkError::Down(format!("map {map}: no host")))
    }

    fn one(&mut self, host: &str, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        let link = self.links.get_mut(host).ok_or_else(|| LinkError::Down(format!("unknown host {host}")))?;
        link.call(tid, token, op)
    }

    /// Groups maps by host, in the original order.
    fn split(&self, maps: &[MapId]) -> Result<BTreeMap<String, Vec<MapId>>, LinkError> {
        let mut by: BTreeMap<String, Vec<MapId>> = BTreeMap::new();
        for m in maps {
            by.entry(self.host(m)?).or_default().push(m.clone());
        }
        Ok(by)
    }

    /// Sends `make(host's maps)` to each host concerned and merges the replies.
    fn fan(&mut self, tid: Option<&Tid>, token: Option<u64>, maps: &[MapId], make: impl Fn(Vec<MapId>) -> Op) -> Result<Reply, LinkError> {
        let by = self.split(maps)?;
        let mut replies = Vec::new();
        for (h, ms) in by {
            let r = self.one(&h, tid, token, make(ms))?;
            if let Reply::Error { .. } = r {
                return Ok(r);
            }
            replies.push(r);
        }
        if replies.len() == 1 {
            return replies.pop().ok_or_else(|| LinkError::Protocol("no reply".into()));
        }
        merge(replies)
    }
}

fn merge(replies: Vec<Reply>) -> Result<Reply, LinkError> {
    let mut already = true;
    let mut skipped = Vec::new();
    let mut rows = Vec::new();
    let mut probe = false;
    let mut facts: Option<Vec<dzbs_core::protocol::MapFacts>> = None;
    for r in replies {
        match r {
            Reply::Done { already: a, soft_skipped } => {
                already &= a;
                skipped.extend(soft_skipped);
            }
            Reply::Probe { rows: r } => {
                probe = true;
                rows.extend(r);
            }
            Reply::Facts { maps } => facts.get_or_insert_with(Vec::new).extend(maps),
            other => return Err(LinkError::Protocol(format!("unexpected reply to merge: {other:?}"))),
        }
    }
    if let Some(maps) = facts {
        return Ok(Reply::Facts { maps });
    }
    Ok(if probe { Reply::Probe { rows } } else { Reply::Done { already, soft_skipped: skipped } })
}

impl<L: NodeLink + Send> NodeLink for Router<L> {
    fn call(&mut self, tid: Option<&Tid>, token: Option<u64>, op: Op) -> Result<Reply, LinkError> {
        match op {
            Op::Capture { ref map, .. }
            | Op::Inject { ref map, .. }
            | Op::Open { ref map, .. }
            | Op::DeleteSource { ref map, .. }
            | Op::Rollback { ref map, .. }
            | Op::Ack { ref map, .. }
            | Op::Refuse { ref map, .. }
            | Op::PublishOccupancy { ref map, .. }
            | Op::Server { ref map, .. }
            | Op::Game { ref map, .. } => {
                let h = self.host(map)?;
                self.one(&h, tid, token, op)
            }
            Op::Inspect { uid, source, target } => {
                let (hs, ht) = (self.host(&source)?, self.host(&target)?);
                if hs == ht {
                    return self.one(&hs, tid, token, Op::Inspect { uid, source, target });
                }
                // Each half read on its host (the map serves as its own source and target).
                let src = self.one(&hs, tid, token, Op::Inspect { uid: uid.clone(), source: source.clone(), target: source })?;
                let dst = self.one(&ht, tid, token, Op::Inspect { uid, source: target.clone(), target })?;
                match (src, dst) {
                    (Reply::Inspect { source, .. }, Reply::Inspect { target, arrival_present, .. }) => Ok(Reply::Inspect { source, target, arrival_present }),
                    (e @ Reply::Error { .. }, _) | (_, e @ Reply::Error { .. }) => Ok(e),
                    (a, b) => Err(LinkError::Protocol(format!("unexpected Inspect replies: {a:?} / {b:?}"))),
                }
            }
            Op::Lock { uid, maps } => self.fan(tid, token, &maps, |ms| Op::Lock { uid: uid.clone(), maps: ms }),
            Op::Unlock { uid, maps } => self.fan(tid, token, &maps, |ms| Op::Unlock { uid: uid.clone(), maps: ms }),
            Op::Probe { uid, maps } => {
                // Row order = requested order (the engine can rely on it).
                let r = self.fan(tid, token, &maps, |ms| Op::Probe { uid: uid.clone(), maps: ms })?;
                match r {
                    Reply::Probe { mut rows } => {
                        rows.sort_by_key(|row| maps.iter().position(|m| m == &row.map));
                        Ok(Reply::Probe { rows })
                    }
                    other => Ok(other),
                }
            }
            Op::Facts { maps } => {
                // Facts order = requested order (the engine compares source then target).
                let r = self.fan(tid, token, &maps, |ms| Op::Facts { maps: ms })?;
                match r {
                    Reply::Facts { maps: mut facts } => {
                        facts.sort_by_key(|f| maps.iter().position(|m| m == &f.map));
                        Ok(Reply::Facts { maps: facts })
                    }
                    other => Ok(other),
                }
            }
            Op::PublishHome { uid, home, rev, maps } => self.fan(tid, token, &maps, |ms| Op::PublishHome { uid: uid.clone(), home: home.clone(), rev, maps: ms }),
            Op::ForgetHome { uid, maps } => self.fan(tid, token, &maps, |ms| Op::ForgetHome { uid: uid.clone(), maps: ms }),
            Op::Poll => {
                // Hosts queried in parallel: a slow or powered-off host does not delay the others.
                let results: Vec<(String, Result<Reply, LinkError>)> = std::thread::scope(|sc| {
                    let handles: Vec<_> = self
                        .links
                        .iter_mut()
                        .map(|(h, l)| (h.clone(), sc.spawn(move || l.call(None, None, Op::Poll))))
                        .collect();
                    handles
                        .into_iter()
                        .map(|(h, t)| (h, t.join().unwrap_or_else(|_| Err(LinkError::Down("thread Poll interrompu".into())))))
                        .collect()
                });
                let mut entries = Vec::new();
                let mut reached = 0;
                let mut last_err = None;
                for (h, res) in results {
                    match res {
                        Ok(Reply::Outbox { entries: e }) => {
                            reached += 1;
                            if self.down.remove(&h) {
                                info!(host = %h, "host reachable again");
                            }
                            entries.extend(e);
                        }
                        Ok(other) => warn!(host = %h, ?other, "unexpected reply to Poll"),
                        Err(e) => {
                            if self.down.insert(h.clone()) {
                                warn!(host = %h, err = %e, "host unreachable: its maps will wait");
                            }
                            last_err = Some(e);
                        }
                    }
                }
                match (reached, last_err) {
                    (0, Some(e)) => Err(e),
                    _ => Ok(Reply::Outbox { entries }),
                }
            }
            Op::Mods { mods, keys, write } => {
                let hosts: Vec<String> = self.links.keys().cloned().collect();
                let mut actions = Vec::new();
                for h in hosts {
                    match self.one(&h, tid, token, Op::Mods { mods: mods.clone(), keys: keys.clone(), write })? {
                        Reply::Mods { actions: a } => actions.extend(a.into_iter().map(|l| format!("[{h}] {l}"))),
                        other => return Ok(other),
                    }
                }
                Ok(Reply::Mods { actions })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dummy link: records the ops received, answers according to the op.
    struct Fake {
        seen: Vec<Op>,
        down: bool,
        sleep_ms: u64,
    }

    impl NodeLink for Fake {
        fn call(&mut self, _: Option<&Tid>, _: Option<u64>, op: Op) -> Result<Reply, LinkError> {
            if self.sleep_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.sleep_ms));
            }
            if self.down {
                return Err(LinkError::Timeout);
            }
            self.seen.push(op.clone());
            Ok(match op {
                Op::Poll => Reply::Outbox { entries: vec![] },
                Op::Facts { maps } => Reply::Facts { maps: maps.into_iter().map(|map| dzbs_core::protocol::MapFacts { map, mods: None, game: None, origin: "config".into() }).collect() },
                Op::Probe { maps, .. } => Reply::Probe { rows: maps.into_iter().map(|map| dzbs_core::protocol::ProbeRow { map, row: None }).collect() },
                _ => Reply::Done { already: true, soft_skipped: vec![] },
            })
        }
    }

    fn mid(s: &str) -> MapId {
        MapId::new(s).unwrap()
    }

    fn router(down_b: bool) -> Router<Fake> {
        let links = BTreeMap::from([("a".to_owned(), Fake { seen: vec![], down: false, sleep_ms: 0 }), ("b".to_owned(), Fake { seen: vec![], down: down_b, sleep_ms: 0 })]);
        let map_host = BTreeMap::from([(mid("chernarus"), "a".to_owned()), (mid("livonia"), "b".to_owned()), (mid("sakhal"), "a".to_owned())]);
        Router::new(links, map_host)
    }

    #[test]
    fn lock_split_by_host_and_probe_order_kept() {
        let mut r = router(false);
        let uid = dzbs_core::Uid::new("voyageur=").unwrap();
        r.call(None, Some(1), Op::Lock { uid: uid.clone(), maps: vec![mid("livonia"), mid("chernarus"), mid("sakhal")] }).unwrap();
        assert_eq!(r.links["a"].seen, vec![Op::Lock { uid: uid.clone(), maps: vec![mid("chernarus"), mid("sakhal")] }]);
        assert_eq!(r.links["b"].seen, vec![Op::Lock { uid: uid.clone(), maps: vec![mid("livonia")] }]);
        let Reply::Probe { rows } = r.call(None, None, Op::Probe { uid, maps: vec![mid("livonia"), mid("chernarus"), mid("sakhal")] }).unwrap() else { panic!() };
        assert_eq!(rows.iter().map(|x| x.map.clone()).collect::<Vec<_>>(), vec![mid("livonia"), mid("chernarus"), mid("sakhal")]);
    }

    #[test]
    fn unreachable_host_tracked_until_it_answers() {
        let mut r = router(true);
        for _ in 0..3 {
            // The other host still answers: Poll succeeds with its entries.
            assert!(matches!(r.call(None, None, Op::Poll), Ok(Reply::Outbox { .. })));
            assert_eq!(r.down, BTreeSet::from(["b".to_owned()]));
        }
        if let Some(l) = r.links.get_mut("b") {
            l.down = false;
        }
        assert!(matches!(r.call(None, None, Op::Poll), Ok(Reply::Outbox { .. })));
        assert!(r.down.is_empty());
    }

    #[test]
    fn facts_split_by_host_and_order_kept() {
        let mut r = router(false);
        let Reply::Facts { maps } = r.call(None, None, Op::Facts { maps: vec![mid("livonia"), mid("chernarus")] }).unwrap() else { panic!() };
        assert_eq!(maps.iter().map(|x| x.map.clone()).collect::<Vec<_>>(), vec![mid("livonia"), mid("chernarus")]);
        assert_eq!(r.links["a"].seen, vec![Op::Facts { maps: vec![mid("chernarus")] }]);
        assert_eq!(r.links["b"].seen, vec![Op::Facts { maps: vec![mid("livonia")] }]);
    }

    #[test]
    fn powered_off_host_blocks_only_its_maps() {
        let mut r = router(true);
        assert!(matches!(r.call(None, None, Op::Poll), Ok(Reply::Outbox { .. })), "poll partiel");
        let uid = dzbs_core::Uid::new("voyageur=").unwrap();
        assert!(r.call(None, Some(1), Op::Lock { uid, maps: vec![mid("chernarus"), mid("livonia")] }).is_err(), "incomplete lock = error, replayed");
    }

    #[test]
    fn parallel_poll_slow_host_does_not_delay_others() {
        let mut r = router(false);
        if let Some(b) = r.links.get_mut("b") {
            b.sleep_ms = 2000;
        }
        let t = std::time::Instant::now();
        let rep = r.call(None, None, Op::Poll);
        assert!(t.elapsed() < std::time::Duration::from_millis(2500), "sequential poll? {:?}", t.elapsed());
        assert!(matches!(rep, Ok(Reply::Outbox { .. })));
        assert_eq!(r.links["a"].seen, vec![Op::Poll]);
    }
}
