//! Tests for the upload API. Each test gets its own fresh in-memory database.
//! Run them with: cargo test

use axum::{Router, body::Body, http::Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use storage_monitor::{AppState, api, db, devices};
use tower::ServiceExt; // gives `.oneshot()`: send one request to the app without a real network

async fn setup() -> (Router, SqlitePool, String) {
    let pool = db::connect(":memory:", &"ab".repeat(32)).await.unwrap();
    let key = devices::add(&pool, "test-sensor").await.unwrap();
    (
        api::router(AppState::new(pool.clone(), &"cd".repeat(32))),
        pool,
        key,
    )
}

async fn post(app: &Router, key: Option<&str>, body: Value) -> (u16, Value) {
    let mut req = Request::post("/api/v1/readings").header("content-type", "application/json");
    if let Some(k) = key {
        req = req.header("authorization", format!("Bearer {k}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn now_iso(offset_secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(offset_secs)).to_rfc3339()
}

async fn count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM readings")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn stores_a_batch() {
    let (app, pool, key) = setup().await;
    let body = json!({
        "seq": 1,
        "readings": [
            { "t": now_iso(-900), "temp_c": 6.4, "rh": 71.2 },
            { "t": now_iso(0), "temp_c": 6.3, "rh": 71.8 }
        ],
        "battery_v": 3.61,
        "rssi_dbm": -97
    });
    let (status, resp) = post(&app, Some(&key), body).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["stored"], 2);
    assert_eq!(count(&pool).await, 2);

    let d = &devices::list(&pool).await.unwrap()[0];
    assert_eq!(d.last_seq, Some(1));
    assert_eq!(d.battery_v, Some(3.61));
    assert_eq!(d.rssi_dbm, Some(-97));
}

#[tokio::test]
async fn single_reading_without_time_uses_server_time() {
    let (app, pool, key) = setup().await;
    let (status, _) = post(
        &app,
        Some(&key),
        json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 60.0}]}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(count(&pool).await, 1);
}

#[tokio::test]
async fn rejects_missing_or_wrong_key() {
    let (app, _, _) = setup().await;
    let body = json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 60.0}]});
    assert_eq!(post(&app, None, body.clone()).await.0, 401);
    assert_eq!(post(&app, Some("not-a-real-key"), body).await.0, 401);
}

#[tokio::test]
async fn rejects_revoked_and_accepts_rotated_key() {
    let (app, pool, old_key) = setup().await;
    devices::revoke(&pool, "test-sensor").await.unwrap();
    let body = json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 60.0}]});
    assert_eq!(post(&app, Some(&old_key), body.clone()).await.0, 401);

    let new_key = devices::rotate(&pool, "test-sensor").await.unwrap();
    assert_eq!(post(&app, Some(&old_key), body.clone()).await.0, 401);
    assert_eq!(post(&app, Some(&new_key), body).await.0, 200);
}

#[tokio::test]
async fn rejects_replayed_seq() {
    let (app, pool, key) = setup().await;
    let body = |seq: i64| json!({"seq": seq, "readings": [{"temp_c": 5.0, "rh": 60.0}]});
    assert_eq!(post(&app, Some(&key), body(5)).await.0, 200);
    assert_eq!(post(&app, Some(&key), body(5)).await.0, 409);
    assert_eq!(post(&app, Some(&key), body(4)).await.0, 409);
    assert_eq!(count(&pool).await, 1);
}

#[tokio::test]
async fn rejects_bad_values() {
    let (app, pool, key) = setup().await;
    let cases = [
        json!({"seq": 1, "readings": []}),
        json!({"seq": 1, "readings": [{"temp_c": 200.0, "rh": 50.0}]}),
        json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 101.0}]}),
        json!({"seq": 1, "readings": [{"t": now_iso(3600), "temp_c": 5.0, "rh": 50.0}]}),
        json!({"seq": 1, "readings": [{"t": now_iso(-40 * 86400), "temp_c": 5.0, "rh": 50.0}]}),
        json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 50.0}, {"temp_c": 5.1, "rh": 50.0}]}),
        json!({"seq": 1, "readings": [{"temp_c": 5.0, "rh": 50.0}], "extra": true}),
        json!("not an object"),
    ];
    for body in cases {
        let (status, resp) = post(&app, Some(&key), body.clone()).await;
        assert_eq!(status, 400, "expected 400 for {body}, got {status} {resp}");
    }
    assert_eq!(count(&pool).await, 0);
}

#[tokio::test]
async fn duplicate_timestamps_are_skipped_not_errors() {
    let (app, pool, key) = setup().await;
    let t = now_iso(-60);
    let body = |seq: i64| json!({"seq": seq, "readings": [{"t": t, "temp_c": 5.0, "rh": 60.0}]});
    assert_eq!(post(&app, Some(&key), body(1)).await.0, 200);
    let (status, resp) = post(&app, Some(&key), body(2)).await;
    assert_eq!(status, 200);
    assert_eq!(resp["stored"], 0);
    assert_eq!(resp["duplicates"], 1);
    assert_eq!(count(&pool).await, 1);
}

#[tokio::test]
async fn answer_carries_settings_and_battery_history_is_kept() {
    let (app, pool, key) = setup().await;
    let body = json!({
        "seq": 1,
        "readings": [{ "t": now_iso(0), "temp_c": 6.4, "rh": 71.2 }],
        "battery_v": 3.61,
        "rssi_dbm": -97
    });
    let (status, resp) = post(&app, Some(&key), body).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["settings"]["interval_s"], 900);

    // An upload without battery or signal adds no history row.
    let body = json!({ "seq": 2, "readings": [{ "temp_c": 6.0, "rh": 70.0 }] });
    assert_eq!(post(&app, Some(&key), body).await.0, 200);

    let d = devices::find_by_name(&pool, "test-sensor")
        .await
        .unwrap()
        .unwrap();
    let reports = devices::recent_reports(&pool, d.id, 10).await.unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].battery_v, Some(3.61));
    assert_eq!(reports[0].rssi_dbm, Some(-97));

    // A new interval reaches the device with its next upload.
    devices::set_interval(&pool, d.id, 1800).await.unwrap();
    let body = json!({ "seq": 3, "readings": [{ "temp_c": 6.0, "rh": 70.0 }] });
    let (_, resp) = post(&app, Some(&key), body).await;
    assert_eq!(resp["settings"]["interval_s"], 1800);
}

#[tokio::test]
async fn interval_must_be_sensible() {
    let (_, pool, _) = setup().await;
    let d = devices::find_by_name(&pool, "test-sensor")
        .await
        .unwrap()
        .unwrap();
    assert!(devices::set_interval(&pool, d.id, 59).await.is_err());
    assert!(
        devices::set_interval(&pool, d.id, 24 * 3600 + 1)
            .await
            .is_err()
    );
    assert!(devices::set_interval(&pool, d.id, 60).await.is_ok());
}

#[tokio::test]
async fn answer_has_measure_interval_and_server_time() {
    let (app, pool, key) = setup().await;
    let d = devices::find_by_name(&pool, "test-sensor")
        .await
        .unwrap()
        .unwrap();
    devices::set_measure(&pool, d.id, 600).await.unwrap();
    let body = json!({ "seq": 1, "readings": [{ "temp_c": 6.0, "rh": 70.0 }] });
    let (status, resp) = post(&app, Some(&key), body).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["settings"]["measure_s"], 600);
    assert_eq!(resp["settings"]["interval_s"], 900);
    let server_time = resp["server_time"].as_str().unwrap();
    let t = chrono::DateTime::parse_from_rfc3339(server_time).unwrap();
    assert!((chrono::Utc::now().timestamp() - t.timestamp()).abs() < 5);
    assert!(server_time.ends_with('Z'), "{server_time}");

    assert!(devices::set_measure(&pool, d.id, 59).await.is_err());
    assert!(
        devices::set_measure(&pool, d.id, 24 * 3600 + 1)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn firmware_version_is_kept() {
    let (app, pool, key) = setup().await;
    let body = |seq: i64, fw: Value| json!({ "seq": seq, "readings": [{ "temp_c": 6.0, "rh": 70.0 }], "fw": fw });
    assert_eq!(post(&app, Some(&key), body(1, json!("1.0.0"))).await.0, 200);
    // Leaving it out keeps the last known version.
    let no_fw = json!({ "seq": 2, "readings": [{ "temp_c": 6.0, "rh": 70.0 }] });
    assert_eq!(post(&app, Some(&key), no_fw).await.0, 200);
    let d = devices::find_by_name(&pool, "test-sensor")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(d.fw.as_deref(), Some("1.0.0"));

    for bad in [
        json!(""),
        json!("1.0 beta"),
        json!("x".repeat(33)),
        json!("<b>"),
    ] {
        let (status, _) = post(&app, Some(&key), body(3, bad.clone())).await;
        // "<b>" is printable ASCII and allowed; the page escapes it.
        if bad == json!("<b>") {
            assert_eq!(status, 200);
        } else {
            assert_eq!(status, 400, "{bad}");
        }
    }
}
