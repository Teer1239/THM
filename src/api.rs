//! The HTTP API that devices use to upload readings.
//!
//! See `docs/api.md` for the contract from the device's point of view.

use crate::{AppState, devices};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use tower_http::limit::RequestBodyLimitLayer;

/// Most readings allowed in one upload (one day at a 15-minute interval).
pub const MAX_READINGS_PER_UPLOAD: usize = 96;
/// How far in the future a timestamp may be, to allow for a slightly wrong device clock.
pub const MAX_CLOCK_AHEAD_SECS: i64 = 5 * 60;
/// How old a reading may be. Older readings are probably a broken clock.
pub const MAX_AGE_SECS: i64 = 30 * 24 * 3600;

/// Builds all API routes. `main.rs` mounts this on the web server.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/readings", post(upload_readings))
        .route("/health", get(|| async { "ok" }))
        // Refuse bodies over 64 KB before reading them; a full upload is about 6 KB.
        .layer(RequestBodyLimitLayer::new(64 * 1024))
        .with_state(state)
}

/// The JSON body a device sends. `Deserialize` lets serde build it from JSON.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadRequest {
    pub seq: i64,
    pub readings: Vec<ReadingIn>,
    pub battery_v: Option<f64>,
    pub rssi_dbm: Option<i64>,
    /// Firmware version, for example "1.0.3". Shown on the admin page.
    pub fw: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingIn {
    /// When it was measured. May be left out if the device has no clock.
    pub t: Option<DateTime<Utc>>,
    pub temp_c: f64,
    pub rh: f64,
}

/// An error answer: an HTTP status code plus a short JSON message.
#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self(status, msg.into())
    }
}

// This tells axum how to turn an `ApiError` into an HTTP response.
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

// Lets us use `?` on database errors inside handlers: they become a 500.
impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        tracing::error!("internal error: {err:#}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        anyhow::Error::from(err).into()
    }
}

/// Reads the key from the `Authorization: Bearer <key>` header.
fn bearer_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|k| !k.is_empty())
}

/// Checks that the values make physical sense. Returns the readings with a
/// timestamp filled in for each one.
fn validate(req: &UploadRequest, now: i64) -> Result<Vec<(i64, f64, f64)>, ApiError> {
    let bad = |msg: &str| ApiError::new(StatusCode::BAD_REQUEST, msg);

    if req.seq < 0 {
        return Err(bad("seq must be 0 or higher"));
    }
    if req.readings.is_empty() {
        return Err(bad("readings is empty"));
    }
    if req.readings.len() > MAX_READINGS_PER_UPLOAD {
        return Err(bad("too many readings in one upload (max 96)"));
    }
    if req.readings.len() > 1 && req.readings.iter().any(|r| r.t.is_none()) {
        return Err(bad("every reading needs t when sending more than one"));
    }
    if req.battery_v.is_some_and(|v| !(0.0..=10.0).contains(&v)) {
        return Err(bad("battery_v out of range"));
    }
    if req.rssi_dbm.is_some_and(|v| !(-200..=0).contains(&v)) {
        return Err(bad("rssi_dbm out of range"));
    }
    // Only plain printable characters, so the text is safe to show anywhere.
    if req.fw.as_deref().is_some_and(|fw| {
        fw.is_empty() || fw.len() > devices::MAX_FW_LEN || !fw.chars().all(|c| c.is_ascii_graphic())
    }) {
        return Err(bad(
            "fw must be 1 to 32 printable characters without spaces",
        ));
    }

    let mut out = Vec::with_capacity(req.readings.len());
    for r in &req.readings {
        // `contains` on a range is false for NaN, so this also rejects NaN.
        if !(-40.0..=85.0).contains(&r.temp_c) {
            return Err(bad("temp_c out of range (-40 to 85)"));
        }
        if !(0.0..=100.0).contains(&r.rh) {
            return Err(bad("rh out of range (0 to 100)"));
        }
        let t = r.t.map(|t| t.timestamp()).unwrap_or(now);
        if t > now + MAX_CLOCK_AHEAD_SECS {
            return Err(bad("t is in the future; check the device clock"));
        }
        if t < now - MAX_AGE_SECS {
            return Err(bad("t is more than 30 days old; check the device clock"));
        }
        out.push((t, r.temp_c, r.rh));
    }
    Ok(out)
}

/// `POST /api/v1/readings`: stores a batch of readings from one device.
///
/// The steps run in a fixed order: check the key first, so strangers learn
/// nothing about the API; then the rate limit; then the body.
async fn upload_readings(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    // 1. Who is this? The key identifies the device.
    let key = bearer_key(&headers)
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "missing or wrong API key"))?;
    let device = devices::find_by_key(&state.db, key)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "missing or wrong API key"))?;

    // 2. Not too often.
    if !state.upload_limiter.check(&device.id) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many uploads",
        ));
    }

    // 3. Parse and check the body.
    let req: UploadRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    let now = devices::now();
    let readings = validate(&req, now)?;

    // 4. Store everything in one transaction: either all of it is saved, or nothing.
    let mut tx = state.db.begin().await?;

    // Replay protection: only accept a seq higher than the last one. Doing the
    // check inside the UPDATE makes it safe even if two uploads arrive at once.
    let updated = sqlx::query(
        "UPDATE devices
         SET last_seq = ?, last_seen_at = ?,
             battery_v = COALESCE(?, battery_v), rssi_dbm = COALESCE(?, rssi_dbm),
             fw = COALESCE(?, fw)
         WHERE id = ? AND (last_seq IS NULL OR last_seq < ?)",
    )
    .bind(req.seq)
    .bind(now)
    .bind(req.battery_v)
    .bind(req.rssi_dbm)
    .bind(&req.fw)
    .bind(device.id)
    .bind(req.seq)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::new(StatusCode::CONFLICT, "seq already used"));
    }

    // Keep a history of battery and signal, when the device sent them.
    if req.battery_v.is_some() || req.rssi_dbm.is_some() {
        sqlx::query(
            "INSERT INTO device_reports (device_id, at, battery_v, rssi_dbm) VALUES (?, ?, ?, ?)",
        )
        .bind(device.id)
        .bind(now)
        .bind(req.battery_v)
        .bind(req.rssi_dbm)
        .execute(&mut *tx)
        .await?;
    }

    let mut stored = 0;
    for (t, temp_c, rh) in &readings {
        // `OR IGNORE`: a reading for a moment we already have is skipped, not an error.
        let result = sqlx::query(
            "INSERT OR IGNORE INTO readings (device_id, measured_at, received_at, temp_c, rh)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(device.id)
        .bind(t)
        .bind(now)
        .bind(temp_c)
        .bind(rh)
        .execute(&mut *tx)
        .await?;
        stored += result.rows_affected();
    }
    tx.commit().await?;

    tracing::info!(device = %device.name, seq = req.seq, stored, "readings uploaded");
    Ok(Json(json!({
        "stored": stored,
        "duplicates": readings.len() as u64 - stored,
        // Settings the admin chose for this device. The device should use
        // them from now on, so they can be changed without a visit.
        "settings": {
            "interval_s": device.interval_s,
            "measure_s": device.measure_s,
        },
        // The server's clock, so the device can set its own without relying
        // on the mobile network. Whole seconds, UTC.
        "server_time": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })))
}
