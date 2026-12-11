//! Opening the SQLite database and keeping its tables up to date.

use anyhow::Context;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::str::FromStr;

/// Opens (and creates, if needed) the database file at `path`, then runs any
/// migrations in the `migrations/` folder that have not run yet.
///
/// Use `":memory:"` as the path for a throw-away database (used in tests).
pub async fn connect(path: &str) -> anyhow::Result<SqlitePool> {
    let in_memory = path == ":memory:";
    let url = if in_memory {
        "sqlite::memory:".to_string()
    } else {
        format!("sqlite://{path}")
    };

    let options = SqliteConnectOptions::from_str(&url)?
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
