//! Opening the SQLite database and keeping its tables up to date.

use anyhow::Context;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::str::FromStr;

/// Opens (and creates, if needed) the encrypted database file at `path`, then
/// runs any migrations in the `migrations/` folder that have not run yet.
///
/// `key` is the 64-hex-character key from `secrets::load_or_create`. The file
/// on disk is encrypted with it, so a copy of the file (a stolen SD card or USB
/// backup) is unreadable without the key.
///
/// Use `":memory:"` as the path for a throw-away database (used in tests).
pub async fn connect(path: &str, key: &str) -> anyhow::Result<SqlitePool> {
    let in_memory = path == ":memory:";
    let url = if in_memory {
        "sqlite::memory:".to_string()
    } else {
        format!("sqlite://{path}")
    };

    if key.len() != 64 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!("database key must be 64 hex characters");
    }

    let options = SqliteConnectOptions::from_str(&url)?
        // SQLCipher: `x'...'` means "use these raw key bytes", which skips the
        // slow password-stretching step (the key is already random).
        // sqlx always sends the `key` pragma first, as SQLCipher requires.
        .pragma("key", format!("\"x'{key}'\""))
        .create_if_missing(true)
        .foreign_keys(true)
        // WAL mode lets the website read while a reading is being written.
        .journal_mode(if in_memory {
            SqliteJournalMode::Memory
        } else {
            SqliteJournalMode::Wal
        });

    let pool = SqlitePoolOptions::new()
        // An in-memory database exists only inside one connection, so tests use exactly one.
        .max_connections(if in_memory { 1 } else { 5 })
        .connect_with(options)
        .await
        .with_context(|| format!("could not open database {path}"))?;

    // `sqlx::migrate!` copies the SQL files into the program when it is compiled,
    // so the binary on the Pi needs no separate migrations folder.
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("database migration failed")?;

    Ok(pool)
}
