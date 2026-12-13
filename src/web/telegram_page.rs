//! The "Telegram" page: every user can link their own Telegram account to get
//! alerts, choose quiet hours, or unlink again.

use super::{Auth, ClientIp, CsrfForm, Nav, Notice, render, server_error};
use crate::{AppState, auth, devices, notify};
use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

#[derive(Template)]
#[template(path = "telegram.html")]
struct TelegramPage {
    nav: Option<Nav>,
    csrf: String,
    /// The bot's @name; `None` when the admin has not set up the bot yet.
    bot: Option<String>,
    linked: bool,
    quiet_start: i64,
    quiet_end: i64,
    muted_until: Option<String>,
    /// A fresh linking code, shown once right after "Koppelcode maken".
    code: Option<String>,
    code_plain: String,
    hours: Vec<i64>,
    error: Option<&'static str>,
    ok: Option<&'static str>,
}

async fn show(state: &AppState, auth: &Auth, code: Option<String>, notice: &Notice) -> Response {
    let bot = match notify::get_state(&state.db, "bot_username").await {
        Ok(b) => b,
        Err(err) => return server_error(err),
    };
    let link = match notify::link_for_user(&state.db, auth.user.id).await {
        Ok(l) => l,
        Err(err) => return server_error(err),
    };
    let now = devices::now();
    render(&TelegramPage {
        csrf: auth.session.csrf_token.clone(),
        bot,
        linked: link.is_some(),
        quiet_start: link.as_ref().map(|l| l.quiet_start).unwrap_or(22),
        quiet_end: link.as_ref().map(|l| l.quiet_end).unwrap_or(7),
        muted_until: link
            .as_ref()
            .and_then(|l| l.muted_until)
            .filter(|&t| t > now)
            .map(super::local_time),
        code_plain: code
            .as_deref()
            .map(notify::normalize_code)
            .unwrap_or_default(),
        code,
        hours: (0..24).collect(),
        error: notice.e.as_deref().and_then(|c| match c {
            "uren" => Some("Kies geldige uren."),
            _ => None,
        }),
        ok: notice.ok.as_deref().and_then(|c| match c {
            "uren" => Some("De stille uren zijn opgeslagen."),
            "los" => Some("Telegram is ontkoppeld. Je krijgt geen meldingen meer."),
            _ => None,
        }),
        nav: auth.nav("telegram"),
    })
}

pub async fn page(
    State(state): State<AppState>,
    auth: Auth,
    Query(notice): Query<Notice>,
) -> Response {
    show(&state, &auth, None, &notice).await
}

/// Makes a one-time code and shows it with a link that opens the bot.
pub async fn new_code(
    State(state): State<AppState>,
    auth: Auth,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let code = match notify::create_code(&state.db, auth.user.id, devices::now()).await {
        Ok(c) => c,
        Err(err) => return server_error(err),
    };
    show(&state, &auth, Some(code), &Notice { ok: None, e: None }).await
}

#[derive(Deserialize)]
pub struct QuietForm {
    csrf: String,
    start: String,
    end: String,
}

pub async fn quiet_hours(
    State(state): State<AppState>,
    auth: Auth,
    Form(form): Form<QuietForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let (Ok(start), Ok(end)) = (form.start.parse::<i64>(), form.end.parse::<i64>()) else {
        return Redirect::to("/telegram?e=uren").into_response();
    };
    if notify::set_quiet_hours(&state.db, auth.user.id, start, end)
        .await
        .is_err()
    {
        return Redirect::to("/telegram?e=uren").into_response();
    }
    Redirect::to("/telegram?ok=uren").into_response()
}

pub async fn unlink(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    auth: Auth,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    if let Err(err) = notify::unlink(&state.db, auth.user.id).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Telegram ontkoppeld",
        "",
        ip.as_deref(),
    )
    .await;
    Redirect::to("/telegram?ok=los").into_response()
}
