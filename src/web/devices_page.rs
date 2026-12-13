//! The admin page "Apparaten": every sensor with its last contact, battery,
//! signal strength, firmware version and its measure and upload intervals. Only admins see this page, because it
//! shows technical details that viewers and operators do not need.

use super::{Admin, ClientIp, Nav, Notice, local_time, render, server_error};
use crate::{AppState, auth, devices};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

/// How many battery/signal reports to show per device.
const HISTORY_ROWS: i64 = 12;

struct ReportRow {
    at: String,
    battery: String,
    signal: String,
}

struct DeviceRow {
    id: i64,
    name: String,
    active: bool,
    last_seen: String,
    battery: String,
    signal: String,
    interval_min: i64,
    measure_min: i64,
    fw: String,
    history: Vec<ReportRow>,
}

#[derive(Template)]
#[template(path = "devices.html")]
struct DevicesPage {
    nav: Option<Nav>,
    csrf: String,
    devices: Vec<DeviceRow>,
    min_minutes: i64,
    max_minutes: i64,
    error: Option<&'static str>,
    ok: Option<&'static str>,
}

/// "3,61 V": Dutch decimal comma.
fn volts(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.2} V").replace('.', ","))
        .unwrap_or_else(|| "–".into())
}

/// "-97 dBm (Matig)".
fn signal(r: Option<i64>) -> String {
    r.map(|r| format!("{r} dBm ({})", devices::signal_label(r)))
        .unwrap_or_else(|| "–".into())
}

pub async fn devices_page(
    State(state): State<AppState>,
    Admin(auth): Admin,
    Query(notice): Query<Notice>,
) -> Response {
    let list = match devices::list(&state.db).await {
        Ok(l) => l,
        Err(err) => return server_error(err),
    };
    let mut rows = Vec::with_capacity(list.len());
    for d in list {
        let history = match devices::recent_reports(&state.db, d.id, HISTORY_ROWS).await {
            Ok(h) => h,
            Err(err) => return server_error(err),
        };
        rows.push(DeviceRow {
            id: d.id,
            name: d.name,
            active: d.revoked_at.is_none(),
            last_seen: d
                .last_seen_at
                .map(local_time)
                .unwrap_or_else(|| "Nog nooit".into()),
            battery: volts(d.battery_v),
            signal: signal(d.rssi_dbm),
            interval_min: d.interval_s / 60,
            measure_min: d.measure_s / 60,
            fw: d.fw.unwrap_or_else(|| "–".into()),
            history: history
                .into_iter()
                .map(|r| ReportRow {
                    at: local_time(r.at),
                    battery: volts(r.battery_v),
                    signal: signal(r.rssi_dbm),
                })
                .collect(),
        });
    }
    render(&DevicesPage {
        csrf: auth.session.csrf_token.clone(),
        devices: rows,
        min_minutes: devices::MIN_INTERVAL_S / 60,
        max_minutes: devices::MAX_INTERVAL_S / 60,
        error: notice.e.as_deref().and_then(|c| match c {
            "interval" => Some("Kies een interval tussen 1 en 1440 minuten."),
            "onbekend" => Some("Dat apparaat bestaat niet (meer)."),
            _ => None,
        }),
        ok: notice.ok.as_deref().and_then(|c| match c {
            "interval" => Some(
                "Het uploadinterval is opgeslagen. Het apparaat neemt het over bij de volgende upload.",
            ),
            "meten" => Some(
                "Het meetinterval is opgeslagen. Het apparaat neemt het over bij de volgende upload.",
            ),
            _ => None,
        }),
        nav: auth.nav("apparaten"),
    })
}

#[derive(Deserialize)]
pub struct IntervalForm {
    csrf: String,
    /// Kept as text so a wrong value gives a friendly message instead of an error page.
    minutes: String,
}

pub async fn set_interval(
    state: State<AppState>,
    ip: ClientIp,
    admin: Admin,
    id: Path<i64>,
    form: Form<IntervalForm>,
) -> Response {
    save_interval(state, ip, admin, id, form, Which::Upload).await
}

pub async fn set_measure(
    state: State<AppState>,
    ip: ClientIp,
    admin: Admin,
    id: Path<i64>,
    form: Form<IntervalForm>,
) -> Response {
    save_interval(state, ip, admin, id, form, Which::Measure).await
}

/// Which of the two device intervals a form changes.
#[derive(Clone, Copy)]
enum Which {
    Upload,
    Measure,
}

async fn save_interval(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<IntervalForm>,
    which: Which,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let Ok(minutes) = form.minutes.trim().parse::<i64>() else {
        return Redirect::to("/apparaten?e=interval").into_response();
    };
    let seconds = minutes.saturating_mul(60);
    if !(devices::MIN_INTERVAL_S..=devices::MAX_INTERVAL_S).contains(&seconds) {
        return Redirect::to("/apparaten?e=interval").into_response();
    }
    let device = match devices::list(&state.db).await {
        Ok(list) => list.into_iter().find(|d| d.id == id),
        Err(err) => return server_error(err),
    };
    let Some(device) = device else {
        return Redirect::to("/apparaten?e=onbekend").into_response();
    };
    let (saved, what, old, ok) = match which {
        Which::Upload => (
            devices::set_interval(&state.db, id, seconds).await,
            "Uploadinterval gewijzigd",
            device.interval_s,
            "interval",
        ),
        Which::Measure => (
            devices::set_measure(&state.db, id, seconds).await,
            "Meetinterval gewijzigd",
            device.measure_s,
            "meten",
        ),
    };
    if let Err(err) = saved {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        what,
        &format!("{}: {} → {minutes} min", device.name, old / 60),
        ip.as_deref(),
    )
    .await;
    Redirect::to(&format!("/apparaten?ok={ok}")).into_response()
}
