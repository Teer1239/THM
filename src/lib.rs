//! Storage monitor: receives temperature and humidity readings from a sensor
//! and (in later milestones) shows them on a Dutch website and in Telegram.
//!
//! The code is split into modules (files). `lib.rs` lists them so that both
//! the main program (`main.rs`) and the tests (`tests/`) can use them.

pub mod api;
pub mod db;
pub mod devices;
pub mod rate_limit;
pub mod secrets;

use sqlx::SqlitePool;
use std::sync::Arc;

/// Everything a web request handler needs, shared between all requests.
///
/// `Clone` is cheap here: `SqlitePool` and `Arc` are both just pointers to
/// shared data, so cloning copies a pointer, not the data.
#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub upload_limiter: Arc<rate_limit::RateLimiter>,
}

impl AppState {
    pub fn new(db: SqlitePool) -> Self {
        Self {
            db,
            // At most 60 uploads per device per hour. A sensor that sends every
            // 15 minutes uses 4, so this only stops a broken or abused device.
            upload_limiter: Arc::new(rate_limit::RateLimiter::new(
                60,
                std::time::Duration::from_secs(3600),
            )),
        }
    }
}
