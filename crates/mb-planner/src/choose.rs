//! Destination selection (plan B.7.2): which disk to ask for (or which
//! online destination to use) for the jobs that are due, and why.
//!
//! 1. Each job needs an estimated number of bytes ([`estimate_needed`]).
//! 2. A destination is eligible for a job when the job's schedule allows
//!    it, it is in service and not failing, and free + reclaimable space
//!    covers the job (×1.1) on top of what is already planned there.
//! 3. Eligible destinations are scored (integers, so ties are exact):
//!    available now (a plugged-in disk or an online destination), rotation
//!    (longest unused first), redundancy (lacks the source's latest
//!    snapshot), capacity fit (smallest that fits), health, and a cooldown
//!    for the destination the source used last time.
//! 4. Greedy packing: the destination serving the most score (usually the
//!    most jobs) is chosen first, its jobs removed, repeat. Ties break on
//!    the destination id. Same input, any order → same plan.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Offline disk that must be plugged in.
    Removable,
    /// Reachable whenever the hub runs a job.
    Online,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ok,
    Unknown,
    Warning,
    Failing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    pub id: String,
    pub name: String,
    pub class: Class,
    /// Not quarantined, retired, lost or disabled.
    pub in_service: bool,
    pub health: Health,
    /// Plugged in and ready (removable) / reachable (online).
    pub available_now: bool,
    pub free_bytes: Option<u64>,
    pub reclaimable_bytes: u64,
    /// Days since it was last plugged in / used; `None` = never.
    pub idle_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DueJob {
    /// Identifies the job (e.g. the schedule occurrence).
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    /// Destinations this job's schedule allows.
    pub targets: Vec<String>,
    /// Per destination: bytes needed there (a first backup needs the full
    /// size, later ones only the changes). Missing → `default_needed`.
    pub needed: BTreeMap<String, u64>,
    pub default_needed: u64,
    /// Where the source's previous backup went.
    pub last_destination: Option<String>,
    /// Destinations that already hold the source's newest snapshot.
    pub has_latest: Vec<String>,
}

impl DueJob {
    fn need_on(&self, dest: &str) -> u64 {
        self.needed
            .get(dest)
            .copied()
            .unwrap_or(self.default_needed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Weights {
    pub available_now: i64,
    pub per_idle_day: i64,
    pub max_idle_days: u32,
    pub lacks_latest: i64,
    pub same_as_last: i64,
    pub health_warning: i64,
    pub health_unknown: i64,
    /// Penalty per doubling of free space beyond what is needed.
    pub per_doubling_spare: i64,
    pub max_spare_penalty: i64,
    /// Space margin, in percent of the estimate.
    pub margin_percent: u64,
}

impl Default for Weights {
    fn default() -> Self {
        Weights {
            available_now: 1000,
            per_idle_day: 2,
            max_idle_days: 90,
            lacks_latest: 100,
            same_as_last: -150,
            health_warning: -200,
            health_unknown: -50,
            per_doubling_spare: -10,
            max_spare_penalty: -100,
            margin_percent: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alternative {
    pub destination: String,
    pub score: i64,
    pub jobs: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub destination: String,
    pub destination_name: String,
    pub class: Class,
    pub available_now: bool,
    pub jobs: Vec<String>,
    /// Planned bytes on this destination, safety margin included.
    pub estimated_bytes: u64,
    pub score: i64,
    pub reason: String,
    /// Other eligible destinations for the same jobs, best first.
    pub alternatives: Vec<Alternative>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unplaced {
    pub job: String,
    /// Why each allowed destination was rejected.
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub choices: Vec<Choice>,
    pub unplaced: Vec<Unplaced>,
}

fn gb(b: u64) -> String {
    let v = b as f64;
    if v >= 1e12 {
        format!("{:.2} TB", v / 1e12)
    } else if v >= 1e9 {
        format!("{:.1} GB", v / 1e9)
    } else {
        format!("{:.0} MB", (v / 1e6).ceil())
    }
}

fn with_margin(need: u64, w: &Weights) -> u64 {
    need + need * w.margin_percent / 100
}

/// Why `d` cannot take `job` on top of `planned` bytes (margins included)
/// already assigned to it, or `None` if it can.
fn rejection(job: &DueJob, d: &Destination, planned: u64, w: &Weights) -> Option<String> {
    if !job.targets.contains(&d.id) {
        return Some(format!("{} is not a target of this schedule", d.name));
    }
    if !d.in_service {
        return Some(format!("{} is out of service", d.name));
    }
    if d.health == Health::Failing {
        return Some(format!("{} is failing", d.name));
    }
    if let Some(free) = d.free_bytes {
        let with_margin = with_margin(job.need_on(&d.id), w);
        let room = (free + d.reclaimable_bytes).saturating_sub(planned);
        if room < with_margin {
            return Some(format!(
                "{} has {} available, {} needed",
                d.name,
                gb(room),
                gb(with_margin)
            ));
        }
    }
    None
}

fn job_score(job: &DueJob, d: &Destination, w: &Weights) -> (i64, Vec<String>) {
    let mut s = 0;
    let mut why = Vec::new();
    match d.idle_days {
        Some(days) => {
            let days = days.min(w.max_idle_days);
            s += i64::from(days) * w.per_idle_day;
            if days > 0 {
                why.push(format!("unused for {days} day(s)"));
            }
        }
        None => {
            s += i64::from(w.max_idle_days) * w.per_idle_day;
            why.push("never used".into());
        }
    }
    if !job.has_latest.contains(&d.id) {
        s += w.lacks_latest;
        why.push(format!(
            "does not have the latest snapshot of {}",
            job.source_name
        ));
    }
    if job.last_destination.as_deref() == Some(d.id.as_str()) {
        s += w.same_as_last;
        why.push(format!("{} went there last time", job.source_name));
    }
    match d.health {
        Health::Warning => {
            s += w.health_warning;
            why.push("health warning".into());
        }
        Health::Unknown => {
            s += w.health_unknown;
            why.push("health unknown".into());
        }
        _ => {}
    }
    if let Some(free) = d.free_bytes {
        let need = job.need_on(&d.id).max(1);
        let mut ratio = (free + d.reclaimable_bytes) / need;
        let mut doublings = 0i64;
        while ratio > 2 {
            ratio /= 2;
            doublings += 1;
        }
        s += (doublings * w.per_doubling_spare).max(w.max_spare_penalty);
    }
    (s, why)
}

/// What a destination could take on in this round.
#[derive(Clone)]
struct Offer<'a> {
    score: i64,
    dest: &'a Destination,
    jobs: Vec<String>,
    bytes: u64,
    why: Vec<String>,
}

/// The jobs `d` can serve now (in job order), its score and why.
fn serve<'a>(jobs: &[&DueJob], d: &'a Destination, w: &Weights) -> Option<Offer<'a>> {
    let mut planned = 0;
    let mut score = 0;
    let mut ids = Vec::new();
    let mut why: Vec<String> = Vec::new();
    for j in jobs {
        if rejection(j, d, planned, w).is_none() {
            planned += with_margin(j.need_on(&d.id), w);
            let (s, mut r) = job_score(j, d, w);
            score += s;
            ids.push(j.id.clone());
            why.append(&mut r);
        }
    }
    if ids.is_empty() {
        return None;
    }
    if d.available_now {
        score += w.available_now;
        why.insert(
            0,
            match d.class {
                Class::Removable => "plugged in now".into(),
                Class::Online => "online".into(),
            },
        );
    }
    why.dedup();
    let mut seen = Vec::new();
    why.retain(|r| {
        let new = !seen.contains(r);
        seen.push(r.clone());
        new
    });
    if let Some(free) = d.free_bytes {
        why.push(format!(
            "{} free for about {} needed",
            gb(free + d.reclaimable_bytes),
            gb(planned)
        ));
    } else {
        why.push("free space not measured yet".into());
    }
    Some(Offer {
        score,
        dest: d,
        jobs: ids,
        bytes: planned,
        why,
    })
}

pub fn plan(jobs: &[DueJob], dests: &[Destination], w: &Weights) -> Plan {
    let mut jobs: Vec<&DueJob> = jobs.iter().collect();
    jobs.sort_by(|a, b| a.id.cmp(&b.id));
    let mut dests: Vec<&Destination> = dests.iter().collect();
    dests.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = Plan::default();
    let mut used: Vec<String> = Vec::new();

    loop {
        let remaining: Vec<&DueJob> = jobs.clone();
        if remaining.is_empty() {
            break;
        }
        let mut options: Vec<Offer<'_>> = dests
            .iter()
            .filter(|d| !used.contains(&d.id))
            .filter_map(|d| serve(&remaining, d, w))
            .collect();
        // More jobs first, then score, then id: deterministic.
        options.sort_by(|a, b| {
            b.jobs
                .len()
                .cmp(&a.jobs.len())
                .then(b.score.cmp(&a.score))
                .then(a.dest.id.cmp(&b.dest.id))
        });
        let Some(best) = options.first().cloned() else {
            break;
        };
        let alternatives = options
            .iter()
            .skip(1)
            .map(|o| Alternative {
                destination: o.dest.id.clone(),
                score: o.score,
                jobs: o.jobs.clone(),
                reason: format!("{}: {}", o.dest.name, o.why.join("; ")),
            })
            .collect();
        let d = best.dest;
        let ids = best.jobs;
        out.choices.push(Choice {
            destination: d.id.clone(),
            destination_name: d.name.clone(),
            class: d.class,
            available_now: d.available_now,
            jobs: ids.clone(),
            estimated_bytes: best.bytes,
            score: best.score,
            reason: format!("{}: {}", d.name, best.why.join("; ")),
            alternatives,
        });
        used.push(d.id.clone());
        jobs.retain(|j| !ids.contains(&j.id));
    }
    for j in jobs {
        let reasons = dests
            .iter()
            .filter(|d| j.targets.contains(&d.id))
            .filter_map(|d| {
                if used.contains(&d.id) {
                    rejection(j, d, 0, w).or_else(|| {
                        Some(format!(
                            "{} is already full with other planned jobs",
                            d.name
                        ))
                    })
                } else {
                    rejection(j, d, 0, w)
                }
            })
            .collect::<Vec<_>>();
        out.unplaced.push(Unplaced {
            job: j.id.clone(),
            reasons: if reasons.is_empty() {
                vec!["the schedule has no destination".into()]
            } else {
                reasons
            },
        });
    }
    out
}

/// Bytes a backup will probably need (plan B.7.2 step 1): the 90th
/// percentile of the last 10 runs' added data × 1.2, at least `minimum`;
/// a first backup to a destination needs the full source size.
pub fn estimate_needed(
    recent_added: &[u64],
    full_size: Option<u64>,
    first_on_destination: bool,
    minimum: u64,
) -> u64 {
    if first_on_destination {
        return full_size.unwrap_or(minimum).max(minimum);
    }
    let mut last: Vec<u64> = recent_added.iter().rev().take(10).copied().collect();
    if last.is_empty() {
        return full_size.unwrap_or(minimum).max(minimum);
    }
    last.sort_unstable();
    let idx = ((last.len() * 9).div_ceil(10)).saturating_sub(1);
    (last[idx] + last[idx] / 5).max(minimum)
}

/// Capacity forecast v1: days until `free` is used up at `bytes_per_day`.
pub fn days_until_full(free: u64, reclaimable: u64, bytes_per_day: u64) -> Option<u64> {
    (bytes_per_day > 0).then(|| (free + reclaimable) / bytes_per_day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const GB: u64 = 1_000_000_000;

    fn disk(id: &str, free_gb: u64, idle: Option<u32>) -> Destination {
        Destination {
            id: id.into(),
            name: id.to_uppercase(),
            class: Class::Removable,
            in_service: true,
            health: Health::Ok,
            available_now: false,
            free_bytes: Some(free_gb * GB),
            reclaimable_bytes: 0,
            idle_days: idle,
        }
    }

    fn job(id: &str, need_gb: u64, targets: &[&str]) -> DueJob {
        DueJob {
            id: id.into(),
            source_id: format!("src-{id}"),
            source_name: id.into(),
            targets: targets.iter().map(|s| s.to_string()).collect(),
            needed: BTreeMap::new(),
            default_needed: need_gb * GB,
            last_destination: None,
            has_latest: vec![],
        }
    }

    #[test]
    fn longest_unused_disk_is_requested() {
        let d = [
            disk("v1", 1000, Some(3)),
            disk("v2", 1000, Some(30)),
            disk("v3", 1000, Some(10)),
        ];
        let p = plan(
            &[job("a", 10, &["v1", "v2", "v3"])],
            &d,
            &Weights::default(),
        );
        assert_eq!(p.choices[0].destination, "v2");
        assert!(
            p.choices[0].reason.contains("unused for 30 day(s)"),
            "{}",
            p.choices[0].reason
        );
        assert_eq!(p.choices[0].alternatives.len(), 2);
    }

    #[test]
    fn a_plugged_in_disk_wins_and_failing_or_full_ones_never() {
        let mut d = [
            disk("v1", 1000, Some(60)),
            disk("v2", 1000, Some(1)),
            disk("v3", 5, Some(90)),
            disk("v4", 1000, Some(90)),
        ];
        d[1].available_now = true;
        d[3].health = Health::Failing;
        let p = plan(
            &[job("a", 10, &["v1", "v2", "v3", "v4"])],
            &d,
            &Weights::default(),
        );
        assert_eq!(p.choices[0].destination, "v2");
        assert!(p.choices[0].reason.starts_with("V2: plugged in now"));
        let alts: Vec<_> = p.choices[0]
            .alternatives
            .iter()
            .map(|a| a.destination.as_str())
            .collect();
        assert_eq!(alts, ["v1"], "v3 too small, v4 failing");
    }

    #[test]
    fn jobs_are_packed_onto_one_disk_when_they_fit() {
        let d = [disk("big", 2000, Some(5)), disk("small", 50, Some(40))];
        let jobs = [
            job("a", 30, &["big", "small"]),
            job("b", 30, &["big", "small"]),
        ];
        let p = plan(&jobs, &d, &Weights::default());
        assert_eq!(p.choices.len(), 1, "one plug-in instead of two: {p:?}");
        assert_eq!(p.choices[0].destination, "big");
        assert_eq!(p.choices[0].jobs, ["a", "b"]);
    }

    #[test]
    fn unplaceable_jobs_say_why() {
        let mut q = disk("q", 1000, None);
        q.in_service = false;
        let d = [disk("tiny", 1, Some(1)), q];
        let p = plan(&[job("a", 10, &["tiny", "q"])], &d, &Weights::default());
        assert!(p.choices.is_empty());
        assert_eq!(p.unplaced[0].reasons.len(), 2);
        assert!(
            p.unplaced[0]
                .reasons
                .iter()
                .any(|r| r.contains("out of service"))
        );
        assert!(p.unplaced[0].reasons.iter().any(|r| r.contains("needed")));
    }

    #[test]
    fn redundancy_and_cooldown() {
        let d = [disk("v1", 1000, Some(10)), disk("v2", 1000, Some(10))];
        let mut j = job("a", 10, &["v1", "v2"]);
        j.has_latest = vec!["v1".into()];
        j.last_destination = Some("v1".into());
        let p = plan(&[j], &d, &Weights::default());
        assert_eq!(p.choices[0].destination, "v2");
    }

    #[test]
    fn estimates() {
        assert_eq!(estimate_needed(&[], Some(500), true, 100), 500);
        assert_eq!(estimate_needed(&[10, 20, 30], Some(500), true, 1), 500);
        // p90 of [1..=10] is 9 → 10.8 → 10 (integer).
        let r: Vec<u64> = (1..=10).collect();
        assert_eq!(estimate_needed(&r, None, false, 1), 10);
        assert_eq!(estimate_needed(&[0, 0], None, false, 64), 64);
        assert_eq!(days_until_full(100, 20, 10), Some(12));
        assert_eq!(days_until_full(100, 0, 0), None);
    }

    fn arb_dest() -> impl Strategy<Value = Destination> {
        (
            0u8..8,
            0u64..3000,
            prop::option::of(0u32..120),
            any::<bool>(),
            any::<bool>(),
            0u8..4,
            0u64..200,
        )
            .prop_map(|(i, free, idle, now, in_service, h, recl)| Destination {
                id: format!("d{i}"),
                name: format!("D{i}"),
                class: if i % 3 == 0 {
                    Class::Online
                } else {
                    Class::Removable
                },
                in_service,
                health: [
                    Health::Ok,
                    Health::Unknown,
                    Health::Warning,
                    Health::Failing,
                ][h as usize],
                available_now: now,
                free_bytes: Some(free * GB),
                reclaimable_bytes: recl * GB,
                idle_days: idle,
            })
    }

    fn arb_job() -> impl Strategy<Value = DueJob> {
        (
            0u8..10,
            1u64..800,
            prop::collection::vec(0u8..8, 1..5),
            prop::option::of(0u8..8),
        )
            .prop_map(|(i, need, targets, last)| DueJob {
                last_destination: last.map(|l| format!("d{l}")),
                ..job(
                    &format!("j{i}"),
                    need,
                    &targets
                        .iter()
                        .map(|t| format!("d{t}"))
                        .collect::<Vec<_>>()
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                )
            })
    }

    fn dedup<T: Clone, K: Ord + Clone>(v: Vec<T>, key: impl Fn(&T) -> K) -> Vec<T> {
        let mut seen = std::collections::BTreeSet::new();
        v.into_iter().filter(|x| seen.insert(key(x))).collect()
    }

    proptest! {
        #[test]
        fn plans_are_safe_complete_and_deterministic(
            dests in prop::collection::vec(arb_dest(), 0..8),
            jobs in prop::collection::vec(arb_job(), 0..10),
        ) {
            let dests = dedup(dests, |d| d.id.clone());
            let jobs = dedup(jobs, |j| j.id.clone());
            let w = Weights::default();
            let p = plan(&jobs, &dests, &w);

            // Same input in another order → same plan.
            let mut rd = dests.clone(); rd.reverse();
            let mut rj = jobs.clone(); rj.reverse();
            prop_assert_eq!(&p, &plan(&rj, &rd, &w));

            // Every job is placed exactly once or explained.
            let mut placed: Vec<&String> = p.choices.iter().flat_map(|c| &c.jobs).collect();
            placed.extend(p.unplaced.iter().map(|u| &u.job));
            placed.sort();
            let mut all: Vec<&String> = jobs.iter().map(|j| &j.id).collect();
            all.sort();
            prop_assert_eq!(placed, all);

            for c in &p.choices {
                let d = dests.iter().find(|d| d.id == c.destination).unwrap();
                // Never an ineligible destination.
                prop_assert!(d.in_service && d.health != Health::Failing);
                // Never beyond capacity (with margin).
                let total: u64 = c.jobs.iter().map(|id| {
                    let j = jobs.iter().find(|j| &j.id == id).unwrap();
                    prop_assert!(j.targets.contains(&d.id));
                    let n = j.need_on(&d.id);
                    Ok(n + n * w.margin_percent / 100)
                }).collect::<Result<Vec<u64>, TestCaseError>>()?.iter().sum();
                prop_assert!(total <= d.free_bytes.unwrap() + d.reclaimable_bytes, "{} over capacity", d.id);
                prop_assert!(!c.reason.is_empty());
            }
        }
    }
}
