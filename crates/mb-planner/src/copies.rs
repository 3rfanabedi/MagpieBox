//! Copy-count rules (Phase 8): does a backup job have enough good copies,
//! in enough places? A job has no rule until an admin sets one (owner,
//! 2026-11-03: no default); without one the copies are only listed.
//!
//! A copy is the job's repository on one destination. It counts when it
//! can be used (not retired, lost or quarantined), its last verification
//! did not find damage, its newest snapshot is recent enough and, if the
//! rule asks, it was verified recently. The rule then asks for enough
//! counted copies, on enough sites, offsite and offline (USB disks: out of
//! reach of whatever hits the hub). Pure: the hub gathers the facts.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

/// What a job requires. Every count is among the copies that count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyRule {
    /// Copies, each on a different destination.
    pub copies: u32,
    /// Different sites (this hub's and linked hubs').
    #[serde(default)]
    pub sites: u32,
    /// Copies away from this site: at a linked hub, in the cloud, or on a
    /// destination marked as kept offsite.
    #[serde(default)]
    pub offsite: u32,
    /// Copies on USB disks (offline between backups).
    #[serde(default)]
    pub offline: u32,
    /// A copy counts only while its newest snapshot is at most this old.
    #[serde(default)]
    pub max_age_hours: Option<u32>,
    /// …and only if it was verified without damage this recently.
    #[serde(default)]
    pub verified_within_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("ask for 1 to 20 copies")]
    Copies,
    #[error("{0} cannot be more than the number of copies")]
    MoreThanCopies(&'static str),
    #[error("{0} must be at least 1")]
    Zero(&'static str),
}

impl CopyRule {
    pub fn validate(&self) -> Result<(), RuleError> {
        if !(1..=20).contains(&self.copies) {
            return Err(RuleError::Copies);
        }
        for (n, what) in [
            (self.sites, "sites"),
            (self.offsite, "offsite copies"),
            (self.offline, "offline copies"),
        ] {
            if n > self.copies {
                return Err(RuleError::MoreThanCopies(what));
            }
        }
        if self.max_age_hours == Some(0) {
            return Err(RuleError::Zero("the maximum age"));
        }
        if self.verified_within_days == Some(0) {
            return Err(RuleError::Zero("the verification age"));
        }
        Ok(())
    }

    /// The rule in words, e.g. "3 copies on 2 sites, 1 offsite".
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{} {}",
            self.copies,
            if self.copies == 1 { "copy" } else { "copies" }
        );
        if self.sites > 1 {
            s.push_str(&format!(" on {} sites", self.sites));
        }
        let mut extra = Vec::new();
        if self.offsite > 0 {
            extra.push(format!("{} offsite", self.offsite));
        }
        if self.offline > 0 {
            extra.push(format!("{} offline", self.offline));
        }
        if let Some(h) = self.max_age_hours {
            extra.push(format!("none older than {}", hours(h)));
        }
        if let Some(d) = self.verified_within_days {
            extra.push(format!("verified within {d} days"));
        }
        if !extra.is_empty() {
            s.push_str(", ");
            s.push_str(&extra.join(", "));
        }
        s
    }
}

fn hours(h: u32) -> String {
    if h.is_multiple_of(24) {
        let d = h / 24;
        format!("{d} {}", if d == 1 { "day" } else { "days" })
    } else {
        format!("{h} h")
    }
}

/// The facts about one copy, gathered by the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub destination: String,
    pub site: String,
    pub offsite: bool,
    pub offline: bool,
    /// Newest snapshot in it (`None`: no snapshot yet).
    pub newest: Option<OffsetDateTime>,
    /// Last verification and whether it passed.
    pub verified: Option<(OffsetDateTime, bool)>,
    /// Why it cannot be used at all (retired, lost, quarantined, removed).
    pub unusable: Option<String>,
}

/// Why a copy does not count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum NotCounted {
    Unusable { detail: String },
    Damaged,
    NoSnapshot,
    TooOld { hours: i64 },
    NotVerified,
}

impl NotCounted {
    pub fn describe(&self) -> String {
        match self {
            NotCounted::Unusable { detail } => detail.clone(),
            NotCounted::Damaged => "its last verification found damage".into(),
            NotCounted::NoSnapshot => "no snapshot yet".into(),
            NotCounted::TooOld { hours: h } => format!(
                "its newest snapshot is {} old",
                hours(u32::try_from(*h).unwrap_or(u32::MAX))
            ),
            NotCounted::NotVerified => "not verified recently enough".into(),
        }
    }
}

/// What the rule is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "need", rename_all = "snake_case")]
pub enum Shortfall {
    Copies { have: u32, want: u32 },
    Sites { have: u32, want: u32 },
    Offsite { have: u32, want: u32 },
    Offline { have: u32, want: u32 },
}

impl Shortfall {
    pub fn describe(&self) -> String {
        let (have, want, what) = match self {
            Shortfall::Copies { have, want } => (have, want, "copies"),
            Shortfall::Sites { have, want } => (have, want, "sites"),
            Shortfall::Offsite { have, want } => (have, want, "offsite copies"),
            Shortfall::Offline { have, want } => (have, want, "offline copies"),
        };
        format!("{have} of {want} {what}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// No rule: the copies are only listed.
    NoRule,
    Met,
    NotMet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub status: Status,
    /// Per copy, in input order: `None` when it counts.
    pub copies: Vec<Option<NotCounted>>,
    pub shortfalls: Vec<Shortfall>,
}

impl Assessment {
    pub fn counted(&self) -> usize {
        self.copies.iter().filter(|c| c.is_none()).count()
    }
}

fn counts(rule: Option<&CopyRule>, c: &Copy, now: OffsetDateTime) -> Option<NotCounted> {
    if let Some(d) = &c.unusable {
        return Some(NotCounted::Unusable { detail: d.clone() });
    }
    if matches!(c.verified, Some((_, false))) {
        return Some(NotCounted::Damaged);
    }
    let Some(newest) = c.newest else {
        return Some(NotCounted::NoSnapshot);
    };
    if let Some(h) = rule.and_then(|r| r.max_age_hours) {
        let age = now - newest;
        if age > Duration::hours(i64::from(h)) {
            return Some(NotCounted::TooOld {
                hours: age.whole_hours(),
            });
        }
    }
    if let Some(d) = rule.and_then(|r| r.verified_within_days) {
        let recent = c
            .verified
            .is_some_and(|(at, ok)| ok && now - at <= Duration::days(i64::from(d)));
        if !recent {
            return Some(NotCounted::NotVerified);
        }
    }
    None
}

/// Assess one job's copies against its rule. Copies on the same
/// destination count once (the first one given).
pub fn assess(rule: Option<&CopyRule>, copies: &[Copy], now: OffsetDateTime) -> Assessment {
    let mut seen: Vec<&str> = Vec::new();
    let per: Vec<Option<NotCounted>> = copies
        .iter()
        .map(|c| {
            if seen.contains(&c.destination.as_str()) {
                return Some(NotCounted::Unusable {
                    detail: "the same destination as another copy".into(),
                });
            }
            seen.push(&c.destination);
            counts(rule, c, now)
        })
        .collect();
    let Some(rule) = rule else {
        return Assessment {
            status: Status::NoRule,
            copies: per,
            shortfalls: Vec::new(),
        };
    };
    let good: Vec<&Copy> = copies
        .iter()
        .zip(&per)
        .filter(|(_, w)| w.is_none())
        .map(|(c, _)| c)
        .collect();
    let n = |f: &dyn Fn(&Copy) -> bool| {
        u32::try_from(good.iter().filter(|c| f(c)).count()).unwrap_or(u32::MAX)
    };
    let mut sites: Vec<&str> = good.iter().map(|c| c.site.as_str()).collect();
    sites.sort_unstable();
    sites.dedup();
    let have_sites = u32::try_from(sites.len()).unwrap_or(u32::MAX);
    let mut shortfalls = Vec::new();
    let all = n(&|_| true);
    if all < rule.copies {
        shortfalls.push(Shortfall::Copies {
            have: all,
            want: rule.copies,
        });
    }
    if have_sites < rule.sites {
        shortfalls.push(Shortfall::Sites {
            have: have_sites,
            want: rule.sites,
        });
    }
    let off = n(&|c| c.offsite);
    if off < rule.offsite {
        shortfalls.push(Shortfall::Offsite {
            have: off,
            want: rule.offsite,
        });
    }
    let line = n(&|c| c.offline);
    if line < rule.offline {
        shortfalls.push(Shortfall::Offline {
            have: line,
            want: rule.offline,
        });
    }
    Assessment {
        status: if shortfalls.is_empty() {
            Status::Met
        } else {
            Status::NotMet
        },
        copies: per,
        shortfalls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-11-03 12:00 UTC);

    fn copy(dest: &str, site: &str) -> Copy {
        Copy {
            destination: dest.into(),
            site: site.into(),
            offsite: false,
            offline: false,
            newest: Some(NOW - Duration::hours(2)),
            verified: Some((NOW - Duration::days(1), true)),
            unusable: None,
        }
    }

    fn rule_321() -> CopyRule {
        CopyRule {
            copies: 2,
            sites: 0,
            offsite: 1,
            offline: 0,
            max_age_hours: Some(48),
            verified_within_days: None,
        }
    }

    #[test]
    fn three_two_one() {
        let nas = copy("nas", "a");
        let mut cloud = copy("s3", "a");
        cloud.offsite = true;
        let a = assess(Some(&rule_321()), &[nas.clone(), cloud.clone()], NOW);
        assert_eq!(a.status, Status::Met);
        assert_eq!(a.counted(), 2);

        // Only the NAS: one copy short, and nothing offsite.
        let a = assess(Some(&rule_321()), std::slice::from_ref(&nas), NOW);
        assert_eq!(a.status, Status::NotMet);
        assert_eq!(
            a.shortfalls,
            vec![
                Shortfall::Copies { have: 1, want: 2 },
                Shortfall::Offsite { have: 0, want: 1 }
            ]
        );
        assert_eq!(a.shortfalls[0].describe(), "1 of 2 copies");

        // The cloud copy is a week old: it no longer counts.
        cloud.newest = Some(NOW - Duration::days(7));
        let a = assess(Some(&rule_321()), &[nas, cloud], NOW);
        assert_eq!(a.status, Status::NotMet);
        assert_eq!(a.copies[1], Some(NotCounted::TooOld { hours: 168 }));
        assert_eq!(
            a.copies[1].as_ref().unwrap().describe(),
            "its newest snapshot is 7 days old"
        );
    }

    #[test]
    fn what_does_not_count() {
        let mut r = rule_321();
        r.verified_within_days = Some(30);
        let mut lost = copy("d1", "a");
        lost.unusable = Some("MBX-02 is marked lost".into());
        let mut damaged = copy("d2", "a");
        damaged.verified = Some((NOW, false));
        let mut empty = copy("d3", "a");
        empty.newest = None;
        let mut unverified = copy("d4", "a");
        unverified.verified = Some((NOW - Duration::days(40), true));
        let dup = copy("d5", "a");
        let a = assess(
            Some(&r),
            &[lost, damaged, empty, unverified, dup.clone(), dup],
            NOW,
        );
        assert_eq!(
            a.copies,
            vec![
                Some(NotCounted::Unusable {
                    detail: "MBX-02 is marked lost".into()
                }),
                Some(NotCounted::Damaged),
                Some(NotCounted::NoSnapshot),
                Some(NotCounted::NotVerified),
                None,
                Some(NotCounted::Unusable {
                    detail: "the same destination as another copy".into()
                }),
            ]
        );
    }

    #[test]
    fn no_rule_lists_only() {
        let a = assess(None, &[copy("nas", "a")], NOW);
        assert_eq!(a.status, Status::NoRule);
        assert!(a.shortfalls.is_empty());
        assert_eq!(a.copies, vec![None]);
    }

    #[test]
    fn sites_offline_and_words() {
        let r = CopyRule {
            copies: 3,
            sites: 2,
            offsite: 1,
            offline: 1,
            max_age_hours: Some(24),
            verified_within_days: Some(30),
        };
        assert_eq!(
            r.describe(),
            "3 copies on 2 sites, 1 offsite, 1 offline, none older than 1 day, verified within 30 days"
        );
        let mut usb = copy("usb", "a");
        usb.offline = true;
        let mut branch = copy("branch", "b");
        branch.offsite = true;
        let a = assess(Some(&r), &[copy("nas", "a"), usb, branch], NOW);
        assert_eq!(a.status, Status::Met, "{:?}", a.shortfalls);
        assert!(r.validate().is_ok());
        let bad = CopyRule {
            sites: 4,
            ..r.clone()
        };
        assert_eq!(bad.validate(), Err(RuleError::MoreThanCopies("sites")));
        assert_eq!(
            CopyRule { copies: 0, ..r }.validate(),
            Err(RuleError::Copies)
        );
    }

    fn arb_copy() -> impl Strategy<Value = Copy> {
        (
            0..6u8,
            0..3u8,
            any::<bool>(),
            any::<bool>(),
            proptest::option::of(0..400i64),
            proptest::option::of((0..90i64, any::<bool>())),
            any::<bool>(),
        )
            .prop_map(|(d, s, off, line, age, ver, bad)| Copy {
                destination: format!("d{d}"),
                site: format!("s{s}"),
                offsite: off,
                offline: line,
                newest: age.map(|h| NOW - Duration::hours(h)),
                verified: ver.map(|(days, ok)| (NOW - Duration::days(days), ok)),
                unusable: bad.then(|| "retired".to_string()),
            })
    }

    fn arb_rule() -> impl Strategy<Value = CopyRule> {
        (
            1..5u32,
            0..4u32,
            0..4u32,
            0..4u32,
            proptest::option::of(1..300u32),
            proptest::option::of(1..60u32),
        )
            .prop_map(|(copies, s, o, l, age, ver)| CopyRule {
                copies,
                sites: s.min(copies),
                offsite: o.min(copies),
                offline: l.min(copies),
                max_age_hours: age,
                verified_within_days: ver,
            })
    }

    proptest! {
        #[test]
        fn met_exactly_when_nothing_is_short(r in arb_rule(), cs in proptest::collection::vec(arb_copy(), 0..8)) {
            let a = assess(Some(&r), &cs, NOW);
            prop_assert_eq!(a.status == Status::Met, a.shortfalls.is_empty());
            prop_assert_eq!(a.copies.len(), cs.len());
            prop_assert!(a.counted() <= cs.len());
        }

        #[test]
        fn bad_copies_never_count(r in arb_rule(), cs in proptest::collection::vec(arb_copy(), 0..8)) {
            let a = assess(Some(&r), &cs, NOW);
            for (c, w) in cs.iter().zip(&a.copies) {
                if c.unusable.is_some() || matches!(c.verified, Some((_, false))) || c.newest.is_none() {
                    prop_assert!(w.is_some(), "{:?} counted", c);
                }
                if let (Some(h), Some(n)) = (r.max_age_hours, c.newest)
                    && NOW - n > Duration::hours(i64::from(h))
                {
                    prop_assert!(w.is_some(), "stale {:?} counted", c);
                }
            }
        }

        #[test]
        fn a_good_new_copy_never_makes_it_worse(
            r in arb_rule(),
            cs in proptest::collection::vec(arb_copy(), 0..6),
            site in 0..3u8, off in any::<bool>(), line in any::<bool>(),
        ) {
            let before = assess(Some(&r), &cs, NOW);
            let mut more = cs.clone();
            more.push(Copy {
                destination: "fresh".into(),
                site: format!("s{site}"),
                offsite: off,
                offline: line,
                newest: Some(NOW),
                verified: Some((NOW, true)),
                unusable: None,
            });
            let after = assess(Some(&r), &more, NOW);
            prop_assert!(after.shortfalls.len() <= before.shortfalls.len());
            if before.status == Status::Met {
                prop_assert_eq!(after.status, Status::Met);
            }
        }
    }
}
