//! Disk lifecycle (plan B.6) — a pure state machine.
//!
//! Lifecycle states say what MagpieBox may do with a disk. Whether the disk
//! is physically plugged in is tracked separately by the hub ("attached").
//!
//! ```text
//! NEW ──approve──▶ FORMATTING ──ok──▶ ON_SHELF ◀──────────────┐
//!  ▲                   │fail                │ attach (identity ok) │ detach
//!  └───────────────────┘                    ▼                      │
//! UNKNOWN_FOREIGN ──approve(erase)──▶ FORMATTING   MOUNTED ─eject─▶ EJECT_PENDING
//! UNKNOWN_FOREIGN ──use a folder (keeps the data)──▶ MOUNTED
//!                                           │ (later phases: REQUESTED, WRITING, VERIFYING)
//! any registered state ──quarantine──▶ QUARANTINE ──release (admin only)──▶ ON_SHELF
//! any registered state ──retire──▶ RETIRED (final)   ON_SHELF ──lost──▶ LOST ──found──▶ ON_SHELF
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskState {
    /// Blank disk seen for the first time; waiting for admin approval.
    New,
    /// Has data or signatures MagpieBox did not write. Never touched
    /// without an explicit "erase" approval.
    UnknownForeign,
    /// Being partitioned and formatted.
    Formatting,
    /// Registered and not in use (usually unplugged, on the shelf).
    OnShelf,
    /// Requested for a job (Phase 4).
    Requested,
    /// Attached and mounted (read-only unless writing or pruning).
    Mounted,
    /// A backup or prune is writing to it (Phase 3).
    Writing,
    /// `restic check` is running (Phase 3).
    Verifying,
    /// Unmounting / powering down before "safe to unplug".
    EjectPending,
    /// Identity mismatch, SMART failure or failed verification: no writes.
    Quarantine,
    /// Permanently out of service. Final.
    Retired,
    /// Admin marked it as lost.
    Lost,
}

impl DiskState {
    pub const ALL: [DiskState; 12] = [
        DiskState::New,
        DiskState::UnknownForeign,
        DiskState::Formatting,
        DiskState::OnShelf,
        DiskState::Requested,
        DiskState::Mounted,
        DiskState::Writing,
        DiskState::Verifying,
        DiskState::EjectPending,
        DiskState::Quarantine,
        DiskState::Retired,
        DiskState::Lost,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DiskState::New => "new",
            DiskState::UnknownForeign => "unknown_foreign",
            DiskState::Formatting => "formatting",
            DiskState::OnShelf => "on_shelf",
            DiskState::Requested => "requested",
            DiskState::Mounted => "mounted",
            DiskState::Writing => "writing",
            DiskState::Verifying => "verifying",
            DiskState::EjectPending => "eject_pending",
            DiskState::Quarantine => "quarantine",
            DiskState::Retired => "retired",
            DiskState::Lost => "lost",
        }
    }

    pub fn parse(s: &str) -> Option<DiskState> {
        DiskState::ALL.into_iter().find(|d| d.as_str() == s)
    }

    /// Registered = formatted by MagpieBox and has a seq number.
    pub fn is_registered(self) -> bool {
        !matches!(
            self,
            DiskState::New | DiskState::UnknownForeign | DiskState::Formatting
        )
    }

    /// Only these states may be formatted (plan B.9.2).
    pub fn may_format(self) -> bool {
        matches!(self, DiskState::New | DiskState::UnknownForeign)
    }

    /// States in which writing to the disk is allowed.
    pub fn may_write(self) -> bool {
        matches!(self, DiskState::Formatting | DiskState::Writing)
    }
}

/// What happened. The hub turns observations and admin actions into these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiskEvent {
    /// Admin approved formatting (for foreign disks: with the erase step).
    ApproveFormat,
    /// Admin chose to keep the data on a disk and give MagpieBox one folder
    /// on it (its signed identity is in that folder). Nothing is erased.
    UseFolder,
    FormatSucceeded,
    FormatFailed,
    /// Registered disk plugged in, identity verified, mounted read-only.
    AttachedVerified,
    /// Admin asked for safe removal.
    EjectRequested,
    /// Unmounted and detached: safe to unplug.
    Ejected,
    /// Disk vanished without an eject (unplugged or USB reset).
    Unplugged,
    /// Phase 3/4.
    Request,
    StartWrite,
    WriteDone,
    StartVerify,
    VerifyPassed,
    /// The hub restarted during a write or verify: nothing runs any more.
    /// A cut-short verify does not count as passed.
    Interrupted,
    /// Identity mismatch, SMART failure, failed verify.
    Quarantine,
    /// Admin cleared a quarantine after investigating.
    Release,
    Retire,
    MarkLost,
    Found,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a disk in state {from} cannot handle {event:?}")]
pub struct IllegalTransition {
    pub from: &'static str,
    pub event: DiskEvent,
}

/// The single source of truth for legal transitions.
pub fn transition(from: DiskState, event: DiskEvent) -> Result<DiskState, IllegalTransition> {
    use DiskEvent as E;
    use DiskState as S;
    let to = match (from, event) {
        (S::New | S::UnknownForeign, E::ApproveFormat) => S::Formatting,
        // Only a disk with a filesystem (foreign): a blank one has no folder.
        (S::UnknownForeign, E::UseFolder) => S::Mounted,
        (S::Formatting, E::FormatSucceeded) => S::Mounted,
        // A failed format leaves the disk in an unknown condition.
        (S::Formatting, E::FormatFailed) => S::UnknownForeign,

        (S::OnShelf | S::Requested, E::AttachedVerified) => S::Mounted,
        (S::OnShelf, E::Request) => S::Requested,
        (S::Requested, E::Unplugged) => S::Requested,

        (S::Mounted, E::StartWrite) => S::Writing,
        (S::Writing, E::WriteDone) => S::Mounted,
        (S::Mounted, E::StartVerify) => S::Verifying,
        (S::Verifying, E::VerifyPassed) => S::Mounted,
        (S::Writing | S::Verifying, E::Interrupted) => S::Mounted,

        // A quarantined disk is detached without leaving quarantine; the hub
        // tracks attachment separately, so no lifecycle change here.
        (S::Mounted, E::EjectRequested) => S::EjectPending,
        (S::EjectPending, E::Ejected) => S::OnShelf,

        // Unexpected removal: back on the shelf (the hub records an incident
        // and, after a write, schedules a verify on the next plug-in).
        (S::Mounted | S::Writing | S::Verifying | S::EjectPending, E::Unplugged) => S::OnShelf,
        (S::Formatting, E::Unplugged) => S::UnknownForeign,
        (S::New | S::UnknownForeign | S::OnShelf | S::Quarantine | S::Lost, E::Unplugged) => from,

        (
            S::OnShelf
            | S::Requested
            | S::Mounted
            | S::Writing
            | S::Verifying
            | S::EjectPending
            | S::Lost,
            E::Quarantine,
        ) => S::Quarantine,
        (S::Quarantine, E::Release) => S::OnShelf,

        (S::OnShelf | S::Requested | S::Quarantine | S::Lost | S::Mounted, E::Retire) => S::Retired,
        (S::OnShelf | S::Requested, E::MarkLost) => S::Lost,
        (S::Lost, E::Found) => S::OnShelf,

        (from, event) => {
            return Err(IllegalTransition {
                from: from.as_str(),
                event,
            });
        }
    };
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiskEvent as E;
    use DiskState as S;

    const EVENTS: [DiskEvent; 19] = [
        E::ApproveFormat,
        E::UseFolder,
        E::FormatSucceeded,
        E::FormatFailed,
        E::AttachedVerified,
        E::EjectRequested,
        E::Ejected,
        E::Unplugged,
        E::Request,
        E::StartWrite,
        E::WriteDone,
        E::StartVerify,
        E::VerifyPassed,
        E::Interrupted,
        E::Quarantine,
        E::Release,
        E::Retire,
        E::MarkLost,
        E::Found,
    ];

    fn reachable_from(start: DiskState) -> Vec<DiskState> {
        let mut seen = vec![start];
        let mut i = 0;
        while i < seen.len() {
            for e in EVENTS {
                if let Ok(n) = transition(seen[i], e)
                    && !seen.contains(&n)
                {
                    seen.push(n);
                }
            }
            i += 1;
        }
        seen
    }

    #[test]
    fn happy_path() {
        let mut s = S::New;
        for (e, want) in [
            (E::ApproveFormat, S::Formatting),
            (E::FormatSucceeded, S::Mounted),
            (E::EjectRequested, S::EjectPending),
            (E::Ejected, S::OnShelf),
            (E::AttachedVerified, S::Mounted),
            (E::StartWrite, S::Writing),
            (E::WriteDone, S::Mounted),
            (E::StartVerify, S::Verifying),
            (E::VerifyPassed, S::Mounted),
        ] {
            s = transition(s, e).unwrap();
            assert_eq!(s, want, "after {e:?}");
        }
    }

    #[test]
    fn only_a_disk_with_data_can_give_a_folder() {
        for s in S::ALL {
            assert_eq!(
                transition(s, E::UseFolder).is_ok(),
                s == S::UnknownForeign,
                "{s:?}"
            );
        }
        assert_eq!(transition(S::UnknownForeign, E::UseFolder), Ok(S::Mounted));
    }

    #[test]
    fn only_new_or_foreign_can_be_formatted() {
        for s in S::ALL {
            let ok = transition(s, E::ApproveFormat).is_ok();
            assert_eq!(ok, s.may_format(), "{s:?}");
            assert_eq!(ok, matches!(s, S::New | S::UnknownForeign));
        }
    }

    #[test]
    fn registered_disks_can_never_return_to_formattable_states() {
        for s in S::ALL.into_iter().filter(|s| s.is_registered()) {
            for r in reachable_from(s) {
                assert!(!r.may_format(), "{s:?} can reach formattable state {r:?}");
            }
        }
    }

    #[test]
    fn retired_is_final() {
        for e in EVENTS {
            assert!(transition(S::Retired, e).is_err(), "{e:?}");
        }
    }

    #[test]
    fn interrupted_only_ends_a_write_or_verify() {
        for s in S::ALL {
            let r = transition(s, E::Interrupted);
            assert_eq!(r.is_ok(), matches!(s, S::Writing | S::Verifying), "{s:?}");
        }
        assert_eq!(transition(S::Writing, E::Interrupted), Ok(S::Mounted));
    }

    #[test]
    fn writing_only_from_mounted() {
        for s in S::ALL {
            let to_writing = transition(s, E::StartWrite) == Ok(S::Writing);
            assert_eq!(to_writing, s == S::Mounted, "{s:?}");
        }
    }

    #[test]
    fn quarantine_is_left_only_by_release_or_retire() {
        // Explore every path from Quarantine that never uses Release.
        let mut seen = vec![S::Quarantine];
        let mut i = 0;
        while i < seen.len() {
            for e in EVENTS.into_iter().filter(|e| *e != E::Release) {
                if let Ok(n) = transition(seen[i], e)
                    && !seen.contains(&n)
                {
                    seen.push(n);
                }
            }
            i += 1;
        }
        assert_eq!(seen, vec![S::Quarantine, S::Retired]);
        assert_eq!(transition(S::Quarantine, E::Release), Ok(S::OnShelf));
    }

    #[test]
    fn unexpected_unplug_never_leaves_disk_writable() {
        for s in S::ALL {
            if let Ok(n) = transition(s, E::Unplugged) {
                assert!(!n.may_write(), "{s:?} -> {n:?}");
            }
        }
    }

    #[test]
    fn names_round_trip() {
        for s in S::ALL {
            assert_eq!(DiskState::parse(s.as_str()), Some(s));
        }
    }
}
