//! Transfer state machine. Only the transitions listed here are legal.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferState {
    Pending,   // Transfer request received and queued
    Locked,    // Exclusive lock placed on the player with TTL
    Captured,  // Disconnect confirmed, source profile read and validated
    Injected,  // Profile written to the target and rollback snapshot recorded
    Completed, // Transfer validated and lock released
    Failed,    // Failure (with possible rollback to the source state)
}

/// Reason for a failure. `Conflict` keeps the lock: only the admin can decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailReason {
    /// Invalid request (uid, map, gate): nothing was touched.
    Rejected,
    /// Failure before the source was deleted: the target was cleaned up, the player stays on the source.
    RolledBack,
    /// Diverging data or uncertain outcome: nothing is overwritten, lock kept.
    Conflict,
}

impl FailReason {
    /// A conflict never releases the lock automatically.
    pub fn keeps_lock(self) -> bool {
        matches!(self, FailReason::Conflict)
    }
}

impl TransferState {
    pub fn is_terminal(self) -> bool {
        matches!(self, TransferState::Completed | TransferState::Failed)
    }

    /// Allowed transitions. Any other transition is a bug or an attack.
    pub fn can_transition_to(self, next: TransferState) -> bool {
        use TransferState::*;
        matches!(
            (self, next),
            (Pending, Locked)
                | (Locked, Captured)
                | (Captured, Injected)
                | (Injected, Completed)
                | (Pending, Failed)
                | (Locked, Failed)
                | (Captured, Failed)
                | (Injected, Failed)
        )
    }

    pub fn as_str(self) -> &'static str {
        use TransferState::*;
        match self {
            Pending => "Pending",
            Locked => "Locked",
            Captured => "Captured",
            Injected => "Injected",
            Completed => "Completed",
            Failed => "Failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        use TransferState::*;
        Some(match s {
            "Pending" => Pending,
            "Locked" => Locked,
            "Captured" => Captured,
            "Injected" => Injected,
            "Completed" => Completed,
            "Failed" => Failed,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::TransferState::*;
    use super::*;

    const ALL: [TransferState; 6] = [Pending, Locked, Captured, Injected, Completed, Failed];

    #[test]
    fn full_nominal_path() {
        let chemin = [Pending, Locked, Captured, Injected, Completed];
        for w in chemin.windows(2) {
            assert!(w[0].can_transition_to(w[1]), "{:?} -> {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn terminal_states_frozen() {
        for to in ALL {
            assert!(!Completed.can_transition_to(to));
            assert!(!Failed.can_transition_to(to));
        }
    }

    #[test]
    fn no_skip_or_going_back() {
        assert!(!Pending.can_transition_to(Captured));
        assert!(!Locked.can_transition_to(Injected));
        assert!(!Captured.can_transition_to(Completed));
        assert!(!Injected.can_transition_to(Captured));
        assert!(!Captured.can_transition_to(Locked));
        for s in ALL {
            assert!(!s.can_transition_to(s), "{s:?} -> itself");
        }
    }

    #[test]
    fn failure_possible_from_any_non_terminal_state() {
        for s in ALL.into_iter().filter(|s| !s.is_terminal()) {
            assert!(s.can_transition_to(Failed));
        }
    }

    #[test]
    fn text_round_trip() {
        for s in ALL {
            assert_eq!(TransferState::parse(s.as_str()), Some(s));
        }
        assert_eq!(TransferState::parse("pending"), None);
    }

    #[test]
    fn only_conflict_keeps_the_lock() {
        assert!(FailReason::Conflict.keeps_lock());
        assert!(!FailReason::RolledBack.keeps_lock());
        assert!(!FailReason::Rejected.keeps_lock());
    }
}
