//! Users, passwords, sessions and the audit log.
//!
//! - Passwords are hashed with Argon2id, which is deliberately slow and uses a
//!   lot of memory, so stolen hashes are very expensive to crack.
//! - A login creates a session: a random token in a cookie. The database stores
//!   only an HMAC of the token (keyed with `session.key`).
//! - Sessions end after 7 days without use, or 30 days after login.

use anyhow::{Context, bail};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use hmac::{Hmac, Mac};
use rand::{Rng, RngCore};
use sha2::Sha256;
use sqlx::SqlitePool;

use crate::devices::now;

pub const SESSION_IDLE_SECS: i64 = 7 * 24 * 3600;
pub const SESSION_MAX_SECS: i64 = 30 * 24 * 3600;
pub const MIN_PASSWORD_CHARS: usize = 12;
pub const MAX_PASSWORD_CHARS: usize = 128;

// ---------------------------------------------------------------- roles ---

/// What a user may do. See the "Users and roles" part of the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Operator,
    Viewer,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Admin, Role::Operator, Role::Viewer];

    /// How the role is stored in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Operator => "operator",
            Role::Viewer => "viewer",
        }
    }

    /// How the role is shown on the (Dutch) website.
    pub fn label(self) -> &'static str {
        match self {
            Role::Admin => "Beheerder",
            Role::Operator => "Operator",
            Role::Viewer => "Kijker",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }
}

// ---------------------------------------------------------------- users ---

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    #[sqlx(rename = "role")]
    pub role_name: String,
    pub must_change_password: bool,
    pub disabled: bool,
    pub created_at: i64,
}

impl User {
    pub fn role(&self) -> Role {
        Role::parse(&self.role_name).unwrap_or(Role::Viewer)
    }
    pub fn is_admin(&self) -> bool {
        self.role() == Role::Admin
    }
    /// Operators and admins may change the alert limits; viewers only look.
    pub fn can_set_limits(&self) -> bool {
        matches!(self.role(), Role::Admin | Role::Operator)
    }
}

const USER_COLUMNS: &str =
    "id, username, display_name, role, must_change_password, disabled, created_at";

pub async fn find_user(db: &SqlitePool, username: &str) -> anyhow::Result<Option<User>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {USER_COLUMNS} FROM users WHERE username = ?"
    ))
    .bind(username.trim())
    .fetch_optional(db)
    .await?)
}

pub async fn find_user_by_id(db: &SqlitePool, id: i64) -> anyhow::Result<Option<User>> {
    Ok(
        sqlx::query_as(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?"))
            .bind(id)
            .fetch_optional(db)
            .await?,
    )
}

pub async fn list_users(db: &SqlitePool) -> anyhow::Result<Vec<User>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {USER_COLUMNS} FROM users ORDER BY display_name COLLATE NOCASE"
    ))
    .fetch_all(db)
    .await?)
}

/// Number of admins that can still log in. Must never drop to 0.
pub async fn active_admin_count(db: &SqlitePool) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0")
            .fetch_one(db)
            .await?,
    )
}

/// Checks a user name: 3 to 32 letters, digits, dots, dashes or underscores.
pub fn validate_username(name: &str) -> Result<(), &'static str> {
    let ok_len = (3..=32).contains(&name.chars().count());
    let ok_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if ok_len && ok_chars {
        Ok(())
    } else {
        Err(
            "Gebruikersnaam: 3 tot 32 tekens, alleen letters, cijfers, punt, streepje of underscore.",
        )
    }
}

/// Checks a new password. Returns a Dutch message for the user if it is not OK.
pub fn validate_new_password(password: &str, username: &str) -> Result<(), &'static str> {
    let n = password.chars().count();
    if n < MIN_PASSWORD_CHARS {
        return Err("Het wachtwoord moet minstens 12 tekens lang zijn.");
    }
    if n > MAX_PASSWORD_CHARS {
        return Err("Het wachtwoord mag hoogstens 128 tekens lang zijn.");
    }
    if password.trim().eq_ignore_ascii_case(username.trim()) {
        return Err("Het wachtwoord mag niet gelijk zijn aan je gebruikersnaam.");
    }
    Ok(())
}

/// A temporary password that is easy to read aloud or copy: 3 groups of 4
/// characters, without look-alikes such as 0/O and 1/l (about 62 bits).
pub fn generate_temp_password() -> String {
    const CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut rng = rand::rng();
    let group = |rng: &mut rand::rngs::ThreadRng| -> String {
        (0..4)
            .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
            .collect()
    };
    format!(
        "{}-{}-{}",
        group(&mut rng),
        group(&mut rng),
        group(&mut rng)
    )
}

/// Hashes a password with Argon2id. Slow on purpose (about 0.1 s on a Pi 4),
/// so call it from `spawn_blocking` in web handlers (see `hash_password_async`).
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("salt: {e}"))?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("hashing failed: {e}"))?
        .to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| {
            Argon2::default()
                .verify_password(password.as_bytes(), &h)
                .is_ok()
        })
        .unwrap_or(false)
}

/// Runs the slow hash on a separate thread, so the web server keeps
/// answering other requests meanwhile.
pub async fn hash_password_async(password: String) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || hash_password(&password)).await?
}

pub async fn create_user(
    db: &SqlitePool,
    username: &str,
    display_name: &str,
    role: Role,
    password: &str,
    must_change_password: bool,
) -> anyhow::Result<i64> {
    let username = username.trim();
    if let Err(msg) = validate_username(username) {
        bail!(msg);
    }
    let display_name = display_name.trim();
    let display_name = if display_name.is_empty() {
        username
    } else {
        display_name
    };
    let hash = hash_password_async(password.to_string()).await?;
    let now = now();
    let id = sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role, must_change_password,
                            created_at, password_changed_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(username)
    .bind(display_name)
    .bind(hash)
    .bind(role.as_str())
    .bind(must_change_password)
    .bind(now)
    .bind(now)
    .execute(db)
    .await
    .with_context(|| format!("could not create user '{username}' (does it already exist?)"))?
    .last_insert_rowid();
    Ok(id)
}

/// Sets a new password and logs the user out everywhere.
/// `temporary`: the user must choose a new one at the next login.
pub async fn set_password(
    db: &SqlitePool,
    user_id: i64,
    password: &str,
    temporary: bool,
) -> anyhow::Result<()> {
    let hash = hash_password_async(password.to_string()).await?;
    let mut tx = db.begin().await?;
    sqlx::query(
        "UPDATE users SET password_hash = ?, must_change_password = ?, password_changed_at = ?
         WHERE id = ?",
    )
    .bind(hash)
    .bind(temporary)
    .bind(now())
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn password_hash_of(db: &SqlitePool, user_id: i64) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_one(db)
            .await?,
    )
}

pub async fn set_role(db: &SqlitePool, user_id: i64, role: Role) -> anyhow::Result<()> {
    sqlx::query("UPDATE users SET role = ? WHERE id = ?")
        .bind(role.as_str())
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Disabling also logs the user out everywhere.
pub async fn set_disabled(db: &SqlitePool, user_id: i64, disabled: bool) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE users SET disabled = ? WHERE id = ?")
        .bind(disabled)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if disabled {
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn delete_user(db: &SqlitePool, user_id: i64) -> anyhow::Result<()> {
    // Sessions go too, through ON DELETE CASCADE.
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

// ------------------------------------------------------------- sessions ---

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Session {
    pub id: i64,
    pub user_id: i64,
    pub csrf_token: String,
    pub created_at: i64,
    pub last_seen_at: i64,
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

/// HMAC-SHA256 of the cookie token, keyed with `session.key`.
fn token_hash(session_key: &[u8], token: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(session_key).expect("HMAC takes any key size");
    mac.update(token.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Starts a session and returns the token for the cookie.
pub async fn create_session(
    db: &SqlitePool,
    session_key: &[u8],
    user_id: i64,
) -> anyhow::Result<String> {
    let token = random_hex(32);
    let now = now();
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, csrf_token, created_at, last_seen_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(token_hash(session_key, &token))
    .bind(user_id)
    .bind(random_hex(32))
    .bind(now)
    .bind(now)
    .execute(db)
    .await?;
    Ok(token)
}

/// Finds the session and user for a cookie token. Expired sessions and
/// disabled users give `None`.
pub async fn lookup_session(
    db: &SqlitePool,
    session_key: &[u8],
    token: &str,
) -> anyhow::Result<Option<(Session, User)>> {
    let hash = token_hash(session_key, token);
    let Some(session): Option<Session> = sqlx::query_as(
        "SELECT id, user_id, csrf_token, created_at, last_seen_at FROM sessions WHERE token_hash = ?",
    )
    .bind(&hash)
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };

    let now = now();
    if now - session.last_seen_at > SESSION_IDLE_SECS || now - session.created_at > SESSION_MAX_SECS
    {
        delete_session(db, session.id).await?;
        return Ok(None);
    }
    let Some(user) = find_user_by_id(db, session.user_id).await? else {
        return Ok(None);
    };
    if user.disabled {
        return Ok(None);
    }
    // Update "last seen" at most once a minute, to avoid a write on every click.
    if now - session.last_seen_at > 60 {
        sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE id = ?")
            .bind(now)
            .bind(session.id)
            .execute(db)
            .await?;
    }
    Ok(Some((session, user)))
}

pub async fn delete_session(db: &SqlitePool, session_id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM sessions WHERE id = ?")
        .bind(session_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Compares two strings in constant time, so the time taken does not reveal
/// how many characters matched (used for the CSRF token).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

// ------------------------------------------------------------ audit log ---

#[derive(Debug, sqlx::FromRow)]
pub struct AuditEntry {
    pub at: i64,
    pub actor: Option<String>,
    pub action: String,
    pub detail: String,
    pub ip: Option<String>,
}

/// Writes one line to the audit log. `action` is Dutch text for the admin.
pub async fn audit(
    db: &SqlitePool,
    actor: Option<&str>,
    action: &str,
    detail: &str,
    ip: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO audit_log (at, actor, action, detail, ip) VALUES (?, ?, ?, ?, ?)")
        .bind(now())
        .bind(actor)
        .bind(action)
        .bind(detail)
        .bind(ip)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn recent_audit(db: &SqlitePool, limit: i64) -> anyhow::Result<Vec<AuditEntry>> {
    Ok(sqlx::query_as(
        "SELECT at, actor, action, detail, ip FROM audit_log ORDER BY id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_roundtrip() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &hash));
        assert!(!verify_password("wrong", &hash));
    }

    #[test]
    fn temp_password_shape() {
        let p = generate_temp_password();
        assert_eq!(p.len(), 14);
        assert!(validate_new_password(&p, "someone").is_ok());
    }

    #[test]
    fn password_rules() {
        assert!(validate_new_password("short", "x").is_err());
        assert!(validate_new_password("teerteerteer", "teerteerteer").is_err());
        assert!(validate_new_password("a long enough password", "teer").is_ok());
    }
}
