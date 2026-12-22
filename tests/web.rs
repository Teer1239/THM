//! Tests for the website: login, sessions, password change and user management.

use axum::{Router, body::Body, http::Request};
use http_body_util::BodyExt;
use storage_monitor::{AppState, auth, db};
use tower::ServiceExt;

const ADMIN_PW: &str = "admin wachtwoord 123";

struct Resp {
    status: u16,
    location: String,
    set_cookie: String,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Resp {
    /// The session token from Set-Cookie, as "name=value" for the next request.
    fn cookie(&self) -> String {
        self.set_cookie
            .split(';')
            .next()
            .unwrap_or_default()
            .to_string()
    }
    /// The CSRF token from the first form on the page.
    fn csrf(&self) -> String {
        let start = self
            .body
            .find("name=\"csrf\" value=\"")
            .expect("page has a form")
            + 19;
        self.body[start..start + 64].to_string()
    }
}

async fn setup() -> (Router, sqlx::SqlitePool) {
    let pool = db::connect(":memory:", &"ab".repeat(32)).await.unwrap();
    auth::create_user(
        &pool,
        "beheerder",
        "Beheerder",
        auth::Role::Admin,
        ADMIN_PW,
        false,
    )
    .await
    .unwrap();
    (
        storage_monitor::app(AppState::new(pool.clone(), &"cd".repeat(32))),
        pool,
    )
}

async fn send(app: &Router, method: &str, path: &str, cookie: &str, form: &[(&str, &str)]) -> Resp {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "monitor.test");
    if !cookie.is_empty() {
        req = req.header("cookie", cookie);
    }
    let body = if method == "POST" {
        req = req.header("content-type", "application/x-www-form-urlencoded");
        form.iter()
            .map(|(k, v)| format!("{k}={}", urlencode(v)))
            .collect::<Vec<_>>()
            .join("&")
    } else {
        String::new()
    };
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let headers = resp.headers().clone();
    let get = |name: &str| {
        headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };
    Resp {
        status: resp.status().as_u16(),
        location: get("location"),
        set_cookie: get("set-cookie"),
        body: String::from_utf8(
            resp.into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap(),
        headers,
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn login(app: &Router, user: &str, pw: &str) -> Resp {
    send(
        app,
        "POST",
        "/inloggen",
        "",
        &[("username", user), ("password", pw)],
    )
    .await
}

async fn admin_cookie(app: &Router) -> String {
    let r = login(app, "beheerder", ADMIN_PW).await;
    assert_eq!(r.status, 303);
    r.cookie()
}

/// Admin creates a user; returns the temporary password shown once.
async fn create_user(app: &Router, admin: &str, username: &str, role: &str) -> String {
    let page = send(app, "GET", "/gebruikers", admin, &[]).await;
    let r = send(
        app,
        "POST",
        "/gebruikers",
        admin,
        &[
            ("csrf", &page.csrf()),
            ("username", username),
            ("display_name", "Test Persoon"),
            ("role", role),
        ],
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let start = r.body.find("class=\"secret\">").unwrap() + 15;
    r.body[start..start + 14].to_string()
}

#[tokio::test]
async fn pages_need_login() {
    let (app, _) = setup().await;
    for path in ["/", "/gebruikers", "/logboek", "/wachtwoord"] {
        let r = send(&app, "GET", path, "", &[]).await;
        assert_eq!(
            (r.status, r.location.as_str()),
            (303, "/inloggen"),
            "{path}"
        );
    }
    assert_eq!(send(&app, "GET", "/inloggen", "", &[]).await.status, 200);
}

#[tokio::test]
async fn login_sets_a_safe_cookie() {
    let (app, _) = setup().await;
    let r = login(&app, "beheerder", ADMIN_PW).await;
    assert_eq!((r.status, r.location.as_str()), (303, "/"));
    for part in [
        "__Host-thm=",
        "HttpOnly",
        "Secure",
        "SameSite=Strict",
        "Path=/",
    ] {
        assert!(
            r.set_cookie.contains(part),
            "cookie lacks {part}: {}",
            r.set_cookie
        );
    }
    let home = send(&app, "GET", "/", &r.cookie(), &[]).await;
    assert_eq!(home.status, 200);
    assert!(home.body.contains("nog geen sensor"));
}

#[tokio::test]
async fn wrong_password_and_lockout() {
    let (app, _) = setup().await;
    let r = login(&app, "beheerder", "fout wachtwoord").await;
    assert_eq!(r.status, 401);
    assert!(r.body.contains("klopt niet"));
    // Unknown user gives the same answer.
    assert_eq!(login(&app, "niemand", "fout wachtwoord").await.status, 401);

    for _ in 0..4 {
        login(&app, "beheerder", "fout wachtwoord").await;
    }
    // Now 5 failures: even the right password is refused for a while.
    let r = login(&app, "BEHEERDER", ADMIN_PW).await;
    assert_eq!(r.status, 429);
    assert!(r.body.contains("15 minuten"));
}

#[tokio::test]
async fn new_user_must_choose_password() {
    let (app, _) = setup().await;
    let admin = admin_cookie(&app).await;
    let temp = create_user(&app, &admin, "jan", "viewer").await;

    let r = login(&app, "jan", &temp).await;
    assert_eq!((r.status, r.location.as_str()), (303, "/wachtwoord"));
    let jan = r.cookie();
    // Every other page sends Jan back to the password page.
    let r = send(&app, "GET", "/", &jan, &[]).await;
    assert_eq!((r.status, r.location.as_str()), (303, "/wachtwoord"));

    let page = send(&app, "GET", "/wachtwoord", &jan, &[]).await;
    assert!(page.body.contains("Kies een nieuw wachtwoord"));
    let csrf = page.csrf();
    // Too short and mismatched passwords are refused.
    let r = send(
        &app,
        "POST",
        "/wachtwoord",
        &jan,
        &[
            ("csrf", &csrf),
            ("current", &temp),
            ("new", "kort"),
            ("repeat", "kort"),
        ],
    )
    .await;
    assert!(r.body.contains("minstens 12 tekens"));
    let r = send(
        &app,
        "POST",
        "/wachtwoord",
        &jan,
        &[
            ("csrf", &csrf),
            ("current", &temp),
            ("new", "een lange zin hier"),
            ("repeat", "een andere zin hier"),
        ],
    )
    .await;
    assert!(r.body.contains("niet gelijk"));

    let r = send(
        &app,
        "POST",
        "/wachtwoord",
        &jan,
        &[
            ("csrf", &csrf),
            ("current", &temp),
            ("new", "een lange zin hier"),
            ("repeat", "een lange zin hier"),
        ],
    )
    .await;
    assert_eq!((r.status, r.location.as_str()), (303, "/"));
    let jan = r.cookie();
    assert_eq!(send(&app, "GET", "/", &jan, &[]).await.status, 200);

    // The temporary password no longer works; the new one does.
    assert_eq!(login(&app, "jan", &temp).await.status, 401);
    assert_eq!(login(&app, "jan", "een lange zin hier").await.status, 303);
}

#[tokio::test]
async fn only_admins_manage_users() {
    let (app, pool) = setup().await;
    let admin = admin_cookie(&app).await;
    let temp = create_user(&app, &admin, "operator1", "operator").await;
    let user = auth::find_user(&pool, "operator1").await.unwrap().unwrap();
    auth::set_password(&pool, user.id, "operator wachtwoord", false)
        .await
        .unwrap();
    let _ = temp;
    let op = login(&app, "operator1", "operator wachtwoord")
        .await
        .cookie();

    assert_eq!(send(&app, "GET", "/gebruikers", &op, &[]).await.status, 403);
    assert_eq!(send(&app, "GET", "/logboek", &op, &[]).await.status, 403);
    let home = send(&app, "GET", "/", &op, &[]).await;
    assert!(
        !home.body.contains("/gebruikers"),
        "menu must not show admin links"
    );
}

#[tokio::test]
async fn forms_need_the_csrf_token() {
    let (app, _) = setup().await;
    let admin = admin_cookie(&app).await;
    let r = send(
        &app,
        "POST",
        "/gebruikers",
        &admin,
        &[("csrf", "fout"), ("username", "x123"), ("role", "viewer")],
    )
    .await;
    assert_eq!(r.status, 403);
    let r = send(&app, "POST", "/uitloggen", &admin, &[("csrf", "")]).await;
    assert_eq!(r.status, 403);
}

#[tokio::test]
async fn reset_and_disable_log_the_user_out() {
    let (app, pool) = setup().await;
    let admin = admin_cookie(&app).await;
    create_user(&app, &admin, "piet", "viewer").await;
    let piet = auth::find_user(&pool, "piet").await.unwrap().unwrap();
    auth::set_password(&pool, piet.id, "piet zijn wachtwoord", false)
        .await
        .unwrap();
    let piet_cookie = login(&app, "piet", "piet zijn wachtwoord").await.cookie();
    assert_eq!(send(&app, "GET", "/", &piet_cookie, &[]).await.status, 200);

    let csrf = send(&app, "GET", "/gebruikers", &admin, &[]).await.csrf();
    let r = send(
        &app,
        "POST",
        &format!("/gebruikers/{}/reset", piet.id),
        &admin,
        &[("csrf", &csrf)],
    )
    .await;
    assert!(r.body.contains("Nieuw tijdelijk wachtwoord"));
    let r = send(&app, "GET", "/", &piet_cookie, &[]).await;
    assert_eq!((r.status, r.location.as_str()), (303, "/inloggen"));

    let r = send(
        &app,
        "POST",
        &format!("/gebruikers/{}/uitschakelen", piet.id),
        &admin,
        &[("csrf", &csrf)],
    )
    .await;
    assert_eq!(r.location, "/gebruikers?ok=uit");
    auth::set_password(&pool, piet.id, "piet zijn wachtwoord", false)
        .await
        .unwrap();
    assert_eq!(
        login(&app, "piet", "piet zijn wachtwoord").await.status,
        401
    );
}

#[tokio::test]
async fn admin_cannot_lock_themselves_out() {
    let (app, pool) = setup().await;
    let admin = admin_cookie(&app).await;
    let me = auth::find_user(&pool, "beheerder").await.unwrap().unwrap();
    let csrf = send(&app, "GET", "/gebruikers", &admin, &[]).await.csrf();
    for action in ["uitschakelen", "verwijderen"] {
        let r = send(
            &app,
            "POST",
            &format!("/gebruikers/{}/{action}", me.id),
            &admin,
            &[("csrf", &csrf)],
        )
        .await;
        assert_eq!(r.location, "/gebruikers?e=zelf");
    }
    let r = send(
        &app,
        "POST",
        &format!("/gebruikers/{}/rol", me.id),
        &admin,
        &[("csrf", &csrf), ("role", "viewer")],
    )
    .await;
    assert_eq!(r.location, "/gebruikers?e=zelf");
    assert_eq!(auth::active_admin_count(&pool).await.unwrap(), 1);
}

#[tokio::test]
async fn logout_ends_the_session_and_is_logged() {
    let (app, _) = setup().await;
    let admin = admin_cookie(&app).await;
    let csrf = send(&app, "GET", "/", &admin, &[]).await.csrf();
    let r = send(&app, "POST", "/uitloggen", &admin, &[("csrf", &csrf)]).await;
    assert_eq!(r.location, "/inloggen");
    assert_eq!(
        send(&app, "GET", "/", &admin, &[]).await.location,
        "/inloggen"
    );

    let admin = admin_cookie(&app).await;
    let log = send(&app, "GET", "/logboek", &admin, &[]).await;
    assert!(log.body.contains("Ingelogd") && log.body.contains("Uitgelogd"));
}

#[tokio::test]
async fn security_headers_and_foreign_origin() {
    let (app, _) = setup().await;
    let r = send(&app, "GET", "/inloggen", "", &[]).await;
    for h in [
        "content-security-policy",
        "strict-transport-security",
        "x-frame-options",
        "x-content-type-options",
    ] {
        assert!(r.headers.contains_key(h), "missing {h}");
    }
    assert_eq!(r.headers["cache-control"], "no-store");

    let req = Request::post("/inloggen")
        .header("host", "monitor.test")
        .header("origin", "https://evil.example")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "username=beheerder&password={}",
            urlencode(ADMIN_PW)
        )))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status().as_u16(),
        403
    );
}

#[tokio::test]
async fn user_text_is_escaped() {
    let (app, _) = setup().await;
    let admin = admin_cookie(&app).await;
    let csrf = send(&app, "GET", "/gebruikers", &admin, &[]).await.csrf();
    send(
        &app,
        "POST",
        "/gebruikers",
        &admin,
        &[
            ("csrf", &csrf),
            ("username", "xss1"),
            ("display_name", "<script>alert(1)</script>"),
            ("role", "viewer"),
        ],
    )
    .await;
    let page = send(&app, "GET", "/gebruikers", &admin, &[]).await;
    assert!(!page.body.contains("<script>alert(1)</script>"));
    assert!(page.body.contains("&#60;script&#62;") || page.body.contains("&lt;script&gt;"));
}

#[tokio::test]
async fn admin_sees_devices_and_changes_interval() {
    let (app, pool) = setup().await;
    let _key = storage_monitor::devices::add(&pool, "opslag-1")
        .await
        .unwrap();
    let admin = admin_cookie(&app).await;

    let page = send(&app, "GET", "/apparaten", &admin, &[]).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("opslag-1"));
    assert!(page.body.contains("elke 15 min"));

    let id = storage_monitor::devices::find_by_name(&pool, "opslag-1")
        .await
        .unwrap()
        .unwrap()
        .id;
    let path = format!("/apparaten/{id}/interval");
    let csrf = page.csrf();

    // Out of range: friendly error, nothing changed.
    let r = send(
        &app,
        "POST",
        &path,
        &admin,
        &[("csrf", &csrf), ("minutes", "0")],
    )
    .await;
    assert_eq!(r.location, "/apparaten?e=interval");
    let r = send(
        &app,
        "POST",
        &path,
        &admin,
        &[("csrf", &csrf), ("minutes", "abc")],
    )
    .await;
    assert_eq!(r.location, "/apparaten?e=interval");

    let r = send(
        &app,
        "POST",
        &path,
        &admin,
        &[("csrf", &csrf), ("minutes", "30")],
    )
    .await;
    assert_eq!(r.location, "/apparaten?ok=interval");
    let d = storage_monitor::devices::find_by_name(&pool, "opslag-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(d.interval_s, 1800);

    // Without the CSRF token nothing happens.
    let r = send(
        &app,
        "POST",
        &path,
        &admin,
        &[("csrf", "x"), ("minutes", "5")],
    )
    .await;
    assert_eq!(r.status, 403);

    // The measure interval has its own form.
    let r = send(
        &app,
        "POST",
        &format!("/apparaten/{id}/meten"),
        &admin,
        &[("csrf", &csrf), ("minutes", "10")],
    )
    .await;
    assert_eq!(r.location, "/apparaten?ok=meten");
    let d = storage_monitor::devices::find_by_name(&pool, "opslag-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((d.measure_s, d.interval_s), (600, 1800));

    let log = send(&app, "GET", "/logboek", &admin, &[]).await;
    assert!(log.body.contains("Uploadinterval gewijzigd"));
    assert!(log.body.contains("Meetinterval gewijzigd"));
}

#[tokio::test]
async fn devices_page_is_admin_only() {
    let (app, _) = setup().await;
    let admin = admin_cookie(&app).await;
    let pw = create_user(&app, &admin, "kijker1", "viewer").await;
    let viewer = login(&app, "kijker1", &pw).await.cookie();
    // Viewer must first pick a new password; after that the page is still off-limits.
    let page = send(&app, "GET", "/wachtwoord", &viewer, &[]).await;
    let new_pw = "een nieuw wachtwoord 42";
    send(
        &app,
        "POST",
        "/wachtwoord",
        &viewer,
        &[
            ("csrf", &page.csrf()),
            ("current", &pw),
            ("new", new_pw),
            ("repeat", new_pw),
        ],
    )
    .await;
    let viewer = login(&app, "kijker1", new_pw).await.cookie();
    let r = send(&app, "GET", "/apparaten", &viewer, &[]).await;
    assert_eq!(r.status, 403);
    assert!(!r.body.contains("dBm"));
}

/// Adds a device with a few readings straight into the database.
async fn device_with_readings(pool: &sqlx::SqlitePool, rows: &[(i64, f64, f64)]) -> i64 {
    storage_monitor::devices::add(pool, "opslag-1")
        .await
        .unwrap();
    let id = storage_monitor::devices::find_by_name(pool, "opslag-1")
        .await
        .unwrap()
        .unwrap()
        .id;
    let now = storage_monitor::devices::now();
    for (ago, t, rh) in rows {
        sqlx::query(
            "INSERT INTO readings (device_id, measured_at, received_at, temp_c, rh) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(now - ago)
        .bind(now)
        .bind(t)
        .bind(rh)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE devices SET last_seen_at = ?, battery_v = 3.61, rssi_dbm = -97 WHERE id = ?",
    )
    .bind(now - 60)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn overview_shows_current_values_in_plain_dutch() {
    let (app, pool) = setup().await;
    device_with_readings(&pool, &[(3600, 9.0, 60.0), (120, 12.34, 77.0)]).await;
    let admin = admin_cookie(&app).await;
    let pw = create_user(&app, &admin, "kijker2", "viewer").await;
    let viewer = login(&app, "kijker2", &pw).await.cookie();
    let page = send(&app, "GET", "/wachtwoord", &viewer, &[]).await;
    let new_pw = "een nieuw wachtwoord 42";
    send(
        &app,
        "POST",
        "/wachtwoord",
        &viewer,
        &[
            ("csrf", &page.csrf()),
            ("current", &pw),
            ("new", new_pw),
            ("repeat", new_pw),
        ],
    )
    .await;
    let viewer = login(&app, "kijker2", new_pw).await.cookie();

    let home = send(&app, "GET", "/", &viewer, &[]).await;
    assert_eq!(home.status, 200);
    assert!(home.body.contains("12,3"), "{}", home.body);
    assert!(home.body.contains("77"));
    assert!(
        home.body.contains("Hoog"),
        "77 % at 12 °C is high mould risk"
    );
    assert!(home.body.contains("Vochtig: let op schimmel"));
    // No technical details for viewers.
    assert!(!home.body.contains("dBm"));
    assert!(!home.body.contains("3,61"));
}

#[tokio::test]
async fn history_chart_data_and_csv() {
    let (app, pool) = setup().await;
    let id = device_with_readings(
        &pool,
        &[(7200, 8.5, 70.0), (3600, 9.0, 72.0), (60, 9.5, 74.0)],
    )
    .await;
    let admin = admin_cookie(&app).await;

    let page = send(
        &app,
        "GET",
        &format!("/geschiedenis?apparaat={id}&bereik=24u"),
        &admin,
        &[],
    )
    .await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Laagste 8,5 °C"));
    assert!(page.body.contains("/static/history.js"));

    let data = send(
        &app,
        "GET",
        &format!("/geschiedenis/data?apparaat={id}&bereik=24u"),
        &admin,
        &[],
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&data.body).unwrap();
    assert_eq!(json["temp"].as_array().unwrap().len(), 3);
    assert_eq!(json["rh"][2], 74.0);
    assert!(json["dew"][0].as_f64().unwrap() < 8.5);
    assert_eq!(json["limits"]["rh_high"], 80.0);
    assert_eq!(json["outside"]["t"].as_array().unwrap().len(), 0);

    // With outside weather stored, it is sent along and the source is named.
    let now = storage_monitor::devices::now();
    storage_monitor::weather::store(
        &pool,
        &[storage_monitor::weather::OutsideReading {
            at: now - 1800,
            temp_c: 3.2,
            rh: 91.0,
        }],
    )
    .await
    .unwrap();
    let data = send(
        &app,
        "GET",
        &format!("/geschiedenis/data?apparaat={id}&bereik=24u"),
        &admin,
        &[],
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&data.body).unwrap();
    assert_eq!(json["outside"]["rh"][0], 91.0);
    let page = send(
        &app,
        "GET",
        &format!("/geschiedenis?apparaat={id}&bereik=24u"),
        &admin,
        &[],
    )
    .await;
    assert!(page.body.contains("Open-Meteo"));
    let home = send(&app, "GET", "/", &admin, &[]).await;
    assert!(home.body.contains("Buiten: 3,2 °C en 91 %"));

    let csv = send(
        &app,
        "GET",
        &format!("/geschiedenis/export.csv?apparaat={id}&bereik=24u"),
        &admin,
        &[],
    )
    .await;
    assert_eq!(csv.status, 200);
    assert!(
        csv.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(
        csv.headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains("metingen-opslag-1-24u.csv")
    );
    let lines: Vec<&str> = csv.body.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("Temperatuur (°C);Luchtvochtigheid (%)"));
    assert!(lines[1].contains(";8,5;70,0;"));
    assert!(lines[3].ends_with(";Verhoogd"));
}

/// Outside weather is fetched by the server itself, so it must stay visible
/// when the sensor is silent, or when there is no sensor at all.
#[tokio::test]
async fn outside_weather_is_shown_without_sensor_readings() {
    let (app, pool) = setup().await;
    let admin = admin_cookie(&app).await;

    // Nothing at all: a plain message, no chart.
    let page = send(&app, "GET", "/geschiedenis", &admin, &[]).await;
    assert!(page.body.contains("Er zijn nog geen metingen."));
    assert!(!page.body.contains("/static/history.js"));

    let now = storage_monitor::devices::now();
    storage_monitor::weather::store(
        &pool,
        &[storage_monitor::weather::OutsideReading {
            at: now - 1800,
            temp_c: 3.2,
            rh: 91.0,
        }],
    )
    .await
    .unwrap();

    // First without any device, then with one whose last reading is 10 days old.
    for with_device in [false, true] {
        if with_device {
            device_with_readings(&pool, &[(10 * 86_400, 9.0, 60.0)]).await;
        }
        for range in ["24u", "7d"] {
            let path = format!("/geschiedenis?bereik={range}");
            let page = send(&app, "GET", &path, &admin, &[]).await;
            assert_eq!(page.status, 200);
            assert!(page.body.contains("/static/history.js"), "{}", page.body);
            assert!(page.body.contains("Je ziet alleen het weer buiten"));
            assert!(page.body.contains("Open-Meteo"));
            assert!(!page.body.contains("Laagste"));

            let path = format!("/geschiedenis/data?bereik={range}");
            let data = send(&app, "GET", &path, &admin, &[]).await;
            let json: serde_json::Value = serde_json::from_str(&data.body).unwrap();
            assert_eq!(json["t"].as_array().unwrap().len(), 0);
            assert_eq!(json["outside"]["temp"][0], 3.2);
            assert!(json["from"].is_i64());
        }
        let home = send(&app, "GET", "/", &admin, &[]).await;
        assert!(home.body.contains("Buiten: 3,2 °C en 91 %"));
    }
}

/// A sensor that is registered but never sent anything: same rule.
#[tokio::test]
async fn overview_shows_outside_weather_before_the_first_reading() {
    let (app, pool) = setup().await;
    device_with_readings(&pool, &[]).await;
    storage_monitor::weather::store(
        &pool,
        &[storage_monitor::weather::OutsideReading {
            at: storage_monitor::devices::now() - 1800,
            temp_c: 3.2,
            rh: 91.0,
        }],
    )
    .await
    .unwrap();
    let admin = admin_cookie(&app).await;
    let home = send(&app, "GET", "/", &admin, &[]).await;
    assert!(home.body.contains("Nog geen metingen ontvangen"));
    assert!(home.body.contains("Buiten: 3,2 °C en 91 %"));
}

#[tokio::test]
async fn dashboard_needs_login() {
    let (app, _) = setup().await;
    for path in [
        "/geschiedenis",
        "/geschiedenis/data",
        "/geschiedenis/export.csv",
    ] {
        let r = send(&app, "GET", path, "", &[]).await;
        assert_eq!(r.status, 303, "{path}");
        assert_eq!(r.location, "/inloggen");
    }
}

#[tokio::test]
async fn telegram_page_links_and_sets_quiet_hours() {
    let (app, pool) = setup().await;
    let admin = admin_cookie(&app).await;
    let page = send(&app, "GET", "/telegram", &admin, &[]).await;
    assert!(page.body.contains("nog niet ingesteld"));

    storage_monitor::notify::set_state(&pool, "bot_username", "opslag_bot")
        .await
        .unwrap();
    let page = send(&app, "GET", "/telegram", &admin, &[]).await;
    let r = send(
        &app,
        "POST",
        "/telegram/code",
        &admin,
        &[("csrf", &page.csrf())],
    )
    .await;
    assert!(r.body.contains("https://t.me/opslag_bot?start="));

    // Link through the bot logic, then the page shows the settings.
    let start = r.body.find("?start=").unwrap() + 7;
    let code = &r.body[start..start + 8];
    let limiter =
        storage_monitor::rate_limit::RateLimiter::new(5, std::time::Duration::from_secs(900));
    let now = storage_monitor::devices::now();
    let reply = storage_monitor::telegram::handle(&pool, 77, code, now, &limiter)
        .await
        .unwrap()
        .unwrap();
    assert!(reply.starts_with("Gekoppeld"));
    let page = send(&app, "GET", "/telegram", &admin, &[]).await;
    assert!(page.body.contains("Je Telegram is gekoppeld"));

    let r = send(
        &app,
        "POST",
        "/telegram/stille-uren",
        &admin,
        &[("csrf", &page.csrf()), ("start", "23"), ("end", "6")],
    )
    .await;
    assert_eq!(r.location, "/telegram?ok=uren");
    let id = auth::find_user(&pool, "beheerder")
        .await
        .unwrap()
        .unwrap()
        .id;
    let link = storage_monitor::notify::link_for_user(&pool, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((link.quiet_start, link.quiet_end), (23, 6));

    let r = send(
        &app,
        "POST",
        "/telegram/ontkoppelen",
        &admin,
        &[("csrf", &page.csrf())],
    )
    .await;
    assert_eq!(r.location, "/telegram?ok=los");
    assert!(
        storage_monitor::notify::link_for_user(&pool, id)
            .await
            .unwrap()
            .is_none()
    );
}

/// Creates a user with `role`, lets them choose a password, returns their cookie.
async fn ready_user(app: &Router, admin: &str, username: &str, role: &str) -> String {
    let pw = create_user(app, admin, username, role).await;
    let cookie = login(app, username, &pw).await.cookie();
    let page = send(app, "GET", "/wachtwoord", &cookie, &[]).await;
    let new_pw = "een nieuw wachtwoord 42";
    send(
        app,
        "POST",
        "/wachtwoord",
        &cookie,
        &[
            ("csrf", &page.csrf()),
            ("current", &pw),
            ("new", new_pw),
            ("repeat", new_pw),
        ],
    )
    .await;
    login(app, username, new_pw).await.cookie()
}

#[tokio::test]
async fn operator_changes_limits_and_they_apply() {
    let (app, pool) = setup().await;
    // 25 °C and 70 %: fine with the default limits.
    device_with_readings(&pool, &[(120, 25.0, 70.0)]).await;
    let admin = admin_cookie(&app).await;
    let operator = ready_user(&app, &admin, "operator1", "operator").await;
    let viewer = ready_user(&app, &admin, "kijker3", "viewer").await;

    // Viewers do not see or reach the page.
    let home = send(&app, "GET", "/", &viewer, &[]).await;
    assert!(!home.body.contains("/grenswaarden"));
    assert!(home.body.contains("Alles in orde"), "{}", home.body);
    assert_eq!(
        send(&app, "GET", "/grenswaarden", &viewer, &[])
            .await
            .status,
        403
    );

    // Operators do, and see the defaults.
    let home = send(&app, "GET", "/", &operator, &[]).await;
    assert!(home.body.contains("/grenswaarden"));
    assert!(!home.body.contains("/gebruikers"), "still no admin pages");
    let page = send(&app, "GET", "/grenswaarden", &operator, &[]).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("value=\"80\""));
    let csrf = page.csrf();
    let form = |max: &'static str, rh: &'static str| {
        vec![
            ("csrf", csrf.clone()),
            ("temp_min", "2,5".to_string()),
            ("temp_max", max.to_string()),
            ("humid_rh", rh.to_string()),
            ("humid_hours", "4".to_string()),
            ("mould_days", "2".to_string()),
            ("no_data", "90".to_string()),
        ]
    };
    let as_refs = |f: &Vec<(&'static str, String)>| {
        f.iter().map(|(k, v)| (*k, v.clone())).collect::<Vec<_>>()
    };

    // A bad value is refused, with a clear message, and the typed values stay.
    let bad = as_refs(&form("24", "99"));
    let bad: Vec<(&str, &str)> = bad.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = send(&app, "POST", "/grenswaarden", &operator, &bad).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("tussen 60 en 95"), "{}", r.body);
    assert!(r.body.contains("value=\"2,5\""));

    // Good values are saved and used right away by the overview.
    let good = as_refs(&form("24", "65"));
    let good: Vec<(&str, &str)> = good.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = send(&app, "POST", "/grenswaarden", &operator, &good).await;
    assert_eq!(
        (r.status, r.location.as_str()),
        (303, "/grenswaarden?ok=opgeslagen")
    );
    let saved = storage_monitor::limits::load(&pool).await.unwrap();
    assert_eq!(saved.temp_min_c, 2.5);
    assert_eq!(saved.humid_hours, 4);
    let home = send(&app, "GET", "/", &viewer, &[]).await;
    assert!(
        home.body.contains("Te warm"),
        "25 °C is above the new 24 °C"
    );

    // Chart limit lines follow too.
    let data = send(&app, "GET", "/geschiedenis/data", &viewer, &[]).await;
    assert!(data.body.contains("\"temp_max\":24.0"), "{}", data.body);

    // The change is in the audit log for the admin.
    let log = send(&app, "GET", "/logboek", &admin, &[]).await;
    assert!(log.body.contains("Grenswaarden gewijzigd"));

    // Back to the defaults.
    let page = send(&app, "GET", "/grenswaarden", &operator, &[]).await;
    let r = send(
        &app,
        "POST",
        "/grenswaarden/standaard",
        &operator,
        &[("csrf", &page.csrf())],
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(
        storage_monitor::limits::load(&pool).await.unwrap(),
        storage_monitor::limits::Limits::default()
    );
    let home = send(&app, "GET", "/", &viewer, &[]).await;
    assert!(home.body.contains("Alles in orde"));
}
