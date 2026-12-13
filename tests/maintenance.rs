//! Tests for the nightly jobs: USB backup, cleanup and data retention.

use sqlx::SqlitePool;
use storage_monitor::{alerts, auth, db, devices, maintenance, notify};

const KEY: &str = "3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c";
const NOW: i64 = 1_797_000_000;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("thm-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn setup_admin(pool: &SqlitePool) -> i64 {
    auth::create_user(
        pool,
        "teer",
        "Teer",
        auth::Role::Admin,
        "een lang wachtwoord",
        false,
    )
    .await
    .unwrap();
    auth::find_user(pool, "teer").await.unwrap().unwrap().id
}

#[tokio::test]
async fn backup_is_encrypted_and_restorable() {
    let dir = temp_dir("backup");
    let usb = dir.join("usb");
    std::fs::create_dir_all(&usb).unwrap();
    std::fs::write(usb.join(maintenance::MARKER), "").unwrap();

    let pool = db::connect(dir.join("live.db").to_str().unwrap(), KEY)
        .await
        .unwrap();
    devices::add(&pool, "geheime-naam").await.unwrap();

    let file = maintenance::backup(&pool, &usb, NOW).await.unwrap();
    assert!(
        file.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("thm-")
    );

    // The copy on the stick is encrypted like the original...
    let bytes = std::fs::read(&file).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"));
    assert!(!bytes.windows(12).any(|w| w == b"geheime-naam"));
    // ...refuses the wrong key...
    assert!(
        db::connect(file.to_str().unwrap(), &"44".repeat(32))
            .await
            .is_err()
    );
    // ...and opens with the right key, data included.
    let restored = db::connect(file.to_str().unwrap(), KEY).await.unwrap();
    let list = devices::list(&restored).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "geheime-naam");
}

#[tokio::test]
async fn backup_keeps_the_last_fourteen() {
    let dir = temp_dir("prune");
    std::fs::write(dir.join(maintenance::MARKER), "").unwrap();
    let pool = db::connect(dir.join("live.sqlite").to_str().unwrap(), KEY)
        .await
        .unwrap();
    for day in 0..20 {
        maintenance::backup(&pool, &dir, NOW + day * 86_400)
            .await
            .unwrap();
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".db"))
        .collect();
    names.sort();
    assert_eq!(names.len(), maintenance::KEEP);
    // The newest one is kept.
    let newest = maintenance::backup(&pool, &dir, NOW + 19 * 86_400)
        .await
        .unwrap();
    assert_eq!(
        names.last().unwrap(),
        newest.file_name().unwrap().to_str().unwrap()
    );
}

#[tokio::test]
async fn missing_stick_is_an_error_and_alerts_admins() {
    let dir = temp_dir("nostick");
    let live = temp_dir("nostick-live");
    let pool = db::connect(live.join("live.db").to_str().unwrap(), KEY)
        .await
        .unwrap();
    let admin = setup_admin(&pool).await;
    let code = notify::create_code(&pool, admin, NOW).await.unwrap();
    notify::redeem_code(&pool, &code, 777, NOW)
        .await
        .unwrap()
        .unwrap();

    let err = maintenance::backup(&pool, &dir, NOW).await.unwrap_err();
    assert!(format!("{err:#}").contains("USB-stick niet gevonden"));
    // Nothing was written to the (wrong) folder.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

    maintenance::nightly(&pool, Some(&dir), NOW).await;
    let notes = alerts::check_pi(&pool, &dir, Some(&dir), NOW)
        .await
        .unwrap();
    let backup: Vec<_> = notes
        .iter()
        .filter(|n| n.text.contains("back-up"))
        .collect();
    assert_eq!(backup.len(), 1, "{notes:?}");
    assert_eq!(backup[0].user_id, admin);

    // Fix the stick: the next night sends "works again".
    std::fs::write(dir.join(maintenance::MARKER), "").unwrap();
    maintenance::nightly(&pool, Some(&dir), NOW + 86_400).await;
    let notes = alerts::check_pi(&pool, &dir, Some(&dir), NOW + 86_400)
        .await
        .unwrap();
    assert!(
        notes.iter().any(|n| n.text.contains("werkt weer")),
        "{notes:?}"
    );
}

#[tokio::test]
async fn cleanup_removes_expired_sessions() {
    let pool = db::connect(":memory:", KEY).await.unwrap();
    let user = setup_admin(&pool).await;
    for (hash, created, seen) in [
        ("old-idle", NOW - 10 * 86_400, NOW - 8 * 86_400),
        ("too-long", NOW - 31 * 86_400, NOW - 60),
        ("fresh", NOW - 86_400, NOW - 60),
    ] {
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, csrf_token, created_at, last_seen_at)
             VALUES (?, ?, 'x', ?, ?)",
        )
        .bind(hash)
        .bind(user)
        .bind(created)
        .bind(seen)
        .execute(&pool)
        .await
        .unwrap();
    }
    maintenance::cleanup(&pool, NOW).await.unwrap();
    let left: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM sessions")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, vec!["fresh".to_string()]);
}

#[tokio::test]
async fn old_readings_become_hourly_averages() {
    let pool = db::connect(":memory:", KEY).await.unwrap();
    devices::add(&pool, "opslag-1").await.unwrap();
    let device = devices::find_by_name(&pool, "opslag-1")
        .await
        .unwrap()
        .unwrap()
        .id;
    let old_hour = (NOW - 400 * 86_400) / 3600 * 3600;
    let recent = NOW - 86_400;
    let rows = [
        (old_hour, 10.0, 60.0),
        (old_hour + 900, 11.0, 62.0),
        (old_hour + 1800, 12.0, 64.0),
        (old_hour + 2700, 13.0, 66.0),
        (recent, 5.0, 80.0),
        (recent + 900, 6.0, 81.0),
    ];
    for (t, temp, rh) in rows {
        sqlx::query(
            "INSERT INTO readings (device_id, measured_at, received_at, temp_c, rh)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(device)
        .bind(t)
        .bind(t)
        .bind(temp)
        .bind(rh)
        .execute(&pool)
        .await
        .unwrap();
    }
    let removed = maintenance::thin_old_readings(&pool, NOW).await.unwrap();
    assert_eq!(removed, 4);
    let all: Vec<(i64, f64, f64)> =
        sqlx::query_as("SELECT measured_at, temp_c, rh FROM readings ORDER BY measured_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], (old_hour, 11.5, 63.0));
    // Recent readings are untouched.
    assert_eq!(all[1].0, recent);
    assert_eq!(all[2].0, recent + 900);
    // Running again changes nothing.
    assert_eq!(maintenance::thin_old_readings(&pool, NOW).await.unwrap(), 0);
}

#[tokio::test]
async fn restore_puts_the_backup_back() {
    let dir = temp_dir("restore");
    let usb = dir.join("usb");
    std::fs::create_dir_all(&usb).unwrap();
    std::fs::write(usb.join(maintenance::MARKER), "").unwrap();
    let live = dir.join("storage-monitor.db");
    let pool = db::connect(live.to_str().unwrap(), KEY).await.unwrap();
    devices::add(&pool, "voor-backup").await.unwrap();
    let file = maintenance::backup(&pool, &usb, NOW).await.unwrap();
    devices::add(&pool, "na-backup").await.unwrap();
    pool.close().await;

    // A backup with other keys is refused and nothing changes.
    let other = dir.join("other.db");
    let p = db::connect(other.to_str().unwrap(), &"55".repeat(32))
        .await
        .unwrap();
    p.close().await;
    let err = maintenance::restore(&other, &live, KEY).await.unwrap_err();
    assert!(format!("{err:#}").contains("andere sleutels"), "{err:#}");
    let pool = db::connect(live.to_str().unwrap(), KEY).await.unwrap();
    assert_eq!(devices::list(&pool).await.unwrap().len(), 2);
    pool.close().await;

    // The real backup brings back the state of that night.
    maintenance::restore(&file, &live, KEY).await.unwrap();
    let pool = db::connect(live.to_str().unwrap(), KEY).await.unwrap();
    let names: Vec<String> = devices::list(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, vec!["voor-backup".to_string()]);
}
