//! The Dutch website: login, password change, user management and audit log.
//!
//! Pages are HTML rendered on the server with Askama templates (`templates/`).
//! Askama escapes every value it inserts, so text typed by users can never
//! become HTML or JavaScript on the page.

use crate::{
    AppState,
    auth::{self, Role, Session, User},
};
use askama::Template;
use axum::{
    Form, Router,
    extract::{ConnectInfo, FromRequestParts, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::net::SocketAddr;
use std::sync::OnceLock;

pub mod dashboard;
mod devices_page;
mod limits_page;
mod telegram_page;

/// Name of the login cookie. The `__Host-` prefix makes browsers refuse the
/// cookie unless it is Secure, for this exact host, and for path `/`.
pub const COOKIE: &str = "__Host-thm";

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(dashboard::home))
        .route("/geschiedenis", get(dashboard::history))
        .route("/geschiedenis/data", get(dashboard::history_data))
        .route("/geschiedenis/export.csv", get(dashboard::history_csv))
        .route("/inloggen", get(login_page).post(login_submit))
        .route("/uitloggen", post(logout))
        .route("/wachtwoord", get(password_page).post(password_submit))
        .route("/gebruikers", get(users_page).post(create_user))
        .route("/gebruikers/{id}/rol", post(change_role))
        .route("/gebruikers/{id}/reset", post(reset_password))
        .route("/gebruikers/{id}/uitschakelen", post(disable_user))
        .route("/gebruikers/{id}/inschakelen", post(enable_user))
        .route("/gebruikers/{id}/verwijderen", post(delete_user))
        .route("/logboek", get(audit_page))
        .route("/telegram", get(telegram_page::page))
        .route("/telegram/code", post(telegram_page::new_code))
        .route("/telegram/stille-uren", post(telegram_page::quiet_hours))
        .route("/telegram/ontkoppelen", post(telegram_page::unlink))
        .route(
            "/grenswaarden",
            get(limits_page::page).post(limits_page::save),
        )
        .route("/grenswaarden/standaard", post(limits_page::reset))
        .route("/apparaten", get(devices_page::devices_page))
        .route("/apparaten/{id}/interval", post(devices_page::set_interval))
        .route("/apparaten/{id}/meten", post(devices_page::set_measure))
        .route("/static/app.css", get(stylesheet))
        .route("/static/history.js", get(history_script))
        .route("/static/echarts.min.js", get(echarts_script))
        .route("/static/echarts-nl.js", get(echarts_dutch))
        .fallback(not_found)
        .layer(middleware::from_fn(check_origin))
        .with_state(state)
}

// ------------------------------------------------------------- helpers ---

/// The menu at the top of every page for a logged-in user.
pub struct Nav {
    pub name: String,
    pub is_admin: bool,
    /// Operators and admins may change the alert limits.
    pub can_set_limits: bool,
    pub csrf: String,
    /// Which menu item to highlight.
    pub current: &'static str,
}

fn render<T: Template>(page: &T) -> Response {
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(err) => {
            tracing::error!("template error: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    nav: Option<Nav>,
    heading: &'static str,
    message: &'static str,
}

fn error_page(status: StatusCode, heading: &'static str, message: &'static str) -> Response {
    (
        status,
        render(&ErrorPage {
            nav: None,
            heading,
            message,
        }),
    )
        .into_response()
}

fn server_error(err: anyhow::Error) -> Response {
    tracing::error!("internal error: {err:#}");
    error_page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Er ging iets mis",
        "Probeer het later opnieuw. Blijft het misgaan, neem dan contact op met de beheerder.",
    )
}

fn forbidden() -> Response {
    error_page(
        StatusCode::FORBIDDEN,
        "Geen toegang",
        "Je hebt geen toegang tot deze pagina.",
    )
}

async fn not_found() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "Pagina niet gevonden",
        "Deze pagina bestaat niet.",
    )
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn session_cookie(token: &str) -> HeaderValue {
    let max_age = auth::SESSION_MAX_SECS;
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age}"
    ))
    .expect("token is hex")
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0"
    ))
    .expect("static value")
}

fn redirect_with_cookie(to: &str, cookie: HeaderValue) -> Response {
    let mut resp = Redirect::to(to).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, cookie);
    resp
}

/// Formats a Unix timestamp as Dutch local time, e.g. "11-12-2026 17:42".
pub fn local_time(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|t| {
            t.with_timezone(&chrono_tz::Europe::Amsterdam)
                .format("%d-%m-%Y %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------- extractors ---

/// The visitor's IP address, for the audit log and the login limit.
/// Tailscale Funnel passes the real address in `X-Forwarded-For`. That header
/// can be trusted here because the app only listens on the Pi itself.
pub struct ClientIp(pub Option<String>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let forwarded = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip().to_string());
        Ok(ClientIp(forwarded.or(peer)))
    }
}

/// A logged-in user. Putting `auth: Auth` in a handler's arguments makes the
/// page require login: visitors without a valid session are sent to /inloggen.
pub struct Auth {
    pub user: User,
    pub session: Session,
}

impl Auth {
    fn nav(&self, current: &'static str) -> Option<Nav> {
        Some(Nav {
            name: self.user.display_name.clone(),
            is_admin: self.user.is_admin(),
            can_set_limits: self.user.can_set_limits(),
            csrf: self.session.csrf_token.clone(),
            current,
        })
    }

    /// Every form sends back the session's CSRF token. A form on another
    /// website cannot know it, so it cannot make the browser act for the user.
    fn check_csrf(&self, sent: &str) -> Result<(), Response> {
        if auth::constant_time_eq(sent, &self.session.csrf_token) {
            Ok(())
        } else {
            Err(error_page(
                StatusCode::FORBIDDEN,
                "Formulier verlopen",
                "Ga terug, laad de pagina opnieuw en probeer het nog eens.",
            ))
        }
    }
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let to_login = || redirect_with_cookie("/inloggen", clear_cookie());
        let Some(token) = cookie_value(&parts.headers, COOKIE) else {
            return Err(Redirect::to("/inloggen").into_response());
        };
        let (session, user) = match auth::lookup_session(&state.db, &state.session_key, token).await
        {
            Ok(Some(found)) => found,
            Ok(None) => return Err(to_login()),
            Err(err) => return Err(server_error(err)),
        };
        // After a password reset, the user may only choose a new password.
        let path = parts.uri.path();
        if user.must_change_password && path != "/wachtwoord" && path != "/uitloggen" {
            return Err(Redirect::to("/wachtwoord").into_response());
        }
        Ok(Auth { user, session })
    }
}

/// Like `Auth`, but only for admins. Others get "Geen toegang".
pub struct Admin(pub Auth);

impl FromRequestParts<AppState> for Admin {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let auth = Auth::from_request_parts(parts, state).await?;
        if auth.user.is_admin() {
            Ok(Admin(auth))
        } else {
            Err(forbidden())
        }
    }
}

/// Like `Auth`, but only for operators and admins (who may change limits).
pub struct Operator(pub Auth);

impl FromRequestParts<AppState> for Operator {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let auth = Auth::from_request_parts(parts, state).await?;
        if auth.user.can_set_limits() {
            Ok(Operator(auth))
        } else {
            Err(forbidden())
        }
    }
}

/// Extra protection against forms posted from other websites: if the browser
/// says where a POST comes from (`Origin`), it must be this site.
async fn check_origin(req: Request, next: Next) -> Response {
    if req.method() == axum::http::Method::POST {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok());
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        if let (Some(host), Some(origin)) = (host, origin) {
            let origin_host = origin.split_once("://").map(|(_, h)| h).unwrap_or(origin);
            if origin_host != host {
                return forbidden();
            }
        }
    }
    next.run(req).await
}

async fn stylesheet() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        include_str!("../static/app.css"),
    )
        .into_response()
}

/// Serves a JavaScript file that is built into the program.
fn script(body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

/// Draws the history chart (our own code).
async fn history_script() -> Response {
    script(include_str!("../static/history.js"))
}

/// Apache ECharts, the chart library (Apache 2.0 license, see
/// `static/vendor/echarts/`). Served from the Pi itself, so no outside
/// website is involved and the strict security policy can stay.
async fn echarts_script() -> Response {
    script(include_str!(
        "../static/vendor/echarts/echarts.common.min.js"
    ))
}

/// Dutch texts for ECharts (month names, "Herstel zoom", ...).
async fn echarts_dutch() -> Response {
    script(include_str!("../static/vendor/echarts/langNL.js"))
}

// --------------------------------------------------------------- login ---

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    nav: Option<Nav>,
    username: String,
    error: Option<&'static str>,
}

async fn login_page() -> Response {
    render(&LoginPage {
        nav: None,
        username: String::new(),
        error: None,
    })
}

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
}

/// A real Argon2 hash to check against when the user name does not exist, so
/// that a wrong name takes as long as a wrong password (no name guessing).
fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| auth::hash_password("not a real password").expect("hashing works"))
}

async fn login_submit(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Form(form): Form<LoginForm>,
) -> Response {
    let username = form.username.trim().to_string();
    let user_key = username.to_lowercase();
    let ip_key = ip.clone().unwrap_or_default();
    let fail_page = |status: StatusCode, error: &'static str| {
        (
            status,
            render(&LoginPage {
                nav: None,
                username: username.clone(),
                error: Some(error),
            }),
        )
            .into_response()
    };

    if state.login_fail_by_user.is_blocked(&user_key) || state.login_fail_by_ip.is_blocked(&ip_key)
    {
        return fail_page(
            StatusCode::TOO_MANY_REQUESTS,
            "Te veel mislukte pogingen. Probeer het over 15 minuten opnieuw.",
        );
    }

    let user = match auth::find_user(&state.db, &username).await {
        Ok(user) => user,
        Err(err) => return server_error(err),
    };
    let hash = match &user {
        Some(u) => match auth::password_hash_of(&state.db, u.id).await {
            Ok(h) => h,
            Err(err) => return server_error(err),
        },
        None => dummy_hash().to_string(),
    };
    let password = form.password;
    let password_ok = tokio::task::spawn_blocking(move || auth::verify_password(&password, &hash))
        .await
        .unwrap_or(false);

    let user = match user {
        Some(u) if password_ok && !u.disabled => u,
        _ => {
            state.login_fail_by_user.record(&user_key);
            state.login_fail_by_ip.record(&ip_key);
            let _ = auth::audit(
                &state.db,
                None,
                "Inloggen mislukt",
                &username,
                ip.as_deref(),
            )
            .await;
            return fail_page(
                StatusCode::UNAUTHORIZED,
                "Gebruikersnaam of wachtwoord klopt niet.",
            );
        }
    };

    state.login_fail_by_user.clear(&user_key);
    let token = match auth::create_session(&state.db, &state.session_key, user.id).await {
        Ok(t) => t,
        Err(err) => return server_error(err),
    };
    let _ = auth::audit(
        &state.db,
        Some(&user.username),
        "Ingelogd",
        "",
        ip.as_deref(),
    )
    .await;
    let to = if user.must_change_password {
        "/wachtwoord"
    } else {
        "/"
    };
    redirect_with_cookie(to, session_cookie(&token))
}

#[derive(Deserialize)]
pub struct CsrfForm {
    csrf: String,
}

async fn logout(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    auth: Auth,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    if let Err(err) = auth::delete_session(&state.db, auth.session.id).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Uitgelogd",
        "",
        ip.as_deref(),
    )
    .await;
    redirect_with_cookie("/inloggen", clear_cookie())
}

// ------------------------------------------------------------ password ---

#[derive(Template)]
#[template(path = "password.html")]
struct PasswordPage {
    nav: Option<Nav>,
    csrf: String,
    forced: bool,
    error: Option<&'static str>,
    ok: Option<&'static str>,
}

fn password_view(auth: &Auth, error: Option<&'static str>, ok: Option<&'static str>) -> Response {
    let forced = auth.user.must_change_password;
    render(&PasswordPage {
        // While forced, show no menu: there is nowhere else to go yet.
        nav: if forced { None } else { auth.nav("wachtwoord") },
        csrf: auth.session.csrf_token.clone(),
        forced,
        error,
        ok,
    })
}

#[derive(Deserialize)]
pub struct PasswordNotice {
    ok: Option<String>,
}

async fn password_page(auth: Auth, Query(notice): Query<PasswordNotice>) -> Response {
    let ok = notice.ok.is_some().then_some("Je wachtwoord is gewijzigd.");
    password_view(&auth, None, ok)
}

#[derive(Deserialize)]
pub struct PasswordForm {
    csrf: String,
    current: String,
    new: String,
    repeat: String,
}

async fn password_submit(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    auth: Auth,
    Form(form): Form<PasswordForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let hash = match auth::password_hash_of(&state.db, auth.user.id).await {
        Ok(h) => h,
        Err(err) => return server_error(err),
    };
    let current = form.current.clone();
    let current_ok = tokio::task::spawn_blocking(move || auth::verify_password(&current, &hash))
        .await
        .unwrap_or(false);
    if !current_ok {
        return password_view(&auth, Some("Het huidige wachtwoord klopt niet."), None);
    }
    if form.new != form.repeat {
        return password_view(
            &auth,
            Some("De twee nieuwe wachtwoorden zijn niet gelijk."),
            None,
        );
    }
    if form.new == form.current {
        return password_view(
            &auth,
            Some("Kies een ander wachtwoord dan het huidige."),
            None,
        );
    }
    if let Err(msg) = auth::validate_new_password(&form.new, &auth.user.username) {
        return password_view(&auth, Some(msg), None);
    }

    // This logs the user out everywhere (other devices too) ...
    if let Err(err) = auth::set_password(&state.db, auth.user.id, &form.new, false).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Wachtwoord gewijzigd",
        "",
        ip.as_deref(),
    )
    .await;
    // ... and then logs this browser back in with a fresh session.
    let token = match auth::create_session(&state.db, &state.session_key, auth.user.id).await {
        Ok(t) => t,
        Err(err) => return server_error(err),
    };
    let to = if auth.user.must_change_password {
        "/"
    } else {
        "/wachtwoord?ok=1"
    };
    redirect_with_cookie(to, session_cookie(&token))
}

// --------------------------------------------------------------- users ---

/// One row in the users table, ready for the template.
struct UserRow {
    id: i64,
    display_name: String,
    username: String,
    role_label: &'static str,
    role_value: &'static str,
    disabled: bool,
    must_change_password: bool,
}

#[derive(Template)]
#[template(path = "users.html")]
struct UsersPage {
    nav: Option<Nav>,
    csrf: String,
    me: i64,
    users: Vec<UserRow>,
    roles: Vec<(&'static str, &'static str)>,
    error: Option<&'static str>,
    ok: Option<&'static str>,
}

/// Short codes in the URL after an action (`/gebruikers?ok=rol`), turned into
/// Dutch messages here. Using codes means no user text is ever reflected.
#[derive(Deserialize)]
pub struct Notice {
    ok: Option<String>,
    e: Option<String>,
}

fn notice_ok(code: &str) -> Option<&'static str> {
    Some(match code {
        "rol" => "De rol is gewijzigd.",
        "uit" => "De gebruiker is uitgeschakeld en overal uitgelogd.",
        "in" => "De gebruiker is weer ingeschakeld.",
        "weg" => "De gebruiker is verwijderd.",
        _ => return None,
    })
}

fn notice_error(code: &str) -> Option<&'static str> {
    Some(match code {
        "naam" => {
            "Gebruikersnaam: 3 tot 32 tekens, alleen letters, cijfers, punt, streepje of underscore."
        }
        "bestaat" => "Er bestaat al een gebruiker met die gebruikersnaam.",
        "zelf" => "Dit kun je niet bij je eigen account doen.",
        "beheerder" => "Er moet altijd minstens één actieve beheerder blijven.",
        "onbekend" => "Die gebruiker bestaat niet (meer).",
        _ => return None,
    })
}

async fn users_page(
    State(state): State<AppState>,
    Admin(auth): Admin,
    Query(notice): Query<Notice>,
) -> Response {
    let users = match auth::list_users(&state.db).await {
        Ok(u) => u,
        Err(err) => return server_error(err),
    };
    render(&UsersPage {
        csrf: auth.session.csrf_token.clone(),
        me: auth.user.id,
        users: users
            .iter()
            .map(|u| UserRow {
                id: u.id,
                display_name: u.display_name.clone(),
                username: u.username.clone(),
                role_label: u.role().label(),
                role_value: u.role().as_str(),
                disabled: u.disabled,
                must_change_password: u.must_change_password,
            })
            .collect(),
        roles: Role::ALL.iter().map(|r| (r.as_str(), r.label())).collect(),
        error: notice.e.as_deref().and_then(notice_error),
        ok: notice.ok.as_deref().and_then(notice_ok),
        nav: auth.nav("gebruikers"),
    })
}

#[derive(Template)]
#[template(path = "temp_password.html")]
struct TempPasswordPage {
    nav: Option<Nav>,
    heading: &'static str,
    display_name: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
pub struct CreateUserForm {
    csrf: String,
    username: String,
    #[serde(default)]
    display_name: String,
    role: String,
}

async fn create_user(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Form(form): Form<CreateUserForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let username = form.username.trim().to_string();
    if auth::validate_username(&username).is_err() {
        return Redirect::to("/gebruikers?e=naam").into_response();
    }
    let role = Role::parse(&form.role).unwrap_or(Role::Viewer);
    match auth::find_user(&state.db, &username).await {
        Ok(Some(_)) => return Redirect::to("/gebruikers?e=bestaat").into_response(),
        Ok(None) => {}
        Err(err) => return server_error(err),
    }
    let password = auth::generate_temp_password();
    let display_name: String = form.display_name.trim().chars().take(60).collect();
    if let Err(err) =
        auth::create_user(&state.db, &username, &display_name, role, &password, true).await
    {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Gebruiker aangemaakt",
        &format!("{username} ({})", role.label()),
        ip.as_deref(),
    )
    .await;
    render(&TempPasswordPage {
        heading: "Gebruiker aangemaakt",
        display_name: if display_name.is_empty() {
            username.clone()
        } else {
            display_name
        },
        username,
        password,
        nav: auth.nav("gebruikers"),
    })
}

/// Loads the user an admin action is about, refusing the admin's own account.
async fn target_user(state: &AppState, auth: &Auth, id: i64) -> Result<User, Response> {
    if id == auth.user.id {
        return Err(Redirect::to("/gebruikers?e=zelf").into_response());
    }
    match auth::find_user_by_id(&state.db, id).await {
        Ok(Some(u)) => Ok(u),
        Ok(None) => Err(Redirect::to("/gebruikers?e=onbekend").into_response()),
        Err(err) => Err(server_error(err)),
    }
}

/// `true` if changing `target` this way would leave no active admin.
async fn would_remove_last_admin(state: &AppState, target: &User) -> Result<bool, Response> {
    if !target.is_admin() || target.disabled {
        return Ok(false);
    }
    auth::active_admin_count(&state.db)
        .await
        .map(|n| n <= 1)
        .map_err(server_error)
}

#[derive(Deserialize)]
pub struct RoleForm {
    csrf: String,
    role: String,
}

async fn change_role(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<RoleForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let target = match target_user(&state, &auth, id).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let Some(role) = Role::parse(&form.role) else {
        return Redirect::to("/gebruikers").into_response();
    };
    if role != Role::Admin {
        match would_remove_last_admin(&state, &target).await {
            Ok(true) => return Redirect::to("/gebruikers?e=beheerder").into_response(),
            Ok(false) => {}
            Err(resp) => return resp,
        }
    }
    if let Err(err) = auth::set_role(&state.db, id, role).await {
        return server_error(err);
    }
    let detail = format!(
        "{}: {} → {}",
        target.username,
        target.role().label(),
        role.label()
    );
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Rol gewijzigd",
        &detail,
        ip.as_deref(),
    )
    .await;
    Redirect::to("/gebruikers?ok=rol").into_response()
}

async fn reset_password(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let target = match target_user(&state, &auth, id).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let password = auth::generate_temp_password();
    if let Err(err) = auth::set_password(&state.db, id, &password, true).await {
        return server_error(err);
    }
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Wachtwoord gereset",
        &target.username,
        ip.as_deref(),
    )
    .await;
    render(&TempPasswordPage {
        heading: "Nieuw tijdelijk wachtwoord",
        display_name: target.display_name,
        username: target.username,
        password,
        nav: auth.nav("gebruikers"),
    })
}

async fn set_disabled(
    state: AppState,
    ip: Option<String>,
    auth: Auth,
    id: i64,
    csrf: &str,
    disabled: bool,
) -> Response {
    if let Err(resp) = auth.check_csrf(csrf) {
        return resp;
    }
    let target = match target_user(&state, &auth, id).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if disabled {
        match would_remove_last_admin(&state, &target).await {
            Ok(true) => return Redirect::to("/gebruikers?e=beheerder").into_response(),
            Ok(false) => {}
            Err(resp) => return resp,
        }
    }
    if let Err(err) = auth::set_disabled(&state.db, id, disabled).await {
        return server_error(err);
    }
    let action = if disabled {
        "Gebruiker uitgeschakeld"
    } else {
        "Gebruiker ingeschakeld"
    };
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        action,
        &target.username,
        ip.as_deref(),
    )
    .await;
    Redirect::to(if disabled {
        "/gebruikers?ok=uit"
    } else {
        "/gebruikers?ok=in"
    })
    .into_response()
}

async fn disable_user(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Response {
    set_disabled(state, ip, auth, id, &form.csrf, true).await
}

async fn enable_user(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Response {
    set_disabled(state, ip, auth, id, &form.csrf, false).await
}

async fn delete_user(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Admin(auth): Admin,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(resp) = auth.check_csrf(&form.csrf) {
        return resp;
    }
    let target = match target_user(&state, &auth, id).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match would_remove_last_admin(&state, &target).await {
        Ok(true) => return Redirect::to("/gebruikers?e=beheerder").into_response(),
        Ok(false) => {}
        Err(resp) => return resp,
    }
    if let Err(err) = auth::delete_user(&state.db, id).await {
        return server_error(err);
    }
    let detail = format!("{} ({})", target.username, target.display_name);
    let _ = auth::audit(
        &state.db,
        Some(&auth.user.username),
        "Gebruiker verwijderd",
        &detail,
        ip.as_deref(),
    )
    .await;
    Redirect::to("/gebruikers?ok=weg").into_response()
}

// ----------------------------------------------------------- audit log ---

struct AuditRow {
    at: String,
    actor: String,
    action: String,
    detail: String,
    ip: String,
}

#[derive(Template)]
#[template(path = "audit.html")]
struct AuditPage {
    nav: Option<Nav>,
    entries: Vec<AuditRow>,
}

async fn audit_page(State(state): State<AppState>, Admin(auth): Admin) -> Response {
    let entries = match auth::recent_audit(&state.db, 200).await {
        Ok(e) => e,
        Err(err) => return server_error(err),
    };
    render(&AuditPage {
        entries: entries
            .into_iter()
            .map(|e| AuditRow {
                at: local_time(e.at),
                actor: e.actor.unwrap_or_else(|| "–".into()),
                action: e.action,
                detail: e.detail,
                ip: e.ip.unwrap_or_default(),
            })
            .collect(),
        nav: auth.nav("logboek"),
    })
}
