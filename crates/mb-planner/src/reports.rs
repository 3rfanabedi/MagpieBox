//! Phase 8 reports, pure: capacity growth from space history, recovery
//! point and time per backup job, and disk ageing. The hub gathers the
//! facts (space samples, snapshot times, measured restore speed, SMART
//! history) and shows the results.

use serde::Serialize;
use time::{Duration, OffsetDateTime};

// ------------------------------------------------------------ capacity

/// Daily growth of the used space, by least squares over the samples
/// `(time, used bytes)` of the last `window`. `None` without at least two
/// samples a day apart (then the schedules' estimate is used instead).
pub fn growth_per_day(
    samples: &[(OffsetDateTime, u64)],
    now: OffsetDateTime,
    window: Duration,
) -> Option<f64> {
    let pts: Vec<(f64, f64)> = samples
        .iter()
        .filter(|(t, _)| now - *t <= window && *t <= now)
        .map(|(t, u)| ((*t - now).as_seconds_f64() / 86_400.0, *u as f64))
        .collect();
    if pts.len() < 2 {
        return None;
    }
    let (min, max) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), (x, _)| {
        (a.min(*x), b.max(*x))
    });
    if max - min < 1.0 {
        return None;
    }
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    (sxx > 0.0).then(|| sxy / sxx)
}

/// Days until `free` bytes are used up at `per_day` (none when it does not
/// grow).
pub fn days_left(free: u64, per_day: f64) -> Option<u64> {
    (per_day >= 1.0).then(|| (free as f64 / per_day).floor() as u64)
}

// ------------------------------------------------------------ recovery

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PointState {
    /// The newest good copy is as recent as the schedule promises.
    Ok,
    /// Older than one interval plus the window: a run was missed.
    Late,
    /// No good copy at all.
    None,
    /// No schedule, so nothing is promised.
    Unscheduled,
}

/// Recovery point: how old the newest good copy is against what the
/// job's schedule promises (its interval plus its window).
pub fn recovery_point(
    newest: Option<OffsetDateTime>,
    interval: Option<Duration>,
    window: Duration,
    now: OffsetDateTime,
) -> PointState {
    match (newest, interval) {
        (None, _) => PointState::None,
        (Some(_), None) => PointState::Unscheduled,
        (Some(t), Some(i)) if now - t <= i + window => PointState::Ok,
        _ => PointState::Late,
    }
}

/// Recovery time: seconds to read `bytes` back at `bytes_per_second`
/// (measured from restores and drills; `None` before any was measured).
pub fn recovery_seconds(bytes: u64, bytes_per_second: Option<f64>) -> Option<u64> {
    bytes_per_second
        .filter(|r| *r > 0.0)
        .map(|r| (bytes as f64 / r).ceil() as u64)
}

// ------------------------------------------------------------ disk ageing

/// SMART facts at one reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reading {
    pub power_on_hours: Option<u64>,
    pub reallocated: Option<u64>,
    pub pending: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "advice", rename_all = "snake_case")]
pub enum Ageing {
    Fine,
    /// Buy its successor and move its backups over in the coming months.
    PlanReplacement {
        why: String,
    },
    /// Move its backups off now.
    ReplaceNow {
        why: String,
    },
}

/// A disk this old is due for replacement (manufacturers' warranties end
/// at 2 to 5 years; failure rates climb after about 5).
pub const OLD_YEARS: i64 = 5;
/// About 4 years of running 24/7.
pub const OLD_HOURS: u64 = 35_000;

/// Advice for one disk from its age and the first and latest SMART
/// readings.
pub fn ageing(
    in_use_since: Option<OffsetDateTime>,
    first: Option<Reading>,
    last: Option<Reading>,
    now: OffsetDateTime,
) -> Ageing {
    if let Some(p) = last.and_then(|r| r.pending).filter(|p| *p > 0) {
        return Ageing::ReplaceNow {
            why: format!("{p} sector(s) waiting to be reallocated: it is failing to read data"),
        };
    }
    let grew = match (
        first.and_then(|r| r.reallocated),
        last.and_then(|r| r.reallocated),
    ) {
        (Some(a), Some(b)) if b > a => Some(b - a),
        _ => None,
    };
    if let Some(n) = grew {
        return Ageing::ReplaceNow {
            why: format!(
                "{n} more reallocated sector(s) since it was first seen: the surface is wearing"
            ),
        };
    }
    if let Some(h) = last
        .and_then(|r| r.power_on_hours)
        .filter(|h| *h >= OLD_HOURS)
    {
        return Ageing::PlanReplacement {
            why: format!("{h} hours powered on"),
        };
    }
    if let Some(t) = in_use_since.filter(|t| now - *t >= Duration::days(365 * OLD_YEARS)) {
        let years = (now - t).whole_days() / 365;
        return Ageing::PlanReplacement {
            why: format!("in use for {years} years"),
        };
    }
    Ageing::Fine
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-11-03 12:00 UTC);

    #[test]
    fn growth_and_days_left() {
        let s: Vec<_> = (0..10u64)
            .map(|d| (NOW - Duration::days(9 - d as i64), 1_000_000 + d * 50_000))
            .collect();
        let g = growth_per_day(&s, NOW, Duration::days(90)).unwrap();
        assert!((g - 50_000.0).abs() < 1.0, "{g}");
        assert_eq!(days_left(1_000_000, g), Some(20));
        // Too little history.
        assert_eq!(growth_per_day(&s[..1], NOW, Duration::days(90)), None);
        let same_day = [(NOW - Duration::hours(3), 5), (NOW, 9)];
        assert_eq!(growth_per_day(&same_day, NOW, Duration::days(90)), None);
        // Shrinking or flat: never full.
        assert_eq!(days_left(1_000, -5.0), None);
        assert_eq!(days_left(1_000, 0.0), None);
    }

    #[test]
    fn recovery() {
        let day = Duration::days(1);
        assert_eq!(
            recovery_point(None, Some(day), Duration::hours(4), NOW),
            PointState::None
        );
        assert_eq!(
            recovery_point(Some(NOW), None, Duration::ZERO, NOW),
            PointState::Unscheduled
        );
        assert_eq!(
            recovery_point(
                Some(NOW - Duration::hours(27)),
                Some(day),
                Duration::hours(4),
                NOW
            ),
            PointState::Ok
        );
        assert_eq!(
            recovery_point(
                Some(NOW - Duration::hours(29)),
                Some(day),
                Duration::hours(4),
                NOW
            ),
            PointState::Late
        );
        assert_eq!(recovery_seconds(100_000_000, Some(10_000_000.0)), Some(10));
        assert_eq!(recovery_seconds(1, None), None);
    }

    #[test]
    fn disk_advice() {
        let r = |h, re, p| {
            Some(Reading {
                power_on_hours: Some(h),
                reallocated: Some(re),
                pending: Some(p),
            })
        };
        assert_eq!(
            ageing(
                Some(NOW - Duration::days(100)),
                r(10, 0, 0),
                r(500, 0, 0),
                NOW
            ),
            Ageing::Fine
        );
        assert!(matches!(
            ageing(None, r(10, 0, 0), r(20, 0, 3), NOW),
            Ageing::ReplaceNow { .. }
        ));
        assert!(
            matches!(ageing(None, r(10, 2, 0), r(20, 9, 0), NOW), Ageing::ReplaceNow { why } if why.starts_with("7 more"))
        );
        assert!(matches!(
            ageing(None, None, r(40_000, 0, 0), NOW),
            Ageing::PlanReplacement { .. }
        ));
        assert_eq!(
            ageing(Some(NOW - Duration::days(365 * 6)), None, None, NOW),
            Ageing::PlanReplacement {
                why: "in use for 6 years".into()
            }
        );
    }

    proptest! {
        #[test]
        fn growth_follows_a_straight_line(base in 0u64..1_000_000_000, per in 0u64..100_000_000, n in 2usize..40) {
            let s: Vec<_> = (0..n).map(|d| (NOW - Duration::days((n - 1 - d) as i64), base + d as u64 * per)).collect();
            let g = growth_per_day(&s, NOW, Duration::days(90)).unwrap();
            prop_assert!((g - per as f64).abs() <= 1e-6 * (per as f64).max(1.0) + 1e-3, "{} vs {}", g, per);
        }

        #[test]
        fn a_disk_with_pending_sectors_is_always_replaced(h in 0u64..100_000, re in 0u64..100, p in 1u64..100) {
            let r = Some(Reading { power_on_hours: Some(h), reallocated: Some(re), pending: Some(p) });
            prop_assert!(
                matches!(ageing(None, r, r, NOW), Ageing::ReplaceNow { .. }),
                "pending sectors must mean replace now"
            );
        }
    }
}
