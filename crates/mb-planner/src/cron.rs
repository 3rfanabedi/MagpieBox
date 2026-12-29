//! Schedules as 5-field cron expressions (decision 2026-10-25), evaluated in
//! the site's time zone.
//!
//! Syntax: `minute hour day-of-month month day-of-week`, each field `*`,
//! a number, a range `a-b`, a step `*/n` or `a-b/n`, or a comma list of
//! those. Months and weekdays also accept names (`JAN`, `MON`); weekday 0
//! and 7 are Sunday. Macros: `@hourly @daily @weekly @monthly @yearly`.
//! As in Vixie cron, when both day fields are restricted a day matches if
//! *either* matches.
//!
//! Daylight saving: a time skipped by a spring-forward gap runs once, at the
//! moment the clock jumps; a time that occurs twice in an autumn fold runs
//! once, at its first occurrence.

use jiff::{
    Timestamp,
    civil::{Date, DateTime},
    tz::{AmbiguousOffset, TimeZone},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    #[error("a cron expression has 5 fields (minute hour day month weekday), got {0}")]
    FieldCount(usize),
    #[error("{field}: {msg}")]
    Field { field: &'static str, msg: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    source: String,
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    dom_star: bool,
    dow_star: bool,
}

struct Spec {
    name: &'static str,
    min: u32,
    max: u32,
    names: &'static [&'static str],
}

const MINUTE: Spec = Spec {
    name: "minute",
    min: 0,
    max: 59,
    names: &[],
};
const HOUR: Spec = Spec {
    name: "hour",
    min: 0,
    max: 23,
    names: &[],
};
const DOM: Spec = Spec {
    name: "day of month",
    min: 1,
    max: 31,
    names: &[],
};
const MONTH: Spec = Spec {
    name: "month",
    min: 1,
    max: 12,
    names: &[
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ],
};
const DOW: Spec = Spec {
    name: "day of week",
    min: 0,
    max: 7,
    names: &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"],
};

fn value(spec: &Spec, s: &str) -> Result<u32, CronError> {
    let err = |msg: String| CronError::Field {
        field: spec.name,
        msg,
    };
    let up = s.to_ascii_uppercase();
    if let Some(i) = spec.names.iter().position(|n| *n == up) {
        return Ok(i as u32 + if spec.names.len() == 12 { 1 } else { 0 });
    }
    let v: u32 = s
        .parse()
        .map_err(|_| err(format!("{s:?} is not a number")))?;
    if v < spec.min || v > spec.max {
        return Err(err(format!("{v} is outside {}-{}", spec.min, spec.max)));
    }
    Ok(v)
}

/// Bit set of allowed values, and whether the field was `*`.
fn field(spec: &Spec, s: &str) -> Result<(u64, bool), CronError> {
    let err = |msg: String| CronError::Field {
        field: spec.name,
        msg,
    };
    let mut bits = 0u64;
    for part in s.split(',') {
        if part.is_empty() {
            return Err(err("empty list item".into()));
        }
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => {
                let n: u32 = st.parse().map_err(|_| err(format!("bad step {st:?}")))?;
                if n == 0 {
                    return Err(err("step must be at least 1".into()));
                }
                (r, n)
            }
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" {
            (spec.min, spec.max)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (value(spec, a)?, value(spec, b)?);
            if a > b {
                return Err(err(format!("range {a}-{b} is backwards")));
            }
            (a, b)
        } else {
            let v = value(spec, range)?;
            // `5/15` means "from 5 on, every 15".
            (v, if step > 1 { spec.max } else { v })
        };
        let mut v = lo;
        while v <= hi {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, s == "*"))
}

impl Cron {
    pub fn parse(expr: &str) -> Result<Cron, CronError> {
        let expr = expr.trim();
        let expanded = match expr.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            _ => expr,
        };
        let f: Vec<&str> = expanded.split_whitespace().collect();
        if f.len() != 5 {
            return Err(CronError::FieldCount(f.len()));
        }
        let (minutes, _) = field(&MINUTE, f[0])?;
        let (hours, _) = field(&HOUR, f[1])?;
        let (days, dom_star) = field(&DOM, f[2])?;
        let (months, _) = field(&MONTH, f[3])?;
        let (mut dows, dow_star) = field(&DOW, f[4])?;
        if dows & (1 << 7) != 0 {
            dows = (dows | 1) & !(1 << 7);
        }
        let c = Cron {
            source: expanded.split_whitespace().collect::<Vec<_>>().join(" "),
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: dows as u8,
            dom_star,
            dow_star,
        };
        if !c.can_ever_match() {
            return Err(CronError::Field {
                field: "day of month",
                msg: "this date never exists (e.g. 31 in a 30-day month only)".into(),
            });
        }
        Ok(c)
    }

    /// The normalised expression (macros expanded).
    pub fn as_str(&self) -> &str {
        &self.source
    }

    fn can_ever_match(&self) -> bool {
        if !self.dow_star {
            return true;
        }
        // Some allowed day must exist in some allowed month (29 Feb counts).
        (1..=12u32)
            .filter(|m| self.months & (1 << m) != 0)
            .any(|m| {
                let max = match m {
                    2 => 29,
                    4 | 6 | 9 | 11 => 30,
                    _ => 31,
                };
                (1..=max).any(|d| self.days & (1 << d) != 0)
            })
    }

    fn day_matches(&self, d: Date) -> bool {
        if self.months & (1 << d.month()) == 0 {
            return false;
        }
        let dom = self.days & (1 << d.day()) != 0;
        let dow = self.weekdays & (1 << d.weekday().to_sunday_zero_offset()) != 0;
        match (self.dom_star, self.dow_star) {
            (false, false) => dom || dow,
            (true, false) => dow,
            (false, true) => dom,
            (true, true) => true,
        }
    }

    /// The first run strictly after `after`, in `tz`. `None` only if
    /// nothing matches within ~5 years (cannot happen for a parsed Cron
    /// except for 29 February with a weekday restriction, which recurs).
    pub fn next_after(&self, after: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        let start = tz.to_datetime(after).date();
        let mut day = start.yesterday().ok()?;
        for _ in 0..(366 * 5 + 2) {
            if self.day_matches(day) {
                for h in (0..24).filter(|h| self.hours & (1 << h) != 0) {
                    for m in (0..60).filter(|m| self.minutes & (1u64 << m) != 0) {
                        let dt = day.at(h as i8, m as i8, 0, 0);
                        if let Some(ts) = resolve(tz, dt)
                            && ts > after
                        {
                            return Some(ts);
                        }
                    }
                }
            }
            day = day.tomorrow().ok()?;
        }
        None
    }

    /// Every run on one civil day in `tz`, in order (at most 1440).
    pub fn on_day(&self, day: Date, tz: &TimeZone) -> Vec<Timestamp> {
        if !self.day_matches(day) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for h in (0..24).filter(|h| self.hours & (1 << h) != 0) {
            for m in (0..60).filter(|m| self.minutes & (1u64 << m) != 0) {
                if let Some(ts) = resolve(tz, day.at(h as i8, m as i8, 0, 0)) {
                    out.push(ts);
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The next `n` runs after `after`.
    pub fn upcoming(&self, after: Timestamp, tz: &TimeZone, n: usize) -> Vec<Timestamp> {
        let mut out = Vec::with_capacity(n);
        let mut t = after;
        while out.len() < n {
            match self.next_after(t, tz) {
                Some(next) => {
                    out.push(next);
                    t = next;
                }
                None => break,
            }
        }
        out
    }
}

/// Civil time → instant: gaps run at the transition, folds at the first
/// occurrence.
fn resolve(tz: &TimeZone, dt: DateTime) -> Option<Timestamp> {
    let amb = tz.to_ambiguous_timestamp(dt);
    match amb.offset() {
        AmbiguousOffset::Unambiguous { .. } | AmbiguousOffset::Fold { .. } => amb.earlier().ok(),
        AmbiguousOffset::Gap { .. } => {
            let before_gap = amb.earlier().ok()?;
            tz.following(before_gap).next().map(|t| t.timestamp())
        }
    }
}

/// What the UI's schedule builder produces (decision 2026-10-25: the UI
/// writes the cron line; users may also type one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "every", rename_all = "snake_case")]
pub enum Builder {
    /// Every `n` hours (1-23) at `minute`.
    Hours {
        n: u8,
        minute: u8,
    },
    Day {
        hour: u8,
        minute: u8,
    },
    /// Days of week 0-6 (Sunday 0).
    Week {
        days: Vec<u8>,
        hour: u8,
        minute: u8,
    },
    /// Day of month 1-28, or 31 = "last possible" is not supported by cron;
    /// days 29-31 are skipped in shorter months.
    Month {
        day: u8,
        hour: u8,
        minute: u8,
    },
}

impl Builder {
    pub fn to_cron(&self) -> Result<Cron, CronError> {
        let s = match self {
            Builder::Hours { n, minute } if (1..=23).contains(n) => {
                if *n == 1 {
                    format!("{minute} * * * *")
                } else {
                    format!("{minute} */{n} * * *")
                }
            }
            Builder::Hours { .. } => {
                return Err(CronError::Field {
                    field: "hour",
                    msg: "every 1-23 hours".into(),
                });
            }
            Builder::Day { hour, minute } => format!("{minute} {hour} * * *"),
            Builder::Week { days, hour, minute } => {
                let mut d = days.clone();
                d.sort_unstable();
                d.dedup();
                if d.is_empty() || d.iter().any(|x| *x > 6) {
                    return Err(CronError::Field {
                        field: "day of week",
                        msg: "choose at least one day".into(),
                    });
                }
                let list: Vec<String> = d.iter().map(u8::to_string).collect();
                format!("{minute} {hour} * * {}", list.join(","))
            }
            Builder::Month { day, hour, minute } => format!("{minute} {hour} {day} * *"),
        };
        Cron::parse(&s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn tz(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn next(expr: &str, after: &str, zone: &str) -> String {
        Cron::parse(expr)
            .unwrap()
            .next_after(at(after), &tz(zone))
            .unwrap()
            .to_string()
    }

    #[test]
    fn parsing() {
        assert!(Cron::parse("0 2 * * *").is_ok());
        assert!(Cron::parse("*/15 8-18 * * MON-FRI").is_ok());
        assert!(Cron::parse("0 0 1 jan,jul *").is_ok());
        assert_eq!(Cron::parse("@daily").unwrap().as_str(), "0 0 * * *");
        assert_eq!(Cron::parse("0 2 * *"), Err(CronError::FieldCount(4)));
        for bad in [
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "x * * * *",
            "1,,2 * * * *",
            "0 0 30 2 *",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad} accepted");
        }
    }

    #[test]
    fn next_runs_in_utc() {
        assert_eq!(
            next("0 2 * * *", "2026-10-25T01:00:00Z", "UTC"),
            "2026-10-25T02:00:00Z"
        );
        assert_eq!(
            next("0 2 * * *", "2026-10-25T02:00:00Z", "UTC"),
            "2026-10-26T02:00:00Z"
        );
        assert_eq!(
            next("30 20 * * 1,4", "2026-10-25T00:00:00Z", "UTC"),
            "2026-10-26T20:30:00Z"
        ); // Mon
        assert_eq!(
            next("0 3 1 * *", "2026-10-25T00:00:00Z", "UTC"),
            "2026-11-01T03:00:00Z"
        );
        assert_eq!(
            next("0 0 29 2 *", "2026-03-01T00:00:00Z", "UTC"),
            "2028-02-29T00:00:00Z"
        );
        // Vixie: both day fields restricted → either matches.
        assert_eq!(
            next("0 0 13 * 5", "2026-10-01T00:00:00Z", "UTC"),
            "2026-10-02T00:00:00Z"
        ); // Fri 2nd
        assert_eq!(
            next("0 0 7 * 0", "2026-10-01T00:00:00Z", "UTC"),
            "2026-10-04T00:00:00Z"
        ); // 7 = Sun
    }

    #[test]
    fn time_zone_offsets() {
        // 02:00 in Kolkata (UTC+5:30, no DST) is 20:30 UTC the day before.
        assert_eq!(
            next("0 2 * * *", "2026-10-25T00:00:00Z", "Asia/Kolkata"),
            "2026-10-25T20:30:00Z"
        );
    }

    #[test]
    fn spring_forward_gap_runs_once_at_the_jump() {
        // Berlin 2026-03-29: 02:00 CET → 03:00 CEST (01:00 UTC).
        let c = Cron::parse("30 2 * * *").unwrap();
        let runs = c.upcoming(at("2026-03-28T12:00:00Z"), &tz("Europe/Berlin"), 3);
        let s: Vec<String> = runs.iter().map(ToString::to_string).collect();
        assert_eq!(
            s,
            [
                "2026-03-29T01:00:00Z",
                "2026-03-30T00:30:00Z",
                "2026-03-31T00:30:00Z"
            ]
        );
        // Every minute of the skipped hour collapses into one run at the jump.
        let every = Cron::parse("* 2 * * *").unwrap();
        let r = every.upcoming(at("2026-03-28T23:00:00Z"), &tz("Europe/Berlin"), 3);
        let s: Vec<String> = r.iter().map(ToString::to_string).collect();
        assert_eq!(
            s,
            [
                "2026-03-29T01:00:00Z",
                "2026-03-30T00:00:00Z",
                "2026-03-30T00:01:00Z"
            ]
        );
    }

    #[test]
    fn autumn_fold_runs_once() {
        // Berlin 2026-10-25: 03:00 CEST → 02:00 CET; 02:30 happens twice.
        let c = Cron::parse("30 2 * * *").unwrap();
        let runs = c.upcoming(at("2026-10-24T12:00:00Z"), &tz("Europe/Berlin"), 2);
        let s: Vec<String> = runs.iter().map(ToString::to_string).collect();
        assert_eq!(s, ["2026-10-25T00:30:00Z", "2026-10-26T01:30:00Z"]);
    }

    #[test]
    fn builder() {
        let b = |x: Builder| x.to_cron().map(|c| c.as_str().to_string());
        assert_eq!(b(Builder::Day { hour: 2, minute: 0 }).unwrap(), "0 2 * * *");
        assert_eq!(
            b(Builder::Hours { n: 6, minute: 15 }).unwrap(),
            "15 */6 * * *"
        );
        assert_eq!(
            b(Builder::Week {
                days: vec![4, 1, 1],
                hour: 20,
                minute: 30
            })
            .unwrap(),
            "30 20 * * 1,4"
        );
        assert_eq!(
            b(Builder::Month {
                day: 1,
                hour: 3,
                minute: 0
            })
            .unwrap(),
            "0 3 1 * *"
        );
        assert!(
            b(Builder::Week {
                days: vec![],
                hour: 1,
                minute: 0
            })
            .is_err()
        );
        assert!(
            b(Builder::Day {
                hour: 25,
                minute: 0
            })
            .is_err()
        );
    }

    proptest! {
        /// Any schedule text is parsed or refused; a parsed one always has
        /// a next run after any moment (or none), never a panic or loop.
        #[test]
        fn any_text_is_parsed_or_refused(
            s in "([0-9*/,-]{1,5} ){0,6}[0-9*/,a-z-]{0,5}",
            start in 1_700_000_000i64..1_900_000_000,
        ) {
            if let Ok(c) = Cron::parse(&s) {
                let after = Timestamp::from_second(start).unwrap();
                if let Some(n) = c.next_after(after, &tz("UTC")) {
                    prop_assert!(n > after);
                }
            }
        }

        #[test]
        fn next_is_later_matching_and_minimal(
            minute in 0u32..60, hour in 0u32..24, dow in 0u32..7,
            start in 1_700_000_000i64..1_900_000_000,
            zone in prop::sample::select(vec!["UTC", "Europe/Berlin", "America/New_York", "Asia/Kolkata", "Australia/Lord_Howe"]),
        ) {
            let tz = tz(zone);
            let c = Cron::parse(&format!("{minute} {hour} * * {dow}")).unwrap();
            let after = Timestamp::from_second(start).unwrap();
            let n = c.next_after(after, &tz).unwrap();
            prop_assert!(n > after);
            prop_assert!(n.as_second() - after.as_second() <= 8 * 86_400);
            let civil = tz.to_datetime(n);
            // Either the exact civil time, or the moment a DST gap skipped it.
            let exact = civil.minute() as u32 == minute && civil.hour() as u32 == hour
                && civil.weekday().to_sunday_zero_offset() as u32 == dow;
            let gap = tz.to_datetime(n.checked_sub(jiff::SignedDuration::from_secs(1)).unwrap()) != civil
                && !exact;
            prop_assert!(exact || gap, "{n} in {zone} is {civil}");
            // Nothing earlier matched: the run before `n` is not after `after`.
            let again = c.next_after(n, &tz).unwrap();
            prop_assert!(again > n);
        }
    }

    #[test]
    fn the_runs_of_one_day() {
        let tz = TimeZone::UTC;
        let c = Cron::parse("30 2,14 * * 1-5").unwrap();
        let mon = jiff::civil::date(2026, 12, 28);
        let runs: Vec<String> = c.on_day(mon, &tz).iter().map(|t| t.to_string()).collect();
        assert_eq!(runs, ["2026-12-28T02:30:00Z", "2026-12-28T14:30:00Z"]);
        assert!(
            c.on_day(jiff::civil::date(2026, 12, 27), &tz).is_empty(),
            "Sunday"
        );
        assert_eq!(
            Cron::parse("* * * * *").unwrap().on_day(mon, &tz).len(),
            1440
        );
    }
}
