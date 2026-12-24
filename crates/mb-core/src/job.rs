//! Job lifecycle (plan B.6):
//! `PLANNED → WAITING_FOR_DISK → READY → RUNNING → VERIFYING →
//!  SUCCEEDED | PARTIAL | FAILED | MISSED | CANCELLED`.
//!
//! Phase 3 starts jobs by hand on a plugged-in disk, so they begin in
//! `Ready`; `Planned`, `WaitingForDisk` and `Missed` are used by the
//! scheduler in Phase 4.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Back up a source to a disk, then verify and apply retention there.
    Backup,
    /// At plug-in: verify a data subset of every repository on the disk,
    /// then forget and prune expired snapshots.
    Maintenance,
    /// Restore a snapshot into a new directory.
    Restore,
    /// Copy snapshots waiting on a fallback storage to the destination they
    /// were meant for, then remove them from the fallback.
    Move,
    /// Read a sample of a copy back and compare it (Phase 8 restore drill).
    Drill,
    /// Copy every backup on a disk elsewhere, verify, then retire the disk.
    Consolidate,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Backup => "backup",
            JobKind::Maintenance => "maintenance",
            JobKind::Restore => "restore",
            JobKind::Move => "move",
            JobKind::Drill => "drill",
            JobKind::Consolidate => "consolidate",
        }
    }

    pub fn parse(s: &str) -> Option<JobKind> {
        [
            JobKind::Backup,
            JobKind::Maintenance,
            JobKind::Restore,
            JobKind::Move,
            JobKind::Drill,
            JobKind::Consolidate,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Planned,
    WaitingForDisk,
    Ready,
    Running,
    Verifying,
    Succeeded,
    /// Finished, but not everything was saved (unreadable or missing files).
    Partial,
    Failed,
    Missed,
    Cancelled,
}

impl JobState {
    pub const ALL: [JobState; 10] = [
        JobState::Planned,
        JobState::WaitingForDisk,
        JobState::Ready,
        JobState::Running,
        JobState::Verifying,
        JobState::Succeeded,
        JobState::Partial,
        JobState::Failed,
        JobState::Missed,
        JobState::Cancelled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Planned => "planned",
            JobState::WaitingForDisk => "waiting_for_disk",
            JobState::Ready => "ready",
            JobState::Running => "running",
            JobState::Verifying => "verifying",
            JobState::Succeeded => "succeeded",
            JobState::Partial => "partial",
            JobState::Failed => "failed",
            JobState::Missed => "missed",
            JobState::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<JobState> {
        JobState::ALL.into_iter().find(|v| v.as_str() == s)
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            JobState::Succeeded
                | JobState::Partial
                | JobState::Failed
                | JobState::Missed
                | JobState::Cancelled
        )
    }

    /// Running or about to run on a disk.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            JobState::Ready | JobState::Running | JobState::Verifying
        )
    }
}

impl std::fmt::Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobEvent {
    WaitForDisk,
    DiskReady,
    Start,
    StartVerify,
    Succeed,
    Partial,
    Fail,
    Cancel,
    Miss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a job in state {from} cannot handle {event:?}")]
pub struct IllegalJobTransition {
    pub from: JobState,
    pub event: JobEvent,
}

pub fn transition(from: JobState, event: JobEvent) -> Result<JobState, IllegalJobTransition> {
    use JobEvent as E;
    use JobState as S;
    let to = match (from, event) {
        (S::Planned, E::WaitForDisk) => S::WaitingForDisk,
        (S::Planned | S::WaitingForDisk, E::DiskReady) => S::Ready,
        (S::Planned | S::WaitingForDisk, E::Miss) => S::Missed,
        (S::Ready, E::Start) => S::Running,
        (S::Running, E::StartVerify) => S::Verifying,
        (S::Running | S::Verifying, E::Succeed) => S::Succeeded,
        (S::Running | S::Verifying, E::Partial) => S::Partial,
        // A job can fail before it starts (disk gone, vault locked).
        (S::Ready | S::Running | S::Verifying, E::Fail) => S::Failed,
        (s, E::Cancel) if !s.is_final() => S::Cancelled,
        (from, event) => return Err(IllegalJobTransition { from, event }),
    };
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use JobEvent as E;
    use JobState as S;

    const EVENTS: [JobEvent; 9] = [
        E::WaitForDisk,
        E::DiskReady,
        E::Start,
        E::StartVerify,
        E::Succeed,
        E::Partial,
        E::Fail,
        E::Cancel,
        E::Miss,
    ];

    #[test]
    fn happy_paths() {
        let mut s = S::Ready;
        for e in [E::Start, E::StartVerify, E::Succeed] {
            s = transition(s, e).unwrap();
        }
        assert_eq!(s, S::Succeeded);
        let s = transition(S::Planned, E::WaitForDisk).unwrap();
        assert_eq!(transition(s, E::DiskReady).unwrap(), S::Ready);
        assert_eq!(transition(S::Running, E::Partial).unwrap(), S::Partial);
    }

    #[test]
    fn final_states_are_final() {
        for s in JobState::ALL.into_iter().filter(|s| s.is_final()) {
            for e in EVENTS {
                assert!(transition(s, e).is_err(), "{s} accepted {e:?}");
            }
        }
    }

    #[test]
    fn everything_unfinished_can_be_cancelled() {
        for s in JobState::ALL.into_iter().filter(|s| !s.is_final()) {
            assert_eq!(transition(s, E::Cancel).unwrap(), S::Cancelled);
        }
    }

    #[test]
    fn cannot_succeed_without_running() {
        for s in [S::Planned, S::WaitingForDisk, S::Ready] {
            assert!(transition(s, E::Succeed).is_err());
            assert!(transition(s, E::Partial).is_err());
        }
    }

    #[test]
    fn names_round_trip() {
        for s in JobState::ALL {
            assert_eq!(JobState::parse(s.as_str()), Some(s));
        }
        for k in [
            JobKind::Backup,
            JobKind::Maintenance,
            JobKind::Restore,
            JobKind::Move,
        ] {
            assert_eq!(JobKind::parse(k.as_str()), Some(k));
        }
    }
}
