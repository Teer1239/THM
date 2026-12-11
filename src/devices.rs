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
    Ok(sqlx::query_as::<_, Device>(
        "SELECT id, name, created_at, revoked_at, last_seq, last_seen_at, battery_v, rssi_dbm
         FROM devices ORDER BY name",
    )
    .fetch_all(db)
    .await?)
}

/// Finds the active (not revoked) device that owns this key, if any.
pub async fn find_by_key(db: &SqlitePool, key: &str) -> anyhow::Result<Option<Device>> {
    Ok(sqlx::query_as::<_, Device>(
        "SELECT id, name, created_at, revoked_at, last_seq, last_seen_at, battery_v, rssi_dbm
         FROM devices WHERE key_hash = ? AND revoked_at IS NULL",
    )
    .bind(hash_key(key))
    .fetch_optional(db)
    .await?)
}
