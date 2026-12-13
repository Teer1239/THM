//! Tests for Telegram linking, commands and the alert rules.
//! No real Telegram is needed: the rules only decide what to send.

use chrono::TimeZone;
use chrono_tz::Europe::Amsterdam;
use sqlx::SqlitePool;
use std::time::Duration;
use storage_monitor::{
    alerts, auth, db, devices,
    notify::{self, Note},
    rate_limit::RateLimiter,
    telegram,
};

const CHAT: i64 = 4242;

/// Unix time for a Dutch local date and time.
fn local(day: u32, h: u32, m: u32) -> i64 {
    Amsterdam
        .with_ymd_and_hms(2026, 12, day, h, m, 0)
        .unwrap()
        .timestamp()
}

async fn setup() -> (SqlitePool, i64, i64) {
    let pool = db::connect(":memory:", &"ab".repeat(32)).await.unwrap();
    auth::create_user(
        &pool,
        "teer",
        "Teer",
        auth::Role::Admin,
        "een lang wachtwoord",
        false,
    )
    .await
    .unwrap();
    let user = auth::find_user(&pool, "teer").await.unwrap().unwrap().id;
    devices::add(&pool, "opslag-1").await.unwrap();
    let device = devices::find_by_name(&pool, "opslag-1")
        .await
        .unwrap()
        .unwrap()
        .id;
    (pool, user, device)
}

async fn link(pool: &SqlitePool, user: i64, now: i64) {
    let code = notify::create_code(pool, user, now).await.unwrap();
    let limiter = RateLimiter::new(5, Duration::from_secs(900));
    let reply = telegram::handle(pool, CHAT, &format!("/start {code}"), now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(reply.starts_with("Gekoppeld aan Teer"), "{reply}");
}

/// Adds readings every 15 minutes from `from` to `to` with the given values.
async fn readings(pool: &SqlitePool, device: i64, from: i64, to: i64, temp: f64, rh: f64) {
    let mut t = from;
    while t <= to {
        sqlx::query(
            "INSERT OR REPLACE INTO readings (device_id, measured_at, received_at, temp_c, rh)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(device)
        .bind(t)
        .bind(t)
        .bind(temp)
        .bind(rh)
        .execute(pool)
        .await
        .unwrap();
        t += 900;
    }
    sqlx::query("UPDATE devices SET last_seen_at = ? WHERE id = ?")
        .bind(to)
        .bind(device)
        .execute(pool)
        .await
        .unwrap();
}

fn texts(notes: &[Note]) -> Vec<&str> {
    notes.iter().map(|n| n.text.as_str()).collect()
}

#[tokio::test]
async fn linking_with_a_code() {
    let (pool, user, _) = setup().await;
    let now = local(14, 12, 0);
    let limiter = RateLimiter::new(5, Duration::from_secs(900));

    // Strangers get no answer at all.
    assert_eq!(
        telegram::handle(&pool, CHAT, "/status", now, &limiter)
            .await
            .unwrap(),
        None
    );
    // A wrong code gets a short answer.
    let r = telegram::handle(&pool, CHAT, "ABCD-EFGH", now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.contains("klopt niet"));

    // An expired code does not work.
    let code = notify::create_code(&pool, user, now - 3600).await.unwrap();
    let r = telegram::handle(&pool, CHAT, &code, now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.contains("klopt niet"));

    link(&pool, user, now).await;
    assert_eq!(
        notify::link_for_user(&pool, user)
            .await
            .unwrap()
            .unwrap()
            .chat_id,
        CHAT
    );

    // A code works only once.
    let code = notify::create_code(&pool, user, now).await.unwrap();
    assert!(
        telegram::handle(&pool, 1, &code, now, &limiter)
            .await
            .unwrap()
            .unwrap()
            .starts_with("Gekoppeld")
    );
    let r = telegram::handle(&pool, 2, &code, now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.contains("klopt niet"));
}

#[tokio::test]
async fn code_guessing_is_limited() {
    let (pool, _, _) = setup().await;
    let limiter = RateLimiter::new(5, Duration::from_secs(900));
    for _ in 0..5 {
        telegram::handle(&pool, CHAT, "ABCD-EFGH", 0, &limiter)
            .await
            .unwrap();
    }
    let r = telegram::handle(&pool, CHAT, "ABCD-EFGH", 0, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.contains("Te veel pogingen"));
}

#[tokio::test]
async fn status_and_mute_commands() {
    let (pool, user, device) = setup().await;
    let now = local(14, 12, 0);
    readings(&pool, device, now - 3600, now - 300, 8.25, 64.0).await;
    link(&pool, user, now).await;
    let limiter = RateLimiter::new(5, Duration::from_secs(900));

    let r = telegram::handle(&pool, CHAT, "/status", now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.contains("opslag-1: Alles in orde"), "{r}");
    assert!(
        r.contains("Temperatuur 8,2 °C") || r.contains("Temperatuur 8,3 °C"),
        "{r}"
    );

    let r = telegram::handle(&pool, CHAT, "/stil 2u", now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(r.starts_with("Geen meldingen tot"));
    let link = notify::link_for_user(&pool, user).await.unwrap().unwrap();
    assert_eq!(link.muted_until, Some(now + 7200));

    // Muted: even urgent messages are dropped.
    let out = notify::route(&pool, notify::to_all(&[user], "test", true), now + 60)
        .await
        .unwrap();
    assert!(out.is_empty());

    telegram::handle(&pool, CHAT, "/stil uit", now, &limiter)
        .await
        .unwrap();
    let out = notify::route(&pool, notify::to_all(&[user], "test", true), now + 60)
        .await
        .unwrap();
    assert_eq!(out.len(), 1);
}

#[tokio::test]
async fn humid_alert_after_six_hours_repeats_and_clears() {
    let (pool, user, device) = setup().await;
    let start = local(14, 8, 0);
    link(&pool, user, start).await;

    // 5 hours at 85 %: not yet.
    readings(&pool, device, start, start + 5 * 3600, 10.0, 85.0).await;
    let notes = alerts::check_devices(&pool, start + 5 * 3600)
        .await
        .unwrap();
    assert!(notes.is_empty(), "{:?}", texts(&notes));

    // 6 hours: alert, urgent.
    readings(&pool, device, start, start + 6 * 3600, 10.0, 85.0).await;
    let now = start + 6 * 3600;
    let notes = alerts::check_devices(&pool, now).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Te vochtig in opslag-1"));
    assert!(notes[0].urgent);

    // Not again a minute later (cooldown).
    assert!(
        alerts::check_devices(&pool, now + 60)
            .await
            .unwrap()
            .is_empty()
    );

    // Repeated after 6 hours.
    readings(&pool, device, start, now + 6 * 3600, 10.0, 85.0).await;
    let notes = alerts::check_devices(&pool, now + 6 * 3600).await.unwrap();
    assert!(
        texts(&notes)
            .iter()
            .any(|t| t.starts_with("Nog steeds: 💧")),
        "{:?}",
        texts(&notes)
    );

    // Back to normal: all clear.
    let later = now + 6 * 3600 + 900;
    readings(&pool, device, later, later, 10.0, 60.0).await;
    let notes = alerts::check_devices(&pool, later).await.unwrap();
    assert!(
        texts(&notes).iter().any(|t| t.contains("weer normaal")),
        "{:?}",
        texts(&notes)
    );
}

#[tokio::test]
async fn frost_is_urgent_even_at_night_but_mould_waits_for_morning() {
    let (pool, user, device) = setup().await;
    let night = local(15, 2, 0);
    link(&pool, user, night).await;

    readings(&pool, device, night - 3600, night, 1.0, 60.0).await;
    let notes = alerts::check_devices(&pool, night).await.unwrap();
    let out = notify::route(&pool, notes, night).await.unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].text.contains("Te koud in opslag-1"));
    assert!(out[0].text.contains("vorst"), "1 °C warns about frost");
    assert_eq!(out[0].chat_id, CHAT);

    // A non-urgent message at night goes to the outbox ...
    let out = notify::route(&pool, notify::to_all(&[user], "schimmel", false), night)
        .await
        .unwrap();
    assert!(out.is_empty());
    assert!(
        notify::due_from_outbox(&pool, local(15, 6, 59))
            .await
            .unwrap()
            .is_empty()
    );
    // ... and is sent at 07:00, with the time it was written.
    let out = notify::due_from_outbox(&pool, local(15, 7, 0))
        .await
        .unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].text.contains("schimmel"));
    assert!(out[0].text.starts_with("(Bericht van 15-12-2026 02:00)"));
}

#[tokio::test]
async fn mould_alert_after_three_days() {
    let (pool, user, device) = setup().await;
    let start = local(10, 12, 0);
    link(&pool, user, start).await;
    // 77 % at 12 °C is "Hoog", but below the 80 % humid alert.
    readings(&pool, device, start, start + 71 * 3600, 12.0, 77.0).await;
    assert!(
        alerts::check_devices(&pool, start + 71 * 3600)
            .await
            .unwrap()
            .is_empty()
    );
    readings(&pool, device, start, start + 72 * 3600, 12.0, 77.0).await;
    let notes = alerts::check_devices(&pool, start + 72 * 3600)
        .await
        .unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Kans op schimmel"));
    assert!(!notes[0].urgent);
}

#[tokio::test]
async fn no_connection_alert() {
    let (pool, user, device) = setup().await;
    let t = local(14, 12, 0);
    link(&pool, user, t).await;
    readings(&pool, device, t - 3600, t, 10.0, 60.0).await;
    assert!(
        alerts::check_devices(&pool, t + 3000)
            .await
            .unwrap()
            .is_empty()
    );
    let notes = alerts::check_devices(&pool, t + 3700).await.unwrap();
    assert!(
        texts(&notes).iter().any(|x| x.contains("Geen verbinding")),
        "{:?}",
        texts(&notes)
    );
    // Old readings must not cause temperature alerts or false "all clear"s.
    let notes = alerts::check_devices(&pool, t + 5 * 3600).await.unwrap();
    assert!(notes.is_empty(), "{:?}", texts(&notes));
    readings(&pool, device, t + 5 * 3600, t + 5 * 3600, 10.0, 60.0).await;
    let notes = alerts::check_devices(&pool, t + 5 * 3600).await.unwrap();
    assert!(texts(&notes).iter().any(|x| x.contains("weer verbonden")));
}

#[tokio::test]
async fn weekly_summary_once_on_monday_morning() {
    let (pool, user, device) = setup().await;
    // 14 December 2026 is a Monday.
    let monday = local(14, 9, 0);
    link(&pool, user, monday).await;
    readings(&pool, device, monday - 7 * 86_400 + 900, monday, 6.0, 70.0).await;

    assert!(
        alerts::weekly_summary(&pool, local(14, 8, 59))
            .await
            .unwrap()
            .is_empty()
    );
    let notes = alerts::weekly_summary(&pool, monday).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Weekoverzicht"));
    assert!(
        notes[0].text.contains("gemiddeld 6,0 °C"),
        "{}",
        notes[0].text
    );
    assert!(
        alerts::weekly_summary(&pool, monday + 3600)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        alerts::weekly_summary(&pool, local(15, 9, 0))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn disabled_users_get_nothing() {
    let (pool, user, _) = setup().await;
    let now = local(14, 12, 0);
    link(&pool, user, now).await;
    assert_eq!(notify::everyone(&pool).await.unwrap(), vec![user]);
    auth::set_disabled(&pool, user, true).await.unwrap();
    assert!(notify::everyone(&pool).await.unwrap().is_empty());
    let limiter = RateLimiter::new(5, Duration::from_secs(900));
    assert_eq!(
        telegram::handle(&pool, CHAT, "/status", now, &limiter)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn alerts_use_the_saved_limits() {
    let (pool, user, device) = setup().await;
    let start = local(14, 8, 0);
    link(&pool, user, start).await;
    // Stricter limits: frost below 5 °C, too humid at 70 % for 2 hours.
    let strict = storage_monitor::limits::Limits {
        temp_min_c: 5.0,
        humid_rh: 70.0,
        humid_hours: 2,
        ..Default::default()
    };
    storage_monitor::limits::save(&pool, &strict).await.unwrap();

    // 4 °C and 72 % for 2 hours: both alerts with the new limits, none with the defaults.
    readings(&pool, device, start, start + 2 * 3600, 4.0, 72.0).await;
    let notes = alerts::check_devices(&pool, start + 2 * 3600)
        .await
        .unwrap();
    let t = texts(&notes);
    assert!(t.iter().any(|t| t.contains("Te koud in opslag-1")), "{t:?}");
    assert!(t.iter().any(|t| t.contains("al 2 uur 70 %")), "{t:?}");
    // /status uses them too.
    let status = alerts::status_text(&pool, start + 2 * 3600).await.unwrap();
    assert!(status.contains("Te koud"), "{status}");
}

#[tokio::test]
async fn no_connection_waits_for_two_missed_uploads() {
    let (pool, user, device) = setup().await;
    devices::set_interval(&pool, device, 3 * 3600)
        .await
        .unwrap();
    let t = local(14, 12, 0);
    link(&pool, user, t).await;
    readings(&pool, device, t - 3 * 3600, t, 10.0, 60.0).await;
    // Two hours of silence is normal for a device that uploads every 3 hours.
    let notes = alerts::check_devices(&pool, t + 2 * 3600).await.unwrap();
    assert!(notes.is_empty(), "{:?}", texts(&notes));
    // Two missed uploads (6 hours) plus 5 minutes: now it counts.
    let notes = alerts::check_devices(&pool, t + 6 * 3600 + 400)
        .await
        .unwrap();
    assert!(
        texts(&notes).iter().any(|x| x.contains("Geen verbinding")),
        "{:?}",
        texts(&notes)
    );
}

#[tokio::test]
async fn low_battery_goes_to_admins_without_flapping() {
    let (pool, user, device) = setup().await;
    let t = local(14, 12, 0);
    link(&pool, user, t).await;
    let battery = |v: f64| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE devices SET battery_v = ?, last_seen_at = ? WHERE id = ?")
                .bind(v)
                .bind(t)
                .bind(device)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    readings(&pool, device, t - 3600, t, 10.0, 60.0).await;
    battery(3.8).await;
    assert!(alerts::check_devices(&pool, t).await.unwrap().is_empty());

    battery(3.45).await;
    let notes = alerts::check_devices(&pool, t).await.unwrap();
    assert_eq!(texts(&notes).len(), 1, "{:?}", texts(&notes));
    assert!(notes[0].text.contains("bijna leeg"));
    assert!(notes[0].text.contains("3,45 V"));

    // Between the limits nothing changes.
    battery(3.6).await;
    assert!(alerts::check_devices(&pool, t).await.unwrap().is_empty());

    battery(4.1).await;
    let notes = alerts::check_devices(&pool, t).await.unwrap();
    assert!(texts(&notes).iter().any(|x| x.contains("weer opgeladen")));
}
