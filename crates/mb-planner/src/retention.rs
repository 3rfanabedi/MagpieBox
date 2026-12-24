//! Retention marking (plan B.7.3).
//!
//! Each repository (one source on one disk) gets the source's policy, with
//! restic's `forget` semantics: snapshots newest first; a rule keeps a
//! snapshot when it is the newest one in a bucket (hour, day, ISO week,
//! month, year) the rule has not used yet, until its count runs out.
//! Buckets are computed in UTC, so results do not depend on the hub's
//! time zone.
//!
//! MagpieBox's guards come on top and always win:
//! * the newest `keep_newest` complete snapshots of the source, across all
//!   disks, are never expired;
//! * nothing younger than `min_age` is expired.
//!
//! Offline disks cannot be pruned now, so the result only *marks* snapshots;
//! the hub forgets and prunes them the next time that disk is plugged in.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime, UtcOffset};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub keep_last: u32,
    pub keep_hourly: u32,
    pub keep_daily: u32,
    pub keep_weekly: u32,
    pub keep_monthly: u32,
    pub keep_yearly: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("a policy must keep something: set at least one keep rule above 0")]
    KeepsNothing,
    #[error("{0} is too large (maximum 10000)")]
    TooLarge(&'static str),
}

impl Policy {
    pub fn validate(&self) -> Result<(), PolicyError> {
        let rules = self.rules();
        if rules.iter().all(|(_, n)| *n == 0) {
            return Err(PolicyError::KeepsNothing);
        }
        if let Some((r, _)) = rules.iter().find(|(_, n)| *n > 10_000) {
            return Err(PolicyError::TooLarge(r.field()));
        }
        Ok(())
    }

    fn rules(&self) -> [(Rule, u32); 6] {
        [
            (Rule::Last, self.keep_last),
            (Rule::Hourly, self.keep_hourly),
            (Rule::Daily, self.keep_daily),
            (Rule::Weekly, self.keep_weekly),
            (Rule::Monthly, self.keep_monthly),
            (Rule::Yearly, self.keep_yearly),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guards {
    /// Never expire the newest N complete snapshots of a source (all disks).
    pub keep_newest: u32,
    /// Never expire anything younger than this.
    #[serde(with = "secs")]
    pub min_age: Duration,
}

impl Default for Guards {
    /// Decision 2026-10-25: newest 3, nothing younger than 7 days.
    fn default() -> Self {
        Guards {
            keep_newest: 3,
            min_age: Duration::days(7),
        }
    }
}

mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(d.whole_seconds())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        Ok(Duration::seconds(i64::deserialize(d)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Last,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Rule {
    fn field(self) -> &'static str {
        match self {
            Rule::Last => "keep_last",
            Rule::Hourly => "keep_hourly",
            Rule::Daily => "keep_daily",
            Rule::Weekly => "keep_weekly",
            Rule::Monthly => "keep_monthly",
            Rule::Yearly => "keep_yearly",
        }
    }

    fn bucket(self, t: OffsetDateTime, index: usize) -> (i32, u32, u32) {
        let t = t.to_offset(UtcOffset::UTC);
        match self {
            Rule::Last => (0, 0, u32::try_from(index).unwrap_or(u32::MAX)),
            Rule::Hourly => (t.year(), t.ordinal().into(), t.hour().into()),
            Rule::Daily => (t.year(), t.ordinal().into(), 0),
            Rule::Weekly => {
                let (y, w, _) = t.to_iso_week_date();
                (y, w.into(), 0)
            }
            Rule::Monthly => (t.year(), u8::from(t.month()).into(), 0),
            Rule::Yearly => (t.year(), 0, 0),
        }
    }
}

/// A snapshot of one source, on one of its repositories (disks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snap {
    pub id: String,
    /// Repository (disk) it lives in; the policy applies per repository.
    pub repo: String,
    pub time: OffsetDateTime,
    /// Complete (not partial) and not on a quarantined disk. Only complete
    /// snapshots count for the newest-N guard.
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "rule")]
pub enum Reason {
    Rule(Rule),
    NewestGuard,
    TooYoung,
    /// A change log after a kept full backup (point in time).
    FollowsBackup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub id: String,
    pub repo: String,
    pub keep: bool,
    /// Why it is kept; empty when it expires.
    pub reasons: Vec<Reason>,
}

fn newest_first(a: &Snap, b: &Snap) -> std::cmp::Ordering {
    b.time.cmp(&a.time).then_with(|| a.id.cmp(&b.id))
}

/// Mark every snapshot of one source as kept or expired. Same input in any
/// order gives the same output (sorted by repository, newest first).
pub fn mark(
    policy: &Policy,
    guards: &Guards,
    now: OffsetDateTime,
    snaps: &[Snap],
) -> Vec<Decision> {
    let mut all: Vec<&Snap> = snaps.iter().collect();
    all.sort_by(|a, b| newest_first(a, b));
    let protected: Vec<&str> = all
        .iter()
        .filter(|s| s.complete)
        .take(guards.keep_newest as usize)
        .map(|s| s.id.as_str())
        .collect();

    let mut by_repo: BTreeMap<&str, Vec<&Snap>> = BTreeMap::new();
    for s in &all {
        by_repo.entry(s.repo.as_str()).or_default().push(s);
    }

    let mut out = Vec::with_capacity(snaps.len());
    for (_, list) in by_repo {
        let mut reasons: Vec<Vec<Reason>> = vec![Vec::new(); list.len()];
        for (rule, count) in policy.rules() {
            let mut left = count;
            let mut last = None;
            for (i, s) in list.iter().enumerate() {
                if left == 0 {
                    break;
                }
                let b = rule.bucket(s.time, i);
                if last != Some(b) {
                    reasons[i].push(Reason::Rule(rule));
                    last = Some(b);
                    left -= 1;
                }
            }
        }
        for (s, mut why) in list.into_iter().zip(reasons) {
            if protected.contains(&s.id.as_str()) {
                why.push(Reason::NewestGuard);
            }
            if now - s.time < guards.min_age {
                why.push(Reason::TooYoung);
            }
            out.push(Decision {
                id: s.id.clone(),
                repo: s.repo.clone(),
                keep: !why.is_empty(),
                reasons: why,
            });
        }
    }
    out
}

/// A point-in-time source's change log (each run's log snapshot) is not
/// thinned by the policy: replaying needs every log after a full backup.
/// On each repository a log is kept while it is newer than the oldest
/// full backup kept there (and the newest log always); older ones expire
/// with the backups they followed.
pub fn follow(bases: &[(Decision, OffsetDateTime)], logs: &[Snap]) -> Vec<Decision> {
    let mut oldest: BTreeMap<&str, OffsetDateTime> = BTreeMap::new();
    for (d, t) in bases.iter().filter(|(d, _)| d.keep) {
        let o = oldest.entry(d.repo.as_str()).or_insert(*t);
        if *t < *o {
            *o = *t;
        }
    }
    let mut newest: BTreeMap<&str, &Snap> = BTreeMap::new();
    for l in logs {
        let n = newest.entry(l.repo.as_str()).or_insert(l);
        if newest_first(l, n).is_lt() {
            *n = l;
        }
    }
    logs.iter()
        .map(|l| {
            let follows = oldest.get(l.repo.as_str()).is_some_and(|o| l.time >= *o);
            let last = newest.get(l.repo.as_str()).is_some_and(|n| n.id == l.id);
            Decision {
                id: l.id.clone(),
                repo: l.repo.clone(),
                keep: follows || last,
                reasons: if follows || last {
                    vec![Reason::FollowsBackup]
                } else {
                    Vec::new()
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use time::macros::datetime;

    fn snap(id: &str, repo: &str, t: OffsetDateTime) -> Snap {
        Snap {
            id: id.into(),
            repo: repo.into(),
            time: t,
            complete: true,
        }
    }

    const NO_GUARDS: Guards = Guards {
        keep_newest: 0,
        min_age: Duration::ZERO,
    };

    fn kept(d: &[Decision]) -> Vec<&str> {
        d.iter().filter(|d| d.keep).map(|d| d.id.as_str()).collect()
    }

    #[test]
    fn daily_keeps_newest_per_day() {
        let s = [
            snap("a", "r", datetime!(2026-10-01 08:00 UTC)),
            snap("b", "r", datetime!(2026-10-01 20:00 UTC)),
            snap("c", "r", datetime!(2026-10-02 09:00 UTC)),
            snap("d", "r", datetime!(2026-10-03 09:00 UTC)),
        ];
        let p = Policy {
            keep_daily: 2,
            ..Default::default()
        };
        let d = mark(&p, &NO_GUARDS, datetime!(2026-10-25 0:00 UTC), &s);
        assert_eq!(kept(&d), ["d", "c"]);
    }

    #[test]
    fn rules_combine_like_restic() {
        // One snapshot per day for 60 days.
        let start = datetime!(2026-01-01 12:00 UTC);
        let s: Vec<_> = (0..60)
            .map(|i| snap(&format!("s{i:02}"), "r", start + Duration::days(i)))
            .collect();
        let p = Policy {
            keep_last: 1,
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 3,
            ..Default::default()
        };
        let d = mark(&p, &NO_GUARDS, start + Duration::days(90), &s);
        let k = kept(&d);
        // 7 days, plus the newest snapshot of 3 older ISO weeks (the newest
        // week is already covered), plus the end of January.
        assert_eq!(k.len(), 7 + 3 + 1, "{k:?}");
        assert!(k.contains(&"s59") && k.contains(&"s30"));
        let why = &d.iter().find(|x| x.id == "s59").unwrap().reasons;
        assert!(
            why.contains(&Reason::Rule(Rule::Last)) && why.contains(&Reason::Rule(Rule::Monthly))
        );
    }

    #[test]
    fn guards_win() {
        let now = datetime!(2026-10-25 12:00 UTC);
        let s = [
            snap("old", "r", now - Duration::days(30)),
            snap("mid", "r", now - Duration::days(10)),
            Snap {
                complete: false,
                ..snap("partial", "r", now - Duration::days(9))
            },
            snap("young", "r", now - Duration::days(1)),
        ];
        let p = Policy {
            keep_last: 1,
            ..Default::default()
        };
        let g = Guards {
            keep_newest: 2,
            min_age: Duration::days(7),
        };
        let d = mark(&p, &g, now, &s);
        // young: rule + guard + too young; mid: newest-2 guard (the partial
        // one does not count); old and partial expire.
        assert_eq!(kept(&d), ["young", "mid"]);
    }

    #[test]
    fn policy_applies_per_repository_guard_across_all() {
        let now = datetime!(2026-10-25 12:00 UTC);
        let s = [
            snap("a1", "A", now - Duration::days(40)),
            snap("a2", "A", now - Duration::days(20)),
            snap("b1", "B", now - Duration::days(30)),
            snap("b2", "B", now - Duration::days(10)),
        ];
        let p = Policy {
            keep_last: 1,
            ..Default::default()
        };
        let g = Guards {
            keep_newest: 2,
            min_age: Duration::ZERO,
        };
        // Policy keeps a2 and b2; the guard additionally keeps the 2 newest
        // overall: b2 and a2. a1 and b1 expire.
        let d = mark(&p, &g, now, &s);
        assert_eq!(kept(&d), ["a2", "b2"]);
    }

    #[test]
    fn validation() {
        assert_eq!(Policy::default().validate(), Err(PolicyError::KeepsNothing));
        assert!(
            Policy {
                keep_yearly: 1,
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            Policy {
                keep_daily: 10_001,
                ..Default::default()
            }
            .validate(),
            Err(PolicyError::TooLarge("keep_daily"))
        );
    }

    fn arb_policy() -> impl Strategy<Value = Policy> {
        (0u32..5, 0u32..5, 0u32..10, 0u32..6, 0u32..6, 0u32..3).prop_map(|(l, h, d, w, m, y)| {
            Policy {
                keep_last: l,
                keep_hourly: h,
                keep_daily: d,
                keep_weekly: w,
                keep_monthly: m,
                keep_yearly: y,
            }
        })
    }

    fn arb_snaps() -> impl Strategy<Value = Vec<Snap>> {
        prop::collection::vec((0i64..400 * 24, 0usize..3, any::<bool>()), 0..60).prop_map(|v| {
            let base = datetime!(2025-01-01 0:00 UTC);
            v.into_iter()
                .enumerate()
                .map(|(i, (h, r, c))| Snap {
                    id: format!("id{i:03}"),
                    repo: ["A", "B", "C"][r].into(),
                    time: base + Duration::hours(h),
                    complete: c,
                })
                .collect()
        })
    }

    fn arb_guards() -> impl Strategy<Value = Guards> {
        (0u32..5, 0i64..30).prop_map(|(n, d)| Guards {
            keep_newest: n,
            min_age: Duration::days(d),
        })
    }

    const NOW: OffsetDateTime = datetime!(2026-02-15 0:00 UTC);

    proptest! {
        #[test]
        fn every_snapshot_gets_exactly_one_decision(p in arb_policy(), g in arb_guards(), s in arb_snaps()) {
            let d = mark(&p, &g, NOW, &s);
            prop_assert_eq!(d.len(), s.len());
            let mut ids: Vec<_> = d.iter().map(|x| x.id.clone()).collect();
            ids.sort();
            ids.dedup();
            prop_assert_eq!(ids.len(), s.len());
            for x in &d {
                prop_assert_eq!(x.keep, !x.reasons.is_empty());
            }
        }

        #[test]
        fn input_order_does_not_matter(p in arb_policy(), g in arb_guards(), s in arb_snaps()) {
            let mut r = s.clone();
            r.reverse();
            prop_assert_eq!(mark(&p, &g, NOW, &s), mark(&p, &g, NOW, &r));
        }

        #[test]
        fn guards_are_never_violated(p in arb_policy(), g in arb_guards(), s in arb_snaps()) {
            let d = mark(&p, &g, NOW, &s);
            let mut complete: Vec<&Snap> = s.iter().filter(|x| x.complete).collect();
            complete.sort_by(|a, b| newest_first(a, b));
            for c in complete.iter().take(g.keep_newest as usize) {
                prop_assert!(d.iter().any(|x| x.id == c.id && x.keep));
            }
            for x in s.iter().filter(|x| NOW - x.time < g.min_age) {
                prop_assert!(d.iter().any(|y| y.id == x.id && y.keep));
            }
        }

        #[test]
        fn newest_of_each_repository_survives_a_valid_policy(p in arb_policy(), s in arb_snaps()) {
            prop_assume!(p.validate().is_ok());
            let d = mark(&p, &NO_GUARDS, NOW, &s);
            for repo in ["A", "B", "C"] {
                if let Some(newest) = s.iter().filter(|x| x.repo == repo).min_by(|a, b| newest_first(a, b)) {
                    prop_assert!(d.iter().any(|x| x.id == newest.id && x.keep));
                }
            }
        }

        #[test]
        fn rules_never_keep_more_than_their_counts(p in arb_policy(), s in arb_snaps()) {
            let d = mark(&p, &NO_GUARDS, NOW, &s);
            let total: u32 = p.rules().iter().map(|(_, n)| n).sum();
            for repo in ["A", "B", "C"] {
                let k = d.iter().filter(|x| x.repo == repo && x.keep).count();
                prop_assert!(k as u32 <= total);
            }
        }

        #[test]
        fn marking_again_keeps_everything_kept(p in arb_policy(), s in arb_snaps()) {
            let d = mark(&p, &NO_GUARDS, NOW, &s);
            let survivors: Vec<Snap> = s.iter().filter(|x| d.iter().any(|y| y.id == x.id && y.keep)).cloned().collect();
            let again = mark(&p, &NO_GUARDS, NOW, &survivors);
            prop_assert!(again.iter().all(|x| x.keep));
        }
    }

    #[test]
    fn change_logs_follow_the_oldest_kept_backup() {
        let t = |h: i64| datetime!(2026-10-30 00:00 UTC) + Duration::hours(h);
        let kept = |id: &str, repo: &str, keep: bool, h: i64| {
            (
                Decision {
                    id: id.into(),
                    repo: repo.into(),
                    keep,
                    reasons: Vec::new(),
                },
                t(h),
            )
        };
        let bases = [kept("b0", "r", false, 0), kept("b1", "r", true, 10)];
        let logs = [
            snap("l5", "r", t(5)),
            snap("l11", "r", t(11)),
            snap("l12", "r", t(12)),
            snap("x1", "other", t(1)),
        ];
        let d = follow(&bases, &logs);
        let keep = |id: &str| d.iter().find(|x| x.id == id).map(|x| x.keep);
        assert_eq!(keep("l5"), Some(false), "before the oldest kept backup");
        assert_eq!(keep("l11"), Some(true));
        assert_eq!(keep("l12"), Some(true));
        assert_eq!(
            keep("x1"),
            Some(true),
            "the newest log of a repository stays"
        );
    }
}
