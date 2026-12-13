//! Devices (sensors) and their API keys.
//!
//! Each device gets a random 256-bit key. We store only the SHA-256 hash of it,
//! so someone who copies the database still cannot upload as the device.
//! (A slow hash like Argon2 is needed for human passwords, but not for long
//! random keys: they cannot be guessed, so a fast hash is enough.)

use anyhow::{Context, bail};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

/// A device as stored in the database.
#[derive(Debug, sqlx::FromRow)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub last_seq: Option<i64>,
    pub last_seen_at: Option<i64>,
    pub battery_v: Option<f64>,
    pub rssi_dbm: Option<i64>,
    /// Seconds between uploads. Sent back to the device after every upload.
    pub interval_s: i64,
    /// Seconds between measurements. Also sent back after every upload.
    pub measure_s: i64,
    /// Firmware version the device last reported, if any.
    pub fw: Option<String>,
}

/// The columns that make up a `Device`, for every query that loads one.
const COLUMNS: &str = "id, name, created_at, revoked_at, last_seq, last_seen_at, \
                       battery_v, rssi_dbm, interval_s, measure_s, fw";

/// Shortest and longest upload or measure interval the admin may set
/// (1 minute to 24 hours).
pub const MIN_INTERVAL_S: i64 = 60;
pub const MAX_INTERVAL_S: i64 = 24 * 3600;
/// Longest firmware version text a device may send.
pub const MAX_FW_LEN: usize = 32;

/// One upload's battery voltage and signal strength.
#[derive(Debug, sqlx::FromRow)]
pub struct Report {
    pub at: i64,
    pub battery_v: Option<f64>,
    pub rssi_dbm: Option<i64>,
}

/// Makes a new random key: 32 random bytes written as 64 hex characters.
pub fn generate_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// The SHA-256 hash of a key, as hex. This is what goes in the database.
pub fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Adds a device and returns its new key. The key is shown once and never again.
pub async fn add(db: &SqlitePool, name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("device name cannot be empty");
    }
    let key = generate_key();
    sqlx::query("INSERT INTO devices (name, key_hash, created_at) VALUES (?, ?, ?)")
        .bind(name)
        .bind(hash_key(&key))
        .bind(now())
        .execute(db)
        .await
        .with_context(|| format!("could not add device '{name}' (does it already exist?)"))?;
    Ok(key)
}

/// Gives a device a new key. The old key stops working immediately.
/// This also un-revokes the device and resets its sequence counter.
pub async fn rotate(db: &SqlitePool, name: &str) -> anyhow::Result<String> {
    let key = generate_key();
    let result = sqlx::query(
        "UPDATE devices SET key_hash = ?, revoked_at = NULL, last_seq = NULL WHERE name = ?",
    )
    .bind(hash_key(&key))
    .bind(name)
    .execute(db)
    .await?;
    if result.rows_affected() == 0 {
        bail!("no device named '{name}'");
    }
    Ok(key)
}

/// Blocks a device from uploading. Its readings stay in the database.
pub async fn revoke(db: &SqlitePool, name: &str) -> anyhow::Result<()> {
    let result =
        sqlx::query("UPDATE devices SET revoked_at = ? WHERE name = ? AND revoked_at IS NULL")
            .bind(now())
            .bind(name)
            .execute(db)
            .await?;
    if result.rows_affected() == 0 {
        bail!("no active device named '{name}'");
    }
    Ok(())
}

pub async fn list(db: &SqlitePool) -> anyhow::Result<Vec<Device>> {
    Ok(
        sqlx::query_as::<_, Device>(&format!("SELECT {COLUMNS} FROM devices ORDER BY name"))
            .fetch_all(db)
            .await?,
    )
}

/// Finds the active (not revoked) device that owns this key, if any.
pub async fn find_by_key(db: &SqlitePool, key: &str) -> anyhow::Result<Option<Device>> {
    Ok(sqlx::query_as::<_, Device>(&format!(
        "SELECT {COLUMNS} FROM devices WHERE key_hash = ? AND revoked_at IS NULL"
    ))
    .bind(hash_key(key))
    .fetch_optional(db)
    .await?)
}

/// Sets how often a device should upload. The device hears about it in the
/// answer to its next upload.
pub async fn set_interval(db: &SqlitePool, id: i64, interval_s: i64) -> anyhow::Result<()> {
    if !(MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(&interval_s) {
        bail!("interval must be between {MIN_INTERVAL_S} and {MAX_INTERVAL_S} seconds");
    }
    let result = sqlx::query("UPDATE devices SET interval_s = ? WHERE id = ?")
        .bind(interval_s)
        .bind(id)
        .execute(db)
        .await?;
    if result.rows_affected() == 0 {
        bail!("no device with id {id}");
    }
    Ok(())
}

/// Sets how often a device should measure. Like the upload interval, the
/// device hears about it in the answer to its next upload.
pub async fn set_measure(db: &SqlitePool, id: i64, measure_s: i64) -> anyhow::Result<()> {
    if !(MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(&measure_s) {
        bail!("measure interval must be between {MIN_INTERVAL_S} and {MAX_INTERVAL_S} seconds");
    }
    let result = sqlx::query("UPDATE devices SET measure_s = ? WHERE id = ?")
        .bind(measure_s)
        .bind(id)
        .execute(db)
        .await?;
    if result.rows_affected() == 0 {
        bail!("no device with id {id}");
    }
    Ok(())
}

pub async fn find_by_name(db: &SqlitePool, name: &str) -> anyhow::Result<Option<Device>> {
    Ok(
        sqlx::query_as::<_, Device>(&format!("SELECT {COLUMNS} FROM devices WHERE name = ?"))
            .bind(name)
            .fetch_optional(db)
            .await?,
    )
}

/// The latest battery and signal reports of a device, newest first.
pub async fn recent_reports(
    db: &SqlitePool,
    device_id: i64,
    limit: i64,
) -> anyhow::Result<Vec<Report>> {
    Ok(sqlx::query_as::<_, Report>(
        "SELECT at, battery_v, rssi_dbm FROM device_reports
         WHERE device_id = ? ORDER BY at DESC, id DESC LIMIT ?",
    )
    .bind(device_id)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// Signal strength in words, for the admin page. The limits are typical for
/// LTE modules (Cat-1, LTE-M, NB-IoT); below about -110 dBm uploads start to fail.
pub fn signal_label(rssi_dbm: i64) -> &'static str {
    match rssi_dbm {
        r if r >= -85 => "Uitstekend",
        r if r >= -95 => "Goed",
        r if r >= -105 => "Matig",
        _ => "Zwak",
    }
}
