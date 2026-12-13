//! Storage monitor: receives temperature and humidity readings from a sensor
//! and shows them on a Dutch website (and, later, in Telegram).
//!
//! The code is split into modules (files). `lib.rs` lists them so that both
//! the main program (`main.rs`) and the tests (`tests/`) can use them.

pub mod alerts;
pub mod api;
pub mod auth;
pub mod climate;
pub mod db;
pub mod devices;
pub mod limits;
pub mod maintenance;
pub mod notify;
pub mod rate_limit;
pub mod readings;
pub mod secrets;
pub mod telegram;
pub mod weather;
pub mod web;

use axum::Router;
use rate_limit::RateLimiter;
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Duration;

/// Everything a web request handler needs, shared between all requests.
///
/// `Clone` is cheap here: `SqlitePool` and `Arc` are both just pointers to
/// shared data, so cloning copies a pointer, not the data.
#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    /// Key for the HMAC of session tokens (from `secrets/session.key`).
    pub session_key: Arc<Vec<u8>>,
    pub upload_limiter: Arc<RateLimiter<i64>>,
    /// Failed logins per user name.
    pub login_fail_by_user: Arc<RateLimiter<String>>,
    /// Failed logins per IP address.
    pub login_fail_by_ip: Arc<RateLimiter<String>>,
}

impl AppState {
    pub fn new(db: SqlitePool, session_key_hex: &str) -> Self {
        let fifteen_minutes = Duration::from_secs(15 * 60);
        Self {
            db,
            session_key: Arc::new(hex::decode(session_key_hex).unwrap_or_else(|_| {
                // Not reachable with keys from `secrets`, which are always hex.
                session_key_hex.as_bytes().to_vec()
            })),
            // At most 60 uploads per device per hour. A sensor that sends every
            // 15 minutes uses 4, so this only stops a broken or abused device.
            upload_limiter: Arc::new(RateLimiter::new(60, Duration::from_secs(3600))),
            // 5 wrong passwords per account per 15 minutes (spec), and 20 per IP.
            login_fail_by_user: Arc::new(RateLimiter::new(5, fifteen_minutes)),
            login_fail_by_ip: Arc::new(RateLimiter::new(20, fifteen_minutes)),
        }
    }
}

/// The whole application: device API plus website, with security headers on
/// every response.
pub fn app(state: AppState) -> Router {
    use axum::http::{HeaderName, HeaderValue, header};
    use tower_http::set_header::SetResponseHeaderLayer;

    let always = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    api::router(state.clone())
        .merge(web::router(state))
        // Only load styles, scripts, images and data from this site itself
        // (no inline scripts); never show this site inside a frame elsewhere.
        .layer(always(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; \
             img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ))
        // Send text compressed (gzip) when the browser supports it: the chart
        // library shrinks from about 700 KB to about 240 KB, which helps on a phone.
        .layer(tower_http::compression::CompressionLayer::new())
        // Browsers must always use HTTPS for this site (for one year).
        .layer(always(
            header::STRICT_TRANSPORT_SECURITY,
            "max-age=31536000",
        ))
        .layer(always(header::X_FRAME_OPTIONS, "DENY"))
        .layer(always(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(always(header::REFERRER_POLICY, "same-origin"))
        // Pages with personal data must not be kept in caches (the stylesheet
        // sets its own, so only add this where nothing is set yet).
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
}
