//! The pages everyone sees: "Overzicht" (current values) and "Geschiedenis"
//! (history chart and CSV download).
//!
//! These pages are for non-technical people, so they show plain Dutch words
//! and no technical details (no battery voltage, signal or error codes).

use super::{Auth, Nav, local_time, render, server_error};
use crate::{
    AppState,
    climate::{self, MouldRisk},
    devices::{self, Device},
    limits::{self, Limits},
    readings::{self, Reading},
    weather,
};
use askama::Template;
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

// ------------------------------------------------------------ helpers ---

/// "18,4": one decimal with a Dutch decimal comma.
pub fn nl1(v: f64) -> String {
    format!("{v:.1}").replace('.', ",")
}

/// "5 minuten geleden", in plain Dutch.
pub fn ago(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => "zojuist".into(),
        60..120 => "1 minuut geleden".into(),
        120..3600 => format!("{} minuten geleden", secs / 60),
        3600..7200 => "1 uur geleden".into(),
        7200..86_400 => format!("{} uur geleden", secs / 3600),
        86_400..172_800 => "1 dag geleden".into(),
        _ => format!("{} dagen geleden", secs / 86_400),
    }
}

/// Which device a page is about: the one in `?apparaat=<id>`, or else the
/// first active one. Also returns all active devices, for the picker.
async fn pick_device(
    state: &AppState,
    wanted: Option<i64>,
) -> anyhow::Result<(Option<Device>, Vec<(i64, String)>)> {
    let active: Vec<Device> = devices::list(&state.db)
        .await?
        .into_iter()
        .filter(|d| d.revoked_at.is_none())
        .collect();
    let choices = active.iter().map(|d| (d.id, d.name.clone())).collect();
    let chosen = wanted
        .and_then(|id| active.iter().position(|d| d.id == id))
        .unwrap_or(0);
    Ok((active.into_iter().nth(chosen), choices))
}

/// The traffic light on the Overzicht page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Goed,
    LetOp,
    Alarm,
}

impl Light {
    /// CSS class for the colour.
    pub fn class(self) -> &'static str {
        match self {
            Light::Goed => "goed",
            Light::LetOp => "letop",
            Light::Alarm => "alarm",
        }
    }
}

/// Works out the status from the newest reading and the last contact.
/// Uses the same limits as the Telegram alerts.
pub fn status(
    latest: Option<&Reading>,
    last_seen: Option<i64>,
    interval_s: i64,
    lim: &Limits,
    now: i64,
) -> (Light, &'static str) {
    let silent_for = last_seen.map(|t| now - t);
    let (Some(r), Some(silent)) = (latest, silent_for) else {
        return (Light::Alarm, "Nog geen metingen ontvangen");
    };
    if silent > lim.no_data_secs(interval_s) {
        return (Light::Alarm, "Geen verbinding met de sensor");
    }
    if r.temp_c < lim.temp_min_c {
        return (Light::Alarm, "Te koud: kans op vorst");
    }
    if r.temp_c > lim.temp_max_c {
        return (Light::Alarm, "Te warm");
    }
    if r.rh >= lim.humid_rh {
        return (Light::Alarm, "Te vochtig");
    }
    if MouldRisk::from_reading(r.temp_c, r.rh) == MouldRisk::Hoog {
        return (Light::LetOp, "Vochtig: let op schimmel");
    }
    (Light::Goed, "Alles in orde")
}

#[derive(Deserialize)]
pub struct DeviceQuery {
    apparaat: Option<i64>,
    bereik: Option<String>,
}

// ------------------------------------------------------------ overzicht ---

struct Current {
    temp: String,
    rh: String,
    measured: String,
    measured_ago: String,
    mould_label: &'static str,
    mould_class: &'static str,
    mould_advice: &'static str,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    nav: Option<Nav>,
    device_id: i64,
    device_name: String,
    choices: Vec<(i64, String)>,
    has_device: bool,
    light: &'static str,
    status_text: &'static str,
    current: Option<Current>,
    /// "4,2 °C en 91 %" outside, if the weather feature is on.
    outside: Option<String>,
    is_admin: bool,
}

pub async fn home(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<DeviceQuery>,
) -> Response {
    let (device, choices) = match pick_device(&state, q.apparaat).await {
        Ok(found) => found,
        Err(err) => return server_error(err),
    };
    let nav = auth.nav("overzicht");
    let is_admin = auth.user.is_admin();
    let now = devices::now();
    // Does not depend on the sensor: shown even when no sensor is connected.
    // Only show outside weather that is less than 3 hours old.
    let outside = match weather::latest(&state.db).await {
        Ok(Some(o)) if now - o.at < 3 * 3600 => {
            Some(format!("{} °C en {:.0} %", nl1(o.temp_c), o.rh))
        }
        Ok(_) => None,
        Err(err) => return server_error(err),
    };
    let Some(device) = device else {
        return render(&HomePage {
            nav,
            device_id: 0,
            device_name: String::new(),
            choices,
            has_device: false,
            light: "",
            status_text: "",
            current: None,
            outside,
            is_admin,
        });
    };
    let latest = match readings::latest(&state.db, device.id).await {
        Ok(r) => r,
        Err(err) => return server_error(err),
    };
    let lim = match limits::load(&state.db).await {
        Ok(l) => l,
        Err(err) => return server_error(err),
    };
    let (light, status_text) = status(
        latest.as_ref(),
        device.last_seen_at,
        device.interval_s,
        &lim,
        now,
    );
    let current = latest.map(|r| {
        let risk = MouldRisk::from_reading(r.temp_c, r.rh);
        Current {
            temp: nl1(r.temp_c),
            rh: format!("{:.0}", r.rh),
            measured: local_time(r.measured_at),
            measured_ago: ago(now - r.measured_at),
            mould_label: risk.label(),
            mould_class: match risk {
                MouldRisk::Laag => "goed",
                MouldRisk::Verhoogd => "letop",
                MouldRisk::Hoog => "alarm",
            },
            mould_advice: risk.advice(),
        }
    });
    render(&HomePage {
        nav,
        outside,
        device_id: device.id,
        device_name: device.name,
        choices,
        has_device: true,
        light: light.class(),
        status_text,
        current,
        is_admin,
    })
}

// --------------------------------------------------------- geschiedenis ---

/// The quick buttons on the history page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Day,
    Week,
    Month,
    Year,
}

impl Range {
    pub const ALL: [Range; 4] = [Range::Day, Range::Week, Range::Month, Range::Year];

    /// Reads `?bereik=`; anything unknown means a week.
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("24u") => Range::Day,
            Some("30d") => Range::Month,
            Some("1j") => Range::Year,
            _ => Range::Week,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Range::Day => "24u",
            Range::Week => "7d",
            Range::Month => "30d",
            Range::Year => "1j",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Range::Day => "24 uur",
            Range::Week => "7 dagen",
            Range::Month => "30 dagen",
            Range::Year => "1 jaar",
        }
    }
    pub fn secs(self) -> i64 {
        match self {
            Range::Day => 86_400,
            Range::Week => 7 * 86_400,
            Range::Month => 30 * 86_400,
            Range::Year => 365 * 86_400,
        }
    }
}

struct Stat {
    min: String,
    max: String,
    avg: String,
}

#[derive(Template)]
#[template(path = "history.html")]
struct HistoryPage {
    nav: Option<Nav>,
    device_id: i64,
    device_name: String,
    choices: Vec<(i64, String)>,
    has_device: bool,
    range: &'static str,
    ranges: Vec<(&'static str, &'static str)>,
    /// Summary of the sensor readings; `None` when there are none. The chart is
    /// still shown then if there is outside weather.
    stats: Option<(Stat, Stat)>,
    /// Whether outside weather exists for this period (for the source note).
    has_outside: bool,
}

pub async fn history(
    State(state): State<AppState>,
    auth: Auth,
    Query(q): Query<DeviceQuery>,
) -> Response {
    let range = Range::parse(q.bereik.as_deref());
    let (device, choices) = match pick_device(&state, q.apparaat).await {
        Ok(found) => found,
        Err(err) => return server_error(err),
    };
    let ranges = Range::ALL.iter().map(|r| (r.code(), r.label())).collect();
    let nav = auth.nav("geschiedenis");
    let now = devices::now();
    // Does not depend on the sensor: the chart shows it even without readings.
    let has_outside = match weather::between(&state.db, now - range.secs(), now).await {
        Ok(o) => !o.is_empty(),
        Err(err) => return server_error(err),
    };
    let Some(device) = device else {
        return render(&HistoryPage {
            nav,
            device_id: 0,
            device_name: String::new(),
            choices,
            has_device: false,
            range: range.code(),
            ranges,
            stats: None,
            has_outside,
        });
    };
    let rows = match readings::raw(&state.db, device.id, now - range.secs(), now).await {
        Ok(r) => r,
        Err(err) => return server_error(err),
    };
    let stats = readings::summary(&rows).map(|(t, h)| {
        (
            Stat {
                min: nl1(t.min),
                max: nl1(t.max),
                avg: nl1(t.avg),
            },
            Stat {
                min: format!("{:.0}", h.min),
                max: format!("{:.0}", h.max),
                avg: format!("{:.0}", h.avg),
            },
        )
    });
    render(&HistoryPage {
        nav,
        device_id: device.id,
        device_name: device.name,
        choices,
        has_device: true,
        range: range.code(),
        ranges,
        stats,
        has_outside,
    })
}

/// `GET /geschiedenis/data`: the chart's numbers as JSON, loaded by
/// `static/history.js`. Times are in milliseconds, as JavaScript expects.
pub async fn history_data(
    State(state): State<AppState>,
    _auth: Auth,
    Query(q): Query<DeviceQuery>,
) -> Response {
    let range = Range::parse(q.bereik.as_deref());
    let device = match pick_device(&state, q.apparaat).await {
        Ok((device, _)) => device,
        Err(err) => return server_error(err),
    };
    let now = devices::now();
    // Without a sensor there is still outside weather to draw.
    let rows = match device {
        Some(d) => match readings::for_chart(&state.db, d.id, now - range.secs(), now).await {
            Ok(r) => r,
            Err(err) => return server_error(err),
        },
        None => Vec::new(),
    };
    let outside = match weather::between(&state.db, now - range.secs(), now).await {
        Ok(o) => o,
        Err(err) => return server_error(err),
    };
    let lim = match limits::load(&state.db).await {
        Ok(l) => l,
        Err(err) => return server_error(err),
    };
    // Round to one decimal: the sensor is not more precise, and it keeps the
    // download small on a phone.
    let round = |v: f64| (v * 10.0).round() / 10.0;
    Json(json!({
        "t": rows.iter().map(|r| r.measured_at * 1000).collect::<Vec<_>>(),
        "temp": rows.iter().map(|r| round(r.temp_c)).collect::<Vec<_>>(),
        "rh": rows.iter().map(|r| round(r.rh)).collect::<Vec<_>>(),
        "dew": rows.iter().map(|r| climate::dew_point(r.temp_c, r.rh).map(round)).collect::<Vec<_>>(),
        "outside": {
            "t": outside.iter().map(|o| o.at * 1000).collect::<Vec<_>>(),
            "temp": outside.iter().map(|o| round(o.temp_c)).collect::<Vec<_>>(),
            "rh": outside.iter().map(|o| round(o.rh)).collect::<Vec<_>>(),
        },
        "from": (now - range.secs()) * 1000,
        "to": now * 1000,
        "limits": {
            "temp_min": lim.temp_min_c,
            "temp_max": lim.temp_max_c,
            "rh_high": lim.humid_rh,
        },
    }))
    .into_response()
}

/// `GET /geschiedenis/export.csv`: every reading of the chosen period.
///
/// Uses a semicolon between columns and a decimal comma, which is what Dutch
/// Excel expects, so the file opens directly with the right columns.
pub async fn history_csv(
    State(state): State<AppState>,
    _auth: Auth,
    Query(q): Query<DeviceQuery>,
) -> Response {
    let range = Range::parse(q.bereik.as_deref());
    let device = match pick_device(&state, q.apparaat).await {
        Ok((Some(d), _)) => d,
        Ok((None, _)) => return super::not_found().await,
        Err(err) => return server_error(err),
    };
    let now = devices::now();
    let rows = match readings::raw(&state.db, device.id, now - range.secs(), now).await {
        Ok(r) => r,
        Err(err) => return server_error(err),
    };
    // The BOM at the start tells Excel the file is UTF-8, so "°C" shows correctly.
    let mut csv = String::from(
        "\u{feff}Datum en tijd;Temperatuur (°C);Luchtvochtigheid (%);Dauwpunt (°C);Schimmelrisico\r\n",
    );
    for r in &rows {
        let dew = climate::dew_point(r.temp_c, r.rh)
            .map(nl1)
            .unwrap_or_default();
        csv.push_str(&format!(
            "{};{};{};{};{}\r\n",
            local_time(r.measured_at),
            nl1(r.temp_c),
            nl1(r.rh),
            dew,
            MouldRisk::from_reading(r.temp_c, r.rh).label(),
        ));
    }
    // Only letters, digits and dashes in the file name.
    let safe: String = device
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let disposition = format!(
        "attachment; filename=\"metingen-{safe}-{}.csv\"",
        range.code()
    );
    let mut resp = csv.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(temp_c: f64, rh: f64) -> Reading {
        Reading {
            measured_at: 0,
            temp_c,
            rh,
        }
    }

    #[test]
    fn traffic_light() {
        let now = 10_000;
        assert_eq!(
            status(None, None, 900, &Limits::default(), now).0,
            Light::Alarm
        );
        assert_eq!(
            status(
                Some(&r(10.0, 60.0)),
                Some(now - 60),
                900,
                &Limits::default(),
                now
            )
            .0,
            Light::Goed
        );
        // Silent for more than an hour.
        assert_eq!(
            status(
                Some(&r(10.0, 60.0)),
                Some(now - 3700),
                900,
                &Limits::default(),
                now
            )
            .0,
            Light::Alarm
        );
        // A device that uploads every 3 hours is not "silent" after 1 hour.
        assert_eq!(
            status(
                Some(&r(10.0, 60.0)),
                Some(now - 3700),
                3 * 3600,
                &Limits::default(),
                now
            )
            .0,
            Light::Goed
        );
        assert_eq!(
            status(Some(&r(1.0, 60.0)), Some(now), 900, &Limits::default(), now).0,
            Light::Alarm
        );
        assert_eq!(
            status(
                Some(&r(31.0, 60.0)),
                Some(now),
                900,
                &Limits::default(),
                now
            )
            .0,
            Light::Alarm
        );
        assert_eq!(
            status(
                Some(&r(10.0, 82.0)),
                Some(now),
                900,
                &Limits::default(),
                now
            )
            .0,
            Light::Alarm
        );
        assert_eq!(
            status(
                Some(&r(10.0, 77.0)),
                Some(now),
                900,
                &Limits::default(),
                now
            )
            .0,
            Light::LetOp
        );
    }

    #[test]
    fn dutch_formatting() {
        assert_eq!(nl1(18.44), "18,4");
        assert_eq!(ago(30), "zojuist");
        assert_eq!(ago(300), "5 minuten geleden");
        assert_eq!(ago(7300), "2 uur geleden");
        assert_eq!(Range::parse(Some("1j")), Range::Year);
        assert_eq!(Range::parse(Some("onzin")), Range::Week);
    }
}
