//! Nightly jobs, run at 03:00 Dutch time:
//!
//! 1. Back up the database to the USB stick (encrypted, like the original),
//!    keeping the last 14 nights.
//! 2. Clean up: expired login sessions and linking codes.
//! 3. Retention: raw readings older than 1 year become hourly averages.
//!
//! The result of the backup is stored in `app_state`; the alert checker
//! (`alerts::check_pi`) turns a failure into a Telegram message for admins.
//!
//! The backup folder must contain a file named `.thm-backup`. It is created
//! once when the USB stick is set up (see docs/deploy.md). If the stick is
//! not mounted, the folder is empty, the file is missing, and the app reports
//! "USB-stick niet gevonden" instead of quietly filling the SD card.

use crate::{auth, notify};
use anyhow::{Context, bail};
use chrono::{Days, TimeZone};
use chrono_tz::Europe::Amsterdam;
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};

/// The file that proves the USB stick is mounted.
pub const MARKER: &str = ".thm-backup";
/// How many nightly backups to keep.
pub const KEEP: usize = 14;
/// Raw readings older than this become hourly averages.
pub const RAW_KEEP_SECS: i64 = 365 * 86_400;

/// Makes a backup in `dir` and returns its path. Old backups beyond `KEEP`
/// are deleted afterwards.
pub async fn backup(db: &SqlitePool, dir: &Path, now: i64) -> anyhow::Result<PathBuf> {
    if !dir.join(MARKER).exists() {
        bail!(
            "USB-stick niet gevonden ({} ontbreekt in {})",
            MARKER,
            dir.display()
        );
    }
    let date = Amsterdam
        .timestamp_opt(now, 0)
        .single()
        .context("bad time")?
        .format("%Y-%m-%d");
    let target = dir.join(format!("thm-{date}.db"));
    let partial = dir.join(format!("thm-{date}.db.part"));
    let _ = std::fs::remove_file(&partial);

    // VACUUM INTO writes a clean, complete copy of the database while the app
    // keeps running. SQLCipher encrypts the copy with the same key, so the
    // stick on its own reveals nothing.
    sqlx::query("VACUUM INTO ?")
        .bind(partial.to_string_lossy().to_string())
        .execute(db)
        .await
        .context("back-up schrijven mislukt")?;
    // Rename only when complete, so a half-written file never looks like a backup.
    std::fs::rename(&partial, &target).context("back-up hernoemen mislukt")?;
    prune(dir)?;
    Ok(target)
}

/// Deletes the oldest backups so that `KEEP` remain.
fn prune(dir: &Path) -> anyhow::Result<()> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with("thm-") && name.ends_with(".db")
        })
        .collect();
    // Names contain the date (thm-2026-12-13.db), so sorting by name sorts by date.
    files.sort();
    let excess = files.len().saturating_sub(KEEP);
    for old in &files[..excess] {
        std::fs::remove_file(old)?;
    }
    Ok(())
}

/// Puts a backup back as the live database. The app must be stopped first.
///
/// The backup is opened read-only with the key first, so a wrong file or a
/// backup made with other keys is refused before anything is overwritten.
/// The database's write-ahead files (`-wal`, `-shm`) are removed, otherwise
/// SQLite would replay newer changes on top of the restored copy.
pub async fn restore(backup: &Path, db_path: &Path, key: &str) -> anyhow::Result<()> {
    use sqlx::{ConnectOptions, Connection, sqlite::SqliteConnectOptions};
    let options = SqliteConnectOptions::new()
        .filename(backup)
        .pragma("key", format!("\"x'{key}'\""))
        .read_only(true);
    let check = async {
        let mut conn = options.connect().await?;
        let ok: String = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(&mut conn)
            .await?;
        let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM readings")
            .fetch_one(&mut conn)
            .await?;
        conn.close().await?;
        anyhow::Ok(ok)
    };
    match check.await {
        Ok(ok) if ok == "ok" => {}
        Ok(problem) => bail!("de back-up is beschadigd: {problem}"),
        Err(_) => bail!(
            "{} is geen back-up van deze monitor, of hij hoort bij andere sleutels",
            backup.display()
        ),
    }
    let partial = db_path.with_extension("db.restore");
    std::fs::copy(backup, &partial).context("back-up kopiëren mislukt")?;
    for ext in ["db-wal", "db-shm"] {
        let side = db_path.with_extension(ext);
        if side.exists() {
            std::fs::remove_file(&side)
                .with_context(|| format!("{} verwijderen mislukt", side.display()))?;
        }
    }
    std::fs::rename(&partial, db_path).context("back-up terugzetten mislukt")?;
    Ok(())
}

/// Removes expired sessions and linking codes.
pub async fn cleanup(db: &SqlitePool, now: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM sessions WHERE last_seen_at < ? OR created_at < ?")
        .bind(now - auth::SESSION_IDLE_SECS)
        .bind(now - auth::SESSION_MAX_SECS)
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM telegram_codes WHERE expires_at < ?")
        .bind(now)
        .execute(db)
        .await?;
    Ok(())
}

/// Replaces raw readings older than a year with one average per hour, as the
/// spec says ("raw data 1 year, then hourly averages forever").
pub async fn thin_old_readings(db: &SqlitePool, now: i64) -> anyhow::Result<u64> {
    // Only whole hours, so an hour is never half raw and half averaged.
    let cutoff = (now - RAW_KEEP_SECS) / 3600 * 3600;
    let mut tx = db.begin().await?;
    // Hours that still have more than one reading need averaging.
    sqlx::query(
        "CREATE TEMP TABLE IF NOT EXISTS hourly AS
         SELECT device_id, measured_at / 3600 * 3600 AS hour,
                AVG(temp_c) AS temp_c, AVG(rh) AS rh, MAX(received_at) AS received_at
         FROM readings WHERE 0",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM temp.hourly")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO temp.hourly
         SELECT device_id, measured_at / 3600 * 3600, AVG(temp_c), AVG(rh), MAX(received_at)
         FROM readings WHERE measured_at < ?
         GROUP BY device_id, measured_at / 3600
         HAVING COUNT(*) > 1 OR MIN(measured_at) % 3600 != 0",
    )
    .bind(cutoff)
    .execute(&mut *tx)
    .await?;
    let removed = sqlx::query(
        "DELETE FROM readings WHERE measured_at < ? AND EXISTS (
             SELECT 1 FROM temp.hourly h
             WHERE h.device_id = readings.device_id
               AND h.hour = readings.measured_at / 3600 * 3600)",
    )
    .bind(cutoff)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query(
        "INSERT INTO readings (device_id, measured_at, received_at, temp_c, rh)
         SELECT device_id, hour, received_at, temp_c, rh FROM temp.hourly",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM temp.hourly")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(removed)
}

/// Everything that runs once a night. Each part runs even if another fails.
pub async fn nightly(db: &SqlitePool, backup_dir: Option<&Path>, now: i64) {
    if let Err(err) = cleanup(db, now).await {
        tracing::warn!("cleanup: {err:#}");
    }
    match thin_old_readings(db, now).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(removed = n, "old readings turned into hourly averages"),
        Err(err) => tracing::warn!("retention: {err:#}"),
    }
    let Some(dir) = backup_dir else { return };
    match backup(db, dir, now).await {
        Ok(path) => {
            tracing::info!("backup written to {}", path.display());
            let _ = notify::set_state(db, "backup_ok_at", &now.to_string()).await;
            let _ = notify::set_state(db, "backup_error", "").await;
        }
        Err(err) => {
            tracing::error!("backup failed: {err:#}");
            let _ = notify::set_state(db, "backup_error", &format!("{err:#}")).await;
        }
    }
}

/// Seconds from `now` until the next 03:00 Dutch time.
pub fn secs_until_3am(now: i64) -> i64 {
    let Some(local) = Amsterdam.timestamp_opt(now, 0).single() else {
        return 3600;
    };
    let today = local.date_naive();
    for day in [today, today + Days::new(1)] {
        if let Some(t) = Amsterdam
            .from_local_datetime(&day.and_hms_opt(3, 0, 0).expect("valid time"))
            .earliest()
            && t.timestamp() > now
        {
            return t.timestamp() - now;
        }
    }
    86_400
}

/// Runs forever: wait for 03:00, do the nightly jobs, repeat.
pub async fn run(db: SqlitePool, backup_dir: Option<PathBuf>) {
    loop {
        let wait = secs_until_3am(crate::devices::now());
        tokio::time::sleep(std::time::Duration::from_secs(wait.max(1) as u64)).await;
        nightly(&db, backup_dir.as_deref(), crate::devices::now()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_three_oclock() {
        let at = |d, h, m| {
            Amsterdam
                .with_ymd_and_hms(2026, 12, d, h, m, 0)
                .unwrap()
                .timestamp()
        };
        assert_eq!(secs_until_3am(at(14, 2, 0)), 3600);
        assert_eq!(secs_until_3am(at(14, 3, 0)), 86_400);
        assert_eq!(secs_until_3am(at(14, 22, 0)), 5 * 3600);
    }
}
