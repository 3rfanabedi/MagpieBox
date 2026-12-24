//! Rotating data verification (plan B.7.4, decision 2026-10-25): every
//! plug-in runs `restic check --read-data-subset n/12` on each repository,
//! moving to the next subset each time, so all data is re-read every 12
//! plug-ins.
//!
//! Spike S3: a subset of a small repository can contain no pack at all, so
//! coverage is tracked per subset, never assumed.

use time::OffsetDateTime;

/// Number of subsets (`m` in `n/m`).
pub const SUBSETS: u32 = 12;

/// The subset to verify next, given the last one verified (1-based).
pub fn next_subset(last: Option<u32>) -> u32 {
    match last {
        Some(n) if (1..SUBSETS).contains(&n) => n + 1,
        _ => 1,
    }
}

/// How much of a repository has been read back, and how long ago.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    /// Subsets that passed at least once since `since` (or ever).
    pub verified: u32,
    /// All subsets passed: every pack was read back at least once.
    pub complete: bool,
    /// When the oldest subset was last verified (only when complete): all
    /// data written before this time has been read back since.
    pub all_read_since: Option<OffsetDateTime>,
}

/// `passed` holds, per subset, the time it last passed verification.
pub fn coverage(passed: &[(u32, OffsetDateTime)]) -> Coverage {
    let mut latest: [Option<OffsetDateTime>; SUBSETS as usize] = [None; SUBSETS as usize];
    for (n, t) in passed {
        if let Some(slot) = n.checked_sub(1).and_then(|i| latest.get_mut(i as usize)) {
            *slot = Some(slot.map_or(*t, |s| s.max(*t)));
        }
    }
    let verified = latest.iter().filter(|s| s.is_some()).count() as u32;
    let complete = verified == SUBSETS;
    Coverage {
        verified,
        complete,
        all_read_since: if complete {
            latest.iter().flatten().min().copied()
        } else {
            None
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Duration, macros::datetime};

    #[test]
    fn rotation_cycles_through_all_subsets() {
        let mut n = None;
        let seq: Vec<u32> = (0..14)
            .map(|_| {
                let v = next_subset(n);
                n = Some(v);
                v
            })
            .collect();
        assert_eq!(seq, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 1, 2]);
        assert_eq!(next_subset(Some(0)), 1);
        assert_eq!(next_subset(Some(99)), 1);
    }

    #[test]
    fn coverage_needs_every_subset() {
        let t0 = datetime!(2026-10-01 0:00 UTC);
        let mut passed: Vec<_> = (1..=11)
            .map(|n| (n, t0 + Duration::days(n.into())))
            .collect();
        let c = coverage(&passed);
        assert_eq!(
            (c.verified, c.complete, c.all_read_since),
            (11, false, None)
        );
        passed.push((12, t0 + Duration::days(12)));
        passed.push((1, t0 + Duration::days(13))); // subset 1 again, later
        let c = coverage(&passed);
        assert!(c.complete);
        assert_eq!(c.all_read_since, Some(t0 + Duration::days(2)));
        assert_eq!(coverage(&[(0, t0), (13, t0)]).verified, 0);
    }
}
