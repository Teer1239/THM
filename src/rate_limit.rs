//! A very small rate limiter: "at most N events per time window" per key.
//!
//! It lives in memory, so it resets when the program restarts. That is fine
//! for its job: stopping a broken or abused device from flooding the server.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct RateLimiter {
    max: usize,
    window: Duration,
    // A `Mutex` makes sure only one request at a time changes the map.
    hits: Mutex<HashMap<i64, Vec<Instant>>>,
}

impl RateLimiter {
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Records one event for `key`. Returns `false` if the limit is already reached.
    pub fn check(&self, key: i64) -> bool {
        let now = Instant::now();
        let mut hits = self.hits.lock().expect("rate limiter lock poisoned");
        let list = hits.entry(key).or_default();
        // Forget events that are older than the window.
        list.retain(|t| now.duration_since(*t) < self.window);
        if list.len() >= self.max {
            return false;
        }
        list.push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        assert!(limiter.check(1));
        assert!(limiter.check(1));
        assert!(!limiter.check(1));
        // Another key has its own budget.
        assert!(limiter.check(2));
    }
}
