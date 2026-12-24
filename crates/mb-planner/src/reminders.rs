//! Plug-request reminders (plan B.7.5, decision 2026-10-25: set per
//! schedule). Written by users as a short list, e.g. `4h, 24h, every 24h`:
//! reminders that many minutes/hours/days after the request, then
//! optionally repeating until the window ends.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminders {
    /// Minutes after the request, ascending.
    pub offsets: Vec<u32>,
    /// Then every this many minutes.
    pub every: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}; write e.g. \"4h, 24h, every 24h\" (m = minutes, h = hours, d = days) or \"none\"")]
pub struct ReminderError(String);

fn duration(s: &str) -> Result<u32, ReminderError> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('m') => (&s[..s.len() - 1], 1),
        Some('h') => (&s[..s.len() - 1], 60),
        Some('d') => (&s[..s.len() - 1], 1440),
        _ => return Err(ReminderError(format!("{s:?} has no unit"))),
    };
    let n: u32 = num
        .trim()
        .parse()
        .map_err(|_| ReminderError(format!("{s:?} is not a duration")))?;
    let m = n
        .checked_mul(mult)
        .filter(|m| (1..=366 * 1440).contains(m))
        .ok_or_else(|| ReminderError(format!("{s:?} must be between 1 minute and 366 days")))?;
    Ok(m)
}

impl Reminders {
    pub fn none() -> Reminders {
        Reminders {
            offsets: vec![],
            every: None,
        }
    }

    pub fn parse(s: &str) -> Result<Reminders, ReminderError> {
        let s = s.trim().to_ascii_lowercase();
        if s.is_empty() || s == "none" {
            return Ok(Reminders::none());
        }
        let mut r = Reminders::none();
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if let Some(rest) = part.strip_prefix("every") {
                if r.every.is_some() {
                    return Err(ReminderError("only one \"every\"".into()));
                }
                r.every = Some(duration(rest)?);
            } else {
                if r.every.is_some() {
                    return Err(ReminderError("\"every\" must come last".into()));
                }
                let m = duration(part)?;
                if r.offsets.last().is_some_and(|l| *l >= m) {
                    return Err(ReminderError(
                        "reminders must be in increasing order".into(),
                    ));
                }
                r.offsets.push(m);
            }
        }
        Ok(r)
    }

    /// Minutes after the request at which reminder number `sent` (0-based)
    /// is due; `None` when there are no more.
    pub fn nth(&self, sent: u32) -> Option<u32> {
        let i = sent as usize;
        if let Some(o) = self.offsets.get(i) {
            return Some(*o);
        }
        let every = self.every?;
        let base = self.offsets.last().copied().unwrap_or(0);
        let k = u32::try_from(i - self.offsets.len() + 1).ok()?;
        base.checked_add(every.checked_mul(k)?)
    }
}

impl std::fmt::Display for Reminders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = |m: u32| {
            if m.is_multiple_of(1440) {
                format!("{}d", m / 1440)
            } else if m.is_multiple_of(60) {
                format!("{}h", m / 60)
            } else {
                format!("{m}m")
            }
        };
        let mut parts: Vec<String> = self.offsets.iter().map(|m| d(*m)).collect();
        if let Some(e) = self.every {
            parts.push(format!("every {}", d(e)));
        }
        if parts.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&parts.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_sequence() {
        let r = Reminders::parse("4h, 24h, every 24h").unwrap();
        assert_eq!(r.offsets, [240, 1440]);
        assert_eq!(r.every, Some(1440));
        let seq: Vec<u32> = (0..4).filter_map(|i| r.nth(i)).collect();
        assert_eq!(seq, [240, 1440, 2880, 4320]);
        assert_eq!(r.to_string(), "4h, 1d, every 1d");
        assert_eq!(Reminders::parse(&r.to_string()).unwrap(), r);

        let once = Reminders::parse("1d").unwrap();
        assert_eq!((once.nth(0), once.nth(1)), (Some(1440), None));
        assert_eq!(Reminders::parse("none").unwrap().nth(0), None);
        assert_eq!(Reminders::parse("every 30m").unwrap().nth(2), Some(90));
    }

    #[test]
    fn errors() {
        for bad in [
            "4",
            "4x",
            "24h, 4h",
            "every 1h, 2h",
            "every 1h, every 2h",
            "0m",
            "400d",
        ] {
            assert!(Reminders::parse(bad).is_err(), "{bad} accepted");
        }
    }
}
