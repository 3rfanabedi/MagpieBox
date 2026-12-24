//! How long a backup will take, before it starts (Phase 5). Pure: the
//! caller gathers past runs, the source's size and the agent's link.

use serde::Serialize;

/// One finished backup of the source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PastRun {
    /// Wall-clock time of the whole job (check and retention included).
    pub seconds: f64,
    /// New data restic stored (after deduplication, before compression).
    pub bytes_added: u64,
}

/// What is known when there is no past run.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FirstRun {
    /// Size of the files to back up, if measured.
    pub bytes: Option<u64>,
    /// `false`: the size is a lower bound (measuring ran out of time).
    pub complete: bool,
    /// The agent's measured upload to the hub; `None` for hub sources.
    pub up_bytes_per_s: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The source's recent backups.
    History,
    /// First backup: its size and the measured link.
    SizeAndLink,
    /// First backup on the hub: its size and an assumed disk speed.
    Size,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Estimate {
    pub basis: Basis,
    pub seconds: Option<u64>,
    /// The range of recent runs (history only).
    pub min_seconds: Option<u64>,
    pub max_seconds: Option<u64>,
    /// New data expected to be stored.
    pub expected_bytes: Option<u64>,
    /// `true` when the real time may well be longer (size not fully known).
    pub lower_bound: bool,
    pub note: String,
}

/// Assumed reading and storing speed on the hub when nothing was measured
/// (a single USB 3 hard disk).
pub const ASSUMED_LOCAL_BYTES_PER_S: f64 = 80e6;
/// Fixed costs of a job: repository open, snapshot, check, retention.
pub const JOB_OVERHEAD_SECONDS: f64 = 15.0;
/// How many recent runs count.
pub const HISTORY: usize = 5;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn secs(x: f64) -> u64 {
    x.max(0.0).ceil() as u64
}

/// `runs`: most recent first.
pub fn estimate(runs: &[PastRun], first: FirstRun) -> Estimate {
    let recent: Vec<PastRun> = runs.iter().take(HISTORY).copied().collect();
    if !recent.is_empty() {
        let durations: Vec<f64> = recent.iter().map(|r| r.seconds).collect();
        let min = durations.iter().copied().fold(f64::INFINITY, f64::min);
        let max = durations.iter().copied().fold(0.0, f64::max);
        let added = median(recent.iter().map(|r| r.bytes_added as f64).collect());
        return Estimate {
            basis: Basis::History,
            seconds: Some(secs(median(durations))),
            min_seconds: Some(secs(min)),
            max_seconds: Some(secs(max)),
            expected_bytes: Some(added as u64),
            lower_bound: false,
            note: match recent.len() {
                1 => "Based on the last backup of this source.".to_string(),
                n => format!("Based on the last {n} backups of this source."),
            },
        };
    }
    let Some(bytes) = first.bytes else {
        return Estimate {
            basis: Basis::Unknown,
            seconds: None,
            min_seconds: None,
            max_seconds: None,
            expected_bytes: None,
            lower_bound: false,
            note: "First backup; its size is not known yet.".into(),
        };
    };
    let b = bytes as f64;
    let read = b / ASSUMED_LOCAL_BYTES_PER_S;
    let (basis, transfer, note) = match first.up_bytes_per_s.filter(|u| *u > 0.0) {
        Some(up) => (
            Basis::SizeAndLink,
            b / up,
            "First backup: everything goes over the measured link once; compression and deduplication usually make it faster.",
        ),
        None => (
            Basis::Size,
            0.0,
            "First backup: rough, assumes about 80 MB/s for reading and storing.",
        ),
    };
    Estimate {
        basis,
        seconds: Some(secs(read.max(transfer) + JOB_OVERHEAD_SECONDS)),
        min_seconds: None,
        max_seconds: None,
        expected_bytes: Some(bytes),
        lower_bound: !first.complete,
        note: note.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(seconds: f64, bytes_added: u64) -> PastRun {
        PastRun {
            seconds,
            bytes_added,
        }
    }

    #[test]
    fn history_wins_and_uses_the_median_of_recent_runs() {
        let runs = [
            run(60.0, 10),
            run(40.0, 30),
            run(500.0, 20),
            run(50.0, 0),
            run(55.0, 0),
            run(9999.0, 0),
        ];
        let e = estimate(
            &runs,
            FirstRun {
                bytes: Some(1 << 40),
                complete: true,
                up_bytes_per_s: Some(1.0),
            },
        );
        assert_eq!(e.basis, Basis::History);
        // The sixth (oldest) run does not count.
        assert_eq!(
            (e.seconds, e.min_seconds, e.max_seconds),
            (Some(55), Some(40), Some(500))
        );
        assert_eq!(e.expected_bytes, Some(10));
        assert!(e.note.contains("last 5 backups"));
    }

    #[test]
    fn first_backup_over_a_slow_link_is_limited_by_the_link() {
        // 10 GB over 10 MB/s: 1000 s of transfer beats 125 s of reading.
        let e = estimate(
            &[],
            FirstRun {
                bytes: Some(10_000_000_000),
                complete: true,
                up_bytes_per_s: Some(10e6),
            },
        );
        assert_eq!(e.basis, Basis::SizeAndLink);
        assert_eq!(e.seconds, Some(1015));
        assert!(!e.lower_bound);
        // A fast link: reading is the limit.
        let e = estimate(
            &[],
            FirstRun {
                bytes: Some(8_000_000_000),
                complete: false,
                up_bytes_per_s: Some(1e9),
            },
        );
        assert_eq!(e.seconds, Some(115));
        assert!(e.lower_bound, "size measurement ran out of time");
    }

    #[test]
    fn hub_sources_and_unknown_sizes() {
        let e = estimate(
            &[],
            FirstRun {
                bytes: Some(800_000_000),
                complete: true,
                up_bytes_per_s: None,
            },
        );
        assert_eq!((e.basis, e.seconds), (Basis::Size, Some(25)));
        let e = estimate(&[], FirstRun::default());
        assert_eq!((e.basis, e.seconds), (Basis::Unknown, None));
    }
}
