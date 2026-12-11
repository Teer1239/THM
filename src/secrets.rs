//! Secret keys that the program creates itself on first start.
//!
//! They live in `<data dir>/secrets/`, readable only by the user the program
//! runs as. Nobody has to type or invent them.
//!
//! - `db.key`: encrypts the database file (SQLCipher, AES-256).
//! - `session.key`: signs login cookies (used from milestone 2).
//!
//! IMPORTANT: without `db.key` the database cannot be read, not even by you.
//! Keep a copy of the `secrets` folder somewhere safe, separate from the backups.

use anyhow::{Context, bail};
use rand::RngCore;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct Secrets {
    /// 32 random bytes as 64 hex characters.
    pub db_key: String,
    pub session_key: String,
}

/// Reads the secrets from `dir`, creating any that do not exist yet.
pub fn load_or_create(dir: &Path) -> anyhow::Result<Secrets> {
    create_private_dir(dir)?;
    Ok(Secrets {
        db_key: load_or_create_key(&dir.join("db.key"))?,
        session_key: load_or_create_key(&dir.join("session.key"))?,
    })
}

pub fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn load_or_create_key(path: &PathBuf) -> anyhow::Result<String> {
    if path.exists() {
        let key = fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?
            .trim()
            .to_string();
        if key.len() != 64 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "{} is not a valid key (expected 64 hex characters)",
                path.display()
            );
        }
        return Ok(key);
    }

    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let key = hex::encode(bytes);

    // Create the file so that only the owner can read it (mode 600), and fail
    // if it appeared in the meantime instead of overwriting it.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    writeln!(file, "{key}")?;
    file.sync_all()?;
    tracing::info!("generated new secret {}", path.display());
    Ok(key)
}
