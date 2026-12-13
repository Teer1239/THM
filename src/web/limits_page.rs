//! The page "Grenswaarden": operators and admins choose when alerts are sent.

use super::{ClientIp, CsrfForm, Nav, Notice, Operator, render, server_error};
use crate::{
    AppState, auth,
    limits::{self, Limits},
};
use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

#[derive(Template)]
#[template(path = "limits.html")]
struct LimitsPage {
    nav: Option<Nav>,
    csrf: String,
    temp_min: String,
    temp_max: String,
    humid_rh: String,
    humid_hours: String,
    mould_days: String,
    no_data: String,
    d_temp_min: String,
    d_temp_max: String,
    d_humid_rh: String,
    d_humid_hours: i64,
    d_mould_days: i64,
    d_no_data: i64,
    is_default: bool,
    error: Option<&'static str>,
    ok: Option<&'static str>,
}

/// A number the Dutch way: decimal comma, no ",0" for whole numbers.
fn nl(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}").replace('.', ",")
    }
}

/// The form as typed, so a mistake does not wipe the other fields.
#[derive(Deserialize)]
pub struct LimitsForm {
    csrf: String,
    temp_min: String,
    temp_max: String,
    humid_rh: String,
    humid_hours: String,
    mould_days: String,
    no_data: String,
}

impl LimitsForm {
    fn from_limits(l: &Limits) -> Self {
        LimitsForm {
            csrf: String::new(),
            temp_min: nl(l.temp_min_c),
            temp_max: nl(l.temp_max_c),
            humid_rh: nl(l.humid_rh),
            humid_hours: l.humid_hours.to_string(),
            mould_days: l.mould_days.to_string(),
            no_data: l.no_data_minutes.to_string(),
        }
    }

    /// Accepts "2,5" as well as "2.5".
    fn parse(&self) -> Result<Limits, &'static str> {
        let dec = |s: &str| s.trim().replace(',', ".").parse::<f64>().ok();
        let int = |s: &str| s.trim().parse::<i64>().ok();
        let wrong = "Vul bij elk veld een getal in.";
        Ok(Limits {
            temp_min_c: dec(&self.temp_min).ok_or(wrong)?,
            temp_max_c: dec(&self.temp_max).ok_or(wrong)?,
            humid_rh: dec(&self.humid_rh).ok_or(wrong)?,
            humid_hours: int(&self.humid_hours).ok_or(wrong)?,
            mould_days: int(&self.mould_days).ok_or(wrong)?,
            no_data_minutes: int(&self.no_data).ok_or(wrong)?,
        })
    }
}

fn show(
    auth: &super::Auth,
    form: LimitsForm,
    is_default: bool,
    error: Option<&'static str>,
    ok: Option<&'static str>,
) -> Response {
    let d = Limits::default();
    render(&LimitsPage {
        nav: auth.nav("grenswaarden"),
        csrf: auth.session.csrf_token.clone(),
        temp_min: form.temp_min,
        temp_max: form.temp_max,
        humid_rh: form.humid_rh,
        humid_hours: form.humid_hours,
        mould_days: form.mould_days,
        no_data: form.no_data,
        d_temp_min: nl(d.temp_min_c),
        d_temp_max: nl(d.temp_max_c),
        d_humid_rh: nl(d.humid_rh),
        d_humid_hours: d.humid_hours,
        d_mould_days: d.mould_days,
        d_no_data: d.no_data_minutes,
        is_default,
        error,
        ok,
    })
}

pub async fn page(
    State(state): State<AppState>,
    Operator(auth): Operator,
    Query(notice): Query<Notice>,
) -> Response {
    let current = match limits::load(&state.db).await {
        Ok(l) => l,
        Err(err) => return server_error(err),
    };
    let ok = notice.ok.as_deref().and_then(|c| match c {
        "opgeslagen" => Some("De grenswaarden zijn opgeslagen. Ze gelden meteen."),
        "standaard" => Some("De standaardwaarden gelden weer."),
        _ => None,
    });
    show(
        &auth,
        LimitsForm::from_limits(&current),
        current == Limits::default(),
        None,
        ok,
    )
}

/// One line for the audit log, e.g. "2 tot 30 °C, 80 % 6 uur, schimmel 3 dagen, 60 min".
fn summary(l: &Limits) -> String {
    format!(
        "{} tot {} °C, vocht {} % {} uur, schimmel {} dagen, geen verbinding {} min",
        nl(l.temp_min_c),
        nl(l.temp_max_c),
        nl(l.humid_rh),
        l.humid_hours,
        l.mould_days,
        l.no_data_minutes
    )
}

pub async fn save(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Operator(auth): Operator,
    Form(form): Form<LimitsForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let new = match form.parse().and_then(|l| l.validate().map(|_| l)) {
        Ok(l) => l,
        Err(msg) => return show(&auth, form, false, Some(msg), None),
    };
    if let Err(err) = limits::save(&state.db, &new).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Grenswaarden gewijzigd",
        &summary(&new),
        ip.as_deref(),
    )
    .await;
    Redirect::to("/grenswaarden?ok=opgeslagen").into_response()
}

pub async fn reset(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Operator(auth): Operator,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    if let Err(err) = limits::save(&state.db, &Limits::default()).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Grenswaarden teruggezet",
        &summary(&Limits::default()),
        ip.as_deref(),
    )
    .await;
    Redirect::to("/grenswaarden?ok=standaard").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dutch_numbers() {
        assert_eq!(nl(2.0), "2");
        assert_eq!(nl(2.5), "2,5");
        assert_eq!(nl(-1.5), "-1,5");
        let form = LimitsForm {
            csrf: String::new(),
            temp_min: " 2,5 ".into(),
            temp_max: "30.5".into(),
            humid_rh: "80".into(),
            humid_hours: "6".into(),
            mould_days: "3".into(),
            no_data: "60".into(),
        };
        let l = form.parse().unwrap();
        assert_eq!((l.temp_min_c, l.temp_max_c), (2.5, 30.5));
        let bad = LimitsForm {
            humid_hours: "zes".into(),
            ..form
        };
        assert!(bad.parse().is_err());
    }
}
