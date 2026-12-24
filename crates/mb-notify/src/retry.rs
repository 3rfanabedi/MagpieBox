//! Exponential backoff for failed deliveries. Pure, so it is fully testable.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts including the first one.
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    /// 8 attempts: 30 s, 1 m, 2 m, 4 m, 8 m, 16 m, 30 m (capped) after the first.
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 8,
            base_delay: Duration::from_secs(30),
            max_delay: Duration::from_secs(30 * 60),
        }
    }
}

impl RetryPolicy {
    /// Delay before attempt number `next_attempt` (1-based; attempt 1 is the
    /// first try and has no delay). `None` means give up.
    pub fn delay_before(&self, next_attempt: u32) -> Option<Duration> {
        if next_attempt == 0 || next_attempt > self.max_attempts {
            return None;
        }
        if next_attempt == 1 {
            return Some(Duration::ZERO);
        }
        let exp = (next_attempt - 2).min(31);
        let delay = self.base_delay.saturating_mul(1u32 << exp);
        Some(delay.min(self.max_delay))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_schedule() {
        let p = RetryPolicy::default();
        let secs: Vec<u64> = (1..=8)
            .map(|n| p.delay_before(n).unwrap().as_secs())
            .collect();
        assert_eq!(secs, [0, 30, 60, 120, 240, 480, 960, 1800]);
        assert_eq!(p.delay_before(9), None);
        assert_eq!(p.delay_before(0), None);
    }

    #[test]
    fn huge_attempt_counts_do_not_overflow() {
        let p = RetryPolicy {
            max_attempts: u32::MAX,
            base_delay: Duration::from_secs(u64::MAX / 4),
            max_delay: Duration::from_secs(3600),
        };
        assert_eq!(p.delay_before(u32::MAX), Some(Duration::from_secs(3600)));
    }
}
