//! Who gets which Telegram message, and when.
//!
//! - Users link their Telegram account with a one-time code from the website.
//! - Urgent messages (frost, heat, too humid) go out straight away.
//! - Other messages wait while the user has quiet hours (default 22:00-07:00).
//! - "/stil 2u" mutes all alerts for that user for 2 hours.
//!
//! This module only decides and stores; `telegram.rs` does the sending. That
//! split keeps the rules testable without a real Telegram connection.

use chrono::{TimeZone, Timelike};
use chrono_tz::Europe::Amsterdam;
use rand::Rng;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

/// How long a linking code stays valid.
pub const CODE_VALID_SECS: i64 = 15 * 60;

/// A message for one website user.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub user_id: i64,
    pub text: String,
    /// Urgent messages ignore quiet hours (but not "/stil").
    pub urgent: bool,
}

/// A message ready to send to a Telegram chat.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub chat_id: i64,
    pub text: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Link {
    pub user_id: i64,
    pub chat_id: i64,
    pub linked_at: i64,
    pub quiet_start: i64,
    pub quiet_end: i64,
    pub muted_until: Option<i64>,
}

// ------------------------------------------------------------- linking ---

/// Letters and digits that cannot be mixed up (no 0/O, 1/I/L).
const CODE_CHARS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

fn hash_code(code: &str) -> String {
    hex::encode(Sha256::digest(normalize_code(code).as_bytes()))
}

/// "abcd-efgh " → "ABCDEFGH".
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// `true` if the text looks like a linking code (8 code characters).
pub fn looks_like_code(text: &str) -> bool {
    let n = normalize_code(text);
    n.len() == 8 && n.bytes().all(|b| CODE_CHARS.contains(&b))
}

/// Makes a new one-time code for a user, e.g. "K7QM-2XPA". Older codes of
/// that user stop working.
pub async fn create_code(db: &SqlitePool, user_id: i64, now: i64) -> anyhow::Result<String> {
    // In its own block, so the random generator is gone before the first
    // `.await` (it may not move between threads).
    let raw: String = {
        let mut rng = rand::rng();
        (0..8)
            .map(|_| CODE_CHARS[rng.random_range(0..CODE_CHARS.len())] as char)
            .collect()
    };
    let code = format!("{}-{}", &raw[..4], &raw[4..]);
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM telegram_codes WHERE user_id = ? OR expires_at < ?")
        .bind(user_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO telegram_codes (code_hash, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(hash_code(&code))
        .bind(user_id)
        .bind(now + CODE_VALID_SECS)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(code)
}

/// Uses a code: links the chat to the code's user and returns that user's id.
/// `None` if the code is wrong, used or expired.
pub async fn redeem_code(
    db: &SqlitePool,
    code: &str,
    chat_id: i64,
    now: i64,
) -> anyhow::Result<Option<i64>> {
    let mut tx = db.begin().await?;
    let user_id: Option<i64> = sqlx::query_scalar(
        "DELETE FROM telegram_codes WHERE code_hash = ? AND expires_at >= ? RETURNING user_id",
    )
    .bind(hash_code(code))
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(user_id) = user_id else {
        return Ok(None);
    };
    // One chat belongs to one user: a chat linked before is moved.
    sqlx::query("DELETE FROM telegram_links WHERE chat_id = ? OR user_id = ?")
        .bind(chat_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO telegram_links (user_id, chat_id, linked_at) VALUES (?, ?, ?)")
        .bind(user_id)
        .bind(chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(user_id))
}

pub async fn link_for_user(db: &SqlitePool, user_id: i64) -> anyhow::Result<Option<Link>> {
    Ok(
        sqlx::query_as("SELECT * FROM telegram_links WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(db)
            .await?,
    )
}

/// The linked user of a chat, but only if that user may still log in.
pub async fn link_for_chat(db: &SqlitePool, chat_id: i64) -> anyhow::Result<Option<Link>> {
    Ok(sqlx::query_as(
        "SELECT l.* FROM telegram_links l JOIN users u ON u.id = l.user_id
         WHERE l.chat_id = ? AND u.disabled = 0",
    )
    .bind(chat_id)
    .fetch_optional(db)
    .await?)
}

pub async fn unlink(db: &SqlitePool, user_id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM telegram_links WHERE user_id = ?")
        .bind(user_id)
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM telegram_outbox WHERE user_id = ?")
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_quiet_hours(
    db: &SqlitePool,
    user_id: i64,
    start: i64,
    end: i64,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        (0..24).contains(&start) && (0..24).contains(&end),
        "hour out of range"
    );
    sqlx::query("UPDATE telegram_links SET quiet_start = ?, quiet_end = ? WHERE user_id = ?")
        .bind(start)
        .bind(end)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

/// "/stil": no alerts until `until` (`None` turns alerts back on).
pub async fn mute(db: &SqlitePool, user_id: i64, until: Option<i64>) -> anyhow::Result<()> {
    sqlx::query("UPDATE telegram_links SET muted_until = ? WHERE user_id = ?")
        .bind(until)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

// ------------------------------------------------------------ recipients ---

/// Users who get alerts: everyone linked whose account is active.
pub async fn everyone(db: &SqlitePool) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT l.user_id FROM telegram_links l JOIN users u ON u.id = l.user_id
         WHERE u.disabled = 0",
    )
    .fetch_all(db)
    .await?)
}

/// Linked admins, for messages about the Pi itself.
pub async fn admins(db: &SqlitePool) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT l.user_id FROM telegram_links l JOIN users u ON u.id = l.user_id
         WHERE u.disabled = 0 AND u.role = 'admin'",
    )
    .fetch_all(db)
    .await?)
}

/// The same text for several users.
pub fn to_all(users: &[i64], text: &str, urgent: bool) -> Vec<Note> {
    users
        .iter()
        .map(|&user_id| Note {
            user_id,
            text: text.to_string(),
            urgent,
        })
        .collect()
}

// ----------------------------------------------------------- quiet hours ---

/// Local hour (0-23) in the Netherlands at Unix time `ts`.
fn local_hour(ts: i64) -> u32 {
    Amsterdam
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.hour())
        .unwrap_or(12)
}

/// `true` if `ts` falls in the quiet hours `start`..`end` (local time).
pub fn in_quiet_hours(ts: i64, start: i64, end: i64) -> bool {
    if start == end {
        return false;
    }
    let h = local_hour(ts) as i64;
    if start < end {
        h >= start && h < end
    } else {
        h >= start || h < end
    }
}

/// The first whole hour at or after `ts` that is outside the quiet hours.
pub fn end_of_quiet(ts: i64, start: i64, end: i64) -> i64 {
    let mut t = ts;
    for _ in 0..25 {
        if !in_quiet_hours(t, start, end) {
            return t;
        }
        // Jump to the start of the next hour.
        t = (t / 3600 + 1) * 3600;
    }
    ts
}

/// Turns notes into messages to send now, applying "/stil" and quiet hours.
/// Notes held back by quiet hours are stored in the outbox.
pub async fn route(db: &SqlitePool, notes: Vec<Note>, now: i64) -> anyhow::Result<Vec<Outgoing>> {
    let mut out = Vec::new();
    for note in notes {
        let Some(link) = link_for_user(db, note.user_id).await? else {
            continue;
        };
        if link.muted_until.is_some_and(|t| t > now) {
            continue;
        }
        if !note.urgent && in_quiet_hours(now, link.quiet_start, link.quiet_end) {
            sqlx::query(
                "INSERT INTO telegram_outbox (user_id, text, created_at, send_after)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(note.user_id)
            .bind(&note.text)
            .bind(now)
            .bind(end_of_quiet(now, link.quiet_start, link.quiet_end))
            .execute(db)
            .await?;
            continue;
        }
        out.push(Outgoing {
            chat_id: link.chat_id,
            text: note.text,
        });
    }
    Ok(out)
}

/// Held-back messages whose quiet hours are over. They are removed from the
/// outbox and prefixed with the time they were written.
pub async fn due_from_outbox(db: &SqlitePool, now: i64) -> anyhow::Result<Vec<Outgoing>> {
    let rows: Vec<(i64, i64, String, i64)> = sqlx::query_as(
        "DELETE FROM telegram_outbox WHERE send_after <= ?
         RETURNING user_id, created_at, text, id",
    )
    .bind(now)
    .fetch_all(db)
    .await?;
    let mut rows = rows;
    rows.sort_by_key(|r| r.3);
    let mut out = Vec::new();
    for (user_id, created_at, text, _) in rows {
        if let Some(link) = link_for_user(db, user_id).await? {
            out.push(Outgoing {
                chat_id: link.chat_id,
                text: format!(
                    "(Bericht van {})\n{text}",
                    crate::web::local_time(created_at)
                ),
            });
        }
    }
    Ok(out)
}

// -------------------------------------------------------------- app state ---

pub async fn get_state(db: &SqlitePool, key: &str) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT value FROM app_state WHERE key = ?")
            .bind(key)
            .fetch_optional(db)
            .await?,
    )
}

pub async fn set_state(db: &SqlitePool, key: &str, value: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO app_state (key, value) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unix time for a local Dutch date and time (winter: UTC+1).
    fn local(h: u32, m: u32) -> i64 {
        Amsterdam
            .with_ymd_and_hms(2026, 12, 14, h, m, 0)
            .unwrap()
            .timestamp()
    }

    #[test]
    fn quiet_hours_across_midnight() {
        assert!(in_quiet_hours(local(23, 0), 22, 7));
        assert!(in_quiet_hours(local(3, 0), 22, 7));
        assert!(!in_quiet_hours(local(7, 0), 22, 7));
        assert!(!in_quiet_hours(local(12, 0), 22, 7));
        assert!(!in_quiet_hours(local(3, 0), 8, 8));
        // Daytime quiet hours work too.
        assert!(in_quiet_hours(local(13, 0), 12, 14));
    }

    #[test]
    fn quiet_hours_end_at_seven() {
        assert_eq!(end_of_quiet(local(23, 40), 22, 7), local(7, 0) + 86_400);
        assert_eq!(end_of_quiet(local(3, 15), 22, 7), local(7, 0));
        assert_eq!(end_of_quiet(local(12, 5), 22, 7), local(12, 5));
    }

    #[test]
    fn codes() {
        assert!(looks_like_code("k7qm-2xpa"));
        assert!(looks_like_code("K7QM 2XPA"));
        assert!(!looks_like_code("hallo daar"));
        assert!(!looks_like_code("K7QM-2XP0")); // 0 is not a code character
        assert_eq!(hash_code("k7qm-2xpa"), hash_code("K7QM2XPA"));
    }
}
