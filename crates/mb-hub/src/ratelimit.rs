//! In-memory sliding-window limiter for failed logins and vault unlocks.
//! Keys look like `ip:10.0.0.5` or `user:alice`.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct RateLimiter {
    max_failures: usize,
    window: Duration,
    failures: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(max_failures: u32, window: Duration) -> Self {
        RateLimiter {
            max_failures: max_failures as usize,
            window,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// True while `key` has fewer than the allowed failures in the window.
    pub fn allowed(&self, key: &str) -> bool {
        self.allowed_at(key, Instant::now())
    }

    pub fn record_failure(&self, key: &str) {
        self.record_failure_at(key, Instant::now());
    }

    /// Check and count in one step: true (and one attempt counted) while
    /// `key` is under the limit. Many requests sent at the same moment
    /// cannot all pass the check before any of them is counted (F-015).
    pub fn try_take(&self, key: &str) -> bool {
        self.try_take_at(key, Instant::now())
    }

    fn try_take_at(&self, key: &str, now: Instant) -> bool {
        let Ok(mut map) = self.failures.lock() else {
            return false;
        };
        if map.len() > 10_000 {
            map.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.duration_since(*t) <= self.window)
            });
        }
        let q = map.entry(key.to_string()).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.window)
        {
            q.pop_front();
        }
        if q.len() >= self.max_failures {
            return false;
        }
        q.push_back(now);
        true
    }

    pub fn reset(&self, key: &str) {
        if let Ok(mut map) = self.failures.lock() {
            map.remove(key);
        }
    }

    fn allowed_at(&self, key: &str, now: Instant) -> bool {
        let Ok(mut map) = self.failures.lock() else {
            return false;
        };
        let Some(q) = map.get_mut(key) else {
            return true;
        };
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.window)
        {
            q.pop_front();
        }
        q.len() < self.max_failures
    }

    fn record_failure_at(&self, key: &str, now: Instant) {
        let Ok(mut map) = self.failures.lock() else {
            return;
        };
        // Bound memory: drop keys whose failures have all expired.
        if map.len() > 10_000 {
            map.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.duration_since(*t) <= self.window)
            });
        }
        let q = map.entry(key.to_string()).or_default();
        q.push_back(now);
        while q.len() > self.max_failures {
            q.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max_and_recovers_after_window() {
        let rl = RateLimiter::new(3, Duration::from_secs(60));
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(rl.allowed_at("ip:1", t0));
            rl.record_failure_at("ip:1", t0);
        }
        assert!(!rl.allowed_at("ip:1", t0));
        assert!(rl.allowed_at("ip:2", t0), "keys are independent");
        assert!(rl.allowed_at("ip:1", t0 + Duration::from_secs(61)));
    }

    #[test]
    fn try_take_counts_while_checking() {
        let rl = RateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(rl.try_take_at("ip:1", t0));
        assert!(rl.try_take_at("ip:1", t0));
        assert!(!rl.try_take_at("ip:1", t0), "third attempt refused");
        assert!(!rl.allowed_at("ip:1", t0));
        assert!(rl.try_take_at("ip:1", t0 + Duration::from_secs(61)));
    }

    #[test]
    fn try_take_is_atomic_across_threads() {
        let rl = std::sync::Arc::new(RateLimiter::new(5, Duration::from_secs(60)));
        let passed: usize = (0..64)
            .map(|_| {
                let rl = rl.clone();
                std::thread::spawn(move || usize::from(rl.try_take("ip:x")))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .sum();
        assert_eq!(passed, 5);
    }

    #[test]
    fn reset_clears() {
        let rl = RateLimiter::new(1, Duration::from_secs(60));
        rl.record_failure("user:a");
        assert!(!rl.allowed("user:a"));
        rl.reset("user:a");
        assert!(rl.allowed("user:a"));
    }
}
