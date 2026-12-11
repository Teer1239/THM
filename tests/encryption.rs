//! The database file must be unreadable without the right key.

use storage_monitor::{db, devices, secrets};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("thm-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn database_is_encrypted_on_disk() {
    let dir = temp_dir("enc");
    let path = dir.join("test.db");
    let path = path.to_str().unwrap();
    let key = "11".repeat(32);

    let pool = db::connect(path, &key).await.unwrap();
    devices::add(&pool, "zichtbare-naam").await.unwrap();
    pool.close().await;

    // The raw file must not contain the plain-text device name or the SQLite header.
    let bytes = std::fs::read(path).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"));
    assert!(!bytes.windows(14).any(|w| w == b"zichtbare-naam"));

    // A wrong key is refused.
    assert!(db::connect(path, &"22".repeat(32)).await.is_err());

    // The right key works and the data is there.
    let pool = db::connect(path, &key).await.unwrap();
    assert_eq!(devices::list(&pool).await.unwrap().len(), 1);
}

#[test]
fn secrets_are_created_once_and_private() {
    let dir = temp_dir("secrets").join("secrets");
    let first = secrets::load_or_create(&dir).unwrap();
    let second = secrets::load_or_create(&dir).unwrap();
    assert_eq!(
        first.db_key, second.db_key,
        "keys must not change between starts"
    );
    assert_ne!(first.db_key, first.session_key);
    assert_eq!(first.db_key.len(), 64);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("db.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
