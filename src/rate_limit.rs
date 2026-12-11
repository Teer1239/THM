//! A very small rate limiter: "at most N events per time window" per key.
//!
//! It lives in memory, so it resets when the program restarts. That is fine
//! for its jobs: stopping a broken or abused device from flooding the server,
//! and slowing down password guessing.
//!
//! `K` is the type of the key: a device id (`i64`) or a user name / IP (`String`).

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct RateLimiter<K> {
    max: usize,
    window: Duration,
    // A `Mutex` makes sure only one request at a time changes the map.
    hits: Mutex<HashMap<K, Vec<Instant>>>,
}

impl<K: Hash + Eq + Clone> RateLimiter<K> {
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Records one event for `key`. Returns `false` (and records nothing) if
    /// the limit is already reached.
    pub fn check(&self, key: &K) -> bool {
        if self.is_blocked(key) {
            return false;
        }
        self.record(key);
        true
    }

    /// `true` if `key` already used up its budget in the current window.
    pub fn is_blocked(&self, key: &K) -> bool {
        let mut hits = self.hits.lock().expect("rate limiter lock poisoned");
        let now = Instant::now();
        match hits.get_mut(key) {
            Some(list) => {
                // Forget events that are older than the window.
                list.retain(|t| now.duration_since(*t) < self.window);
                list.len() >= self.max
            }
            None => false,
        }
    }

    /// Counts one event for `key`.
    pub fn record(&self, key: &K) {
        let mut hits = self.hits.lock().expect("rate limiter lock poisoned");
        let now = Instant::now();
        let list = hits.entry(key.clone()).or_default();
        list.retain(|t| now.duration_since(*t) < self.window);
        list.push(now);
        // Keep the map from growing forever with keys nobody uses any more.
        if hits.len() > 10_000 {
            hits.retain(|_, l| l.iter().any(|t| now.duration_since(*t) < self.window));
        }
    }

    /// Forgets all events for `key` (after a successful login).
    pub fn clear(&self, key: &K) {
        self.hits
            .lock()
            .expect("rate limiter lock poisoned")
            .remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        assert!(limiter.check(&1));
        assert!(limiter.check(&1));
        assert!(!limiter.check(&1));
        // Another key has its own budget.
        assert!(limiter.check(&2));
        limiter.clear(&1);
        assert!(limiter.check(&1));
    }
}
