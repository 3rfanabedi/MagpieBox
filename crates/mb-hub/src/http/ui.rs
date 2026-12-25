//! The few server-rendered pages: first-run setup, sign-in, the two-factor
//! step and sign-out. Everything else is the web app (`ui/`) on `/api/v1`.
//! Forms use POST-redirect-GET with flash messages in the query string.

// Form structs carry passwords and passphrases.
// Deliberately no `Debug`, so they cannot end up in logs.
#![allow(missing_debug_implementations)]

use std::sync::Arc;

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use mb_core::auth::Role;
use serde::Deserialize;

use super::{
    api::Ip,
    auth::{PendingTotp, Principal, UiAuth, Via, clear_session_cookie, set_session_cookie},
};
use crate::{
    error::HubError,
    service::{self, LoginOutcome, SetupInput},
    setup,
    state::AppState,
    users,
    vault::VaultMode,
};

// ------------------------------------------------------------- plumbing

#[derive(Debug, Clone)]
pub struct Page {
    pub title: String,
    pub nav: &'static str,
    pub user: Option<String>,
    pub is_admin: bool,
    pub csrf: String,
    pub site: String,
    pub vault: String,
    pub version: &'static str,
    pub msg: Option<String>,
    pub err: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Flash {
    pub msg: Option<String>,
    pub err: Option<String>,
}

pub(crate) fn page(
    state: &AppState,
    p: Option<&Principal>,
    title: &str,
    nav: &'static str,
    flash: Flash,
) -> Page {
    Page {
        title: title.to_string(),
        nav,
        user: p.map(|p| p.caller.user.username.clone()),
        is_admin: p.is_some_and(|p| p.caller.role == Role::Admin),
        csrf: p.map(|p| p.csrf().to_string()).unwrap_or_default(),
        site: state.site_name(),
        vault: state
            .vault
            .state()
            .map(|s| s.as_str().to_string())
            .unwrap_or_else(|_| "error".into()),
        version: env!("CARGO_PKG_VERSION"),
        msg: flash.msg.filter(|m| !m.is_empty()).map(|m| truncate(&m)),
        err: flash.err.filter(|m| !m.is_empty()).map(|m| truncate(&m)),
    }
}

fn truncate(s: &str) -> String {
    s.chars().take(300).collect()
}

pub(crate) fn render(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn user_message(e: &HubError) -> String {
    match e {
        HubError::Internal(_) => "Something went wrong; see the hub log.".into(),
        other => other.to_string(),
    }
}

pub(crate) fn err_to(path: &str, e: &HubError) -> Response {
    Redirect::to(&format!("{path}?err={}", url_encode(&user_message(e)))).into_response()
}

/// For forms posted before login (setup, login): reject cross-site posts.
fn same_origin(headers: &HeaderMap, uri: &axum::http::Uri) -> bool {
    // Browsers say directly where a request comes from. `none` means the
    // user typed the URL or used a bookmark.
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        return matches!(site, "same-origin" | "none");
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        // Non-browser clients (curl, scripts) send neither header.
        return true;
    };
    // HTTP/1.1 sends `Host`; HTTP/2 (what browsers use over TLS) carries the
    // authority in the request URI instead. `Origin: null` never matches.
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| uri.authority().map(|a| a.as_str().to_string()))
        .unwrap_or_default();
    !host.is_empty()
        && origin
            .split_once("://")
            .map(|(_, rest)| rest.trim_end_matches('/'))
            .is_some_and(|o| o.eq_ignore_ascii_case(&host))
}

fn with_cookie(cookie: String, to: &str) -> Response {
    ([(header::SET_COOKIE, cookie)], Redirect::to(to)).into_response()
}

/// Old classic-page addresses and unknown paths lead to the web app.
pub async fn not_found() -> Response {
    Redirect::to("/").into_response()
}

// ------------------------------------------------------------- setup + login

#[derive(Template)]
#[template(path = "setup.html")]
struct SetupTpl {
    page: Page,
    token_path: String,
}

async fn needs_setup(state: &AppState) -> bool {
    state
        .db
        .call(|c| Ok(users::count(c)? == 0))
        .await
        .unwrap_or(false)
}

pub async fn setup_page(State(state): State<Arc<AppState>>, Query(f): Query<Flash>) -> Response {
    if !needs_setup(&state).await {
        return Redirect::to("/login").into_response();
    }
    render(SetupTpl {
        page: page(&state, None, "Setup", "", f),
        token_path: state
            .cfg
            .storage
            .data_dir
            .join(setup::TOKEN_FILE)
            .display()
            .to_string(),
    })
}

#[derive(Deserialize)]
pub struct SetupForm {
    token: String,
    username: String,
    password: String,
    password2: String,
    passphrase: String,
    passphrase2: String,
    mode: String,
    /// The site's name; empty or missing keeps the one hub.toml gives.
    #[serde(default)]
    site_name: String,
}

pub async fn setup_submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Ip(ip): Ip,
    Form(f): Form<SetupForm>,
) -> Response {
    if !same_origin(&headers, &uri) {
        return err_to("/setup", &HubError::Forbidden);
    }
    if f.password != f.password2 {
        return err_to(
            "/setup",
            &HubError::BadRequest("the passwords do not match".into()),
        );
    }
    if f.passphrase != f.passphrase2 {
        return err_to(
            "/setup",
            &HubError::BadRequest("the vault passphrases do not match".into()),
        );
    }
    let Some(mode) = VaultMode::parse(&f.mode) else {
        return err_to(
            "/setup",
            &HubError::BadRequest("choose a vault mode".into()),
        );
    };
    let input = SetupInput {
        token: f.token,
        username: f.username.trim().to_string(),
        password: f.password,
        vault_passphrase: f.passphrase,
        vault_mode: mode,
        site_name: Some(f.site_name).filter(|n| !n.trim().is_empty()),
    };
    match service::setup(&state, input, &ip).await {
        Ok(cookie) => with_cookie(set_session_cookie(&state, &cookie), "/#notifications"),
        Err(e) => err_to("/setup", &e),
    }
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTpl {
    page: Page,
}

pub async fn login_page(State(state): State<Arc<AppState>>, Query(f): Query<Flash>) -> Response {
    if needs_setup(&state).await {
        return Redirect::to("/setup").into_response();
    }
    render(LoginTpl {
        page: page(&state, None, "Log in", "", f),
    })
}

#[derive(Deserialize)]
pub struct LoginForm {
    username: String,
    password: String,
}

pub async fn login_submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Ip(ip): Ip,
    Form(f): Form<LoginForm>,
) -> Response {
    if !same_origin(&headers, &uri) {
        return err_to("/login", &HubError::Forbidden);
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    match service::login(&state, f.username.trim(), &f.password, &ip, ua).await {
        Ok(LoginOutcome::Session { cookie, .. }) => {
            with_cookie(set_session_cookie(&state, &cookie), "/")
        }
        Ok(LoginOutcome::NeedsTotp { cookie }) => {
            with_cookie(set_session_cookie(&state, &cookie), "/login/totp")
        }
        Err(HubError::Unauthorized) => err_to(
            "/login",
            &HubError::BadRequest("wrong username or password".into()),
        ),
        Err(e) => err_to("/login", &e),
    }
}

#[derive(Template)]
#[template(path = "totp_login.html")]
struct TotpLoginTpl {
    page: Page,
}

pub async fn totp_page(
    State(state): State<Arc<AppState>>,
    PendingTotp(p): PendingTotp,
    Query(f): Query<Flash>,
) -> Response {
    let mut pg = page(&state, None, "Two-factor code", "", f);
    pg.csrf = p.csrf().to_string();
    render(TotpLoginTpl { page: pg })
}

#[derive(Deserialize)]
pub struct CodeForm {
    csrf: String,
    code: String,
}

pub async fn totp_submit(
    State(state): State<Arc<AppState>>,
    PendingTotp(p): PendingTotp,
    headers: HeaderMap,
    Form(f): Form<CodeForm>,
) -> Response {
    if let Err(e) = p.check_csrf(&headers, Some(&f.csrf)) {
        return err_to("/login/totp", &e);
    }
    let Via::Session { token_hash, .. } = p.via.clone() else {
        return Redirect::to("/login").into_response();
    };
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    match service::login_totp(
        &state,
        token_hash,
        p.caller.user.clone(),
        &f.code,
        &p.caller.ip,
        ua,
    )
    .await
    {
        // A new session id once the code is accepted (F-007).
        Ok(cookie) => with_cookie(set_session_cookie(&state, &cookie), "/"),
        Err(HubError::Unauthorized) => err_to(
            "/login/totp",
            &HubError::BadRequest("that code is not valid".into()),
        ),
        Err(e) => err_to("/login/totp", &e),
    }
}

#[derive(Deserialize)]
pub struct CsrfForm {
    csrf: String,
}

pub async fn logout(
    State(state): State<Arc<AppState>>,
    UiAuth(p): UiAuth,
    headers: HeaderMap,
    Form(f): Form<CsrfForm>,
) -> Response {
    if let Err(e) = p.check_csrf(&headers, Some(&f.csrf)) {
        return err_to("/", &e);
    }
    if let Via::Session { token_hash, .. } = &p.via
        && let Err(e) = service::logout(&state, &p.caller, token_hash.clone()).await
    {
        return err_to("/", &e);
    }
    with_cookie(clear_session_cookie(&state), "/login?msg=Logged%20out.")
}
