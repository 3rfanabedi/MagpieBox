//! Request authentication.
//!
//! * API (`/api/v1`): `Authorization: Bearer mbt_…`, or the session cookie
//!   (used by the browser's EventSource). Cookie-authenticated requests that
//!   change state must send `X-CSRF-Token`.
//! * UI: the session cookie only; failures redirect to `/login` (or
//!   `/setup` on a fresh hub). Form posts carry a `csrf` field.

use std::sync::Arc;

use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, Method, request::Parts},
    response::{IntoResponse, Redirect, Response},
};
use mb_core::auth::Role;

use super::ClientAddr;
use crate::{
    audit::Actor,
    error::HubError,
    service::Caller,
    state::AppState,
    users::{self, SESSION_COOKIE},
    util,
};

pub const CSRF_HEADER: &str = "x-csrf-token";

#[derive(Debug, Clone)]
pub enum Via {
    Session { token_hash: Vec<u8>, csrf: String },
    Token,
}

/// An authenticated request.
#[derive(Debug, Clone)]
pub struct Principal {
    pub caller: Caller,
    pub via: Via,
}

impl Principal {
    pub fn csrf(&self) -> &str {
        match &self.via {
            Via::Session { csrf, .. } => csrf,
            Via::Token => "",
        }
    }

    /// For form posts: the form field or the `X-CSRF-Token` header must match.
    pub fn check_csrf(
        &self,
        headers: &HeaderMap,
        form_value: Option<&str>,
    ) -> Result<(), HubError> {
        let Via::Session { csrf, .. } = &self.via else {
            return Ok(());
        };
        let presented = form_value
            .map(str::to_string)
            .or_else(|| header_str(headers, CSRF_HEADER));
        match presented {
            Some(p) if util::constant_time_eq(p.as_bytes(), csrf.as_bytes()) => Ok(()),
            _ => Err(HubError::Forbidden),
        }
    }
}

pub fn client_ip(parts: &Parts) -> String {
    parts
        .extensions
        .get::<ClientAddr>()
        .map(|a| a.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_string)
}

pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v.to_string())
}

pub fn set_session_cookie(state: &AppState, value: &str) -> String {
    let secure = if state.cfg.secure_cookies() {
        "; Secure"
    } else {
        ""
    };
    let max_age = u64::from(state.cfg.security.session_max_hours) * 3600;
    format!(
        "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    )
}

pub fn clear_session_cookie(state: &AppState) -> String {
    let secure = if state.cfg.secure_cookies() {
        "; Secure"
    } else {
        ""
    };
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure}")
}

async fn from_token(
    state: &Arc<AppState>,
    secret: String,
    ip: String,
) -> Result<Option<Principal>, HubError> {
    let found = state
        .db
        .call(move |c| Ok(users::lookup_token(c, &secret)?))
        .await?;
    Ok(found.map(|(token, user)| Principal {
        caller: Caller {
            actor: Actor::Token {
                name: token.name.clone(),
                username: user.username.clone(),
            },
            role: token.role,
            user,
            ip,
        },
        via: Via::Token,
    }))
}

/// Returns `(principal, totp_pending)` for a valid session cookie.
async fn from_session(
    state: &Arc<AppState>,
    cookie: String,
    ip: String,
) -> Result<Option<(Principal, bool)>, HubError> {
    let idle = state.cfg.security.session_idle_minutes;
    let found = state
        .db
        .call(move |c| Ok(users::lookup_session(c, &cookie, idle)?))
        .await?;
    Ok(found.map(|s| {
        let role: Role = s.user.role;
        (
            Principal {
                caller: Caller {
                    actor: Actor::User {
                        username: s.user.username.clone(),
                    },
                    role,
                    user: s.user,
                    ip,
                },
                via: Via::Session {
                    token_hash: s.token_hash,
                    csrf: s.csrf_token,
                },
            },
            s.totp_pending,
        )
    }))
}

/// API authentication.
#[derive(Debug, Clone)]
pub struct ApiAuth(pub Principal);

impl FromRequestParts<Arc<AppState>> for ApiAuth {
    type Rejection = HubError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, HubError> {
        let ip = client_ip(parts);
        if let Some(auth) = header_str(&parts.headers, "authorization") {
            let secret = auth
                .strip_prefix("Bearer ")
                .ok_or(HubError::Unauthorized)?
                .trim()
                .to_string();
            return from_token(state, secret, ip)
                .await?
                .map(ApiAuth)
                .ok_or(HubError::Unauthorized);
        }
        let cookie = session_cookie(&parts.headers).ok_or(HubError::Unauthorized)?;
        let (p, pending) = from_session(state, cookie, ip)
            .await?
            .ok_or(HubError::Unauthorized)?;
        if pending {
            return Err(HubError::Unauthorized);
        }
        let safe = matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe {
            let presented = header_str(&parts.headers, CSRF_HEADER).unwrap_or_default();
            if !util::constant_time_eq(presented.as_bytes(), p.csrf().as_bytes()) {
                return Err(HubError::Forbidden);
            }
        }
        Ok(ApiAuth(p))
    }
}

/// Redirect used when a UI page needs a login.
#[derive(Debug)]
pub struct UiRedirect(pub Redirect);

impl IntoResponse for UiRedirect {
    fn into_response(self) -> Response {
        self.0.into_response()
    }
}

/// UI authentication (fully logged-in session).
#[derive(Debug, Clone)]
pub struct UiAuth(pub Principal);

impl FromRequestParts<Arc<AppState>> for UiAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Response> {
        let ip = client_ip(parts);
        let needs_setup = state
            .db
            .call(|c| Ok(users::count(c)? == 0))
            .await
            .map_err(IntoResponse::into_response)?;
        if needs_setup {
            return Err(Redirect::to("/setup").into_response());
        }
        let Some(cookie) = session_cookie(&parts.headers) else {
            return Err(Redirect::to("/login").into_response());
        };
        match from_session(state, cookie, ip).await {
            Ok(Some((_, true))) => Err(Redirect::to("/login/totp").into_response()),
            Ok(Some((p, false))) => {
                let must_enrol = state.cfg.security.require_totp_for_admins
                    && p.caller.role == Role::Admin
                    && !p.caller.user.totp_enabled
                    && !parts.uri.path().starts_with("/account");
                if must_enrol {
                    return Err(Redirect::to("/account?notice=totp_required").into_response());
                }
                Ok(UiAuth(p))
            }
            Ok(None) => Err(Redirect::to("/login").into_response()),
            Err(e) => Err(e.into_response()),
        }
    }
}

/// A session that is waiting for its TOTP code.
#[derive(Debug, Clone)]
pub struct PendingTotp(pub Principal);

impl FromRequestParts<Arc<AppState>> for PendingTotp {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Response> {
        let ip = client_ip(parts);
        let Some(cookie) = session_cookie(&parts.headers) else {
            return Err(Redirect::to("/login").into_response());
        };
        match from_session(state, cookie, ip).await {
            Ok(Some((p, true))) => Ok(PendingTotp(p)),
            Ok(Some((_, false))) => Err(Redirect::to("/").into_response()),
            Ok(None) => Err(Redirect::to("/login").into_response()),
            Err(e) => Err(e.into_response()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn finds_session_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.append(
            "cookie",
            HeaderValue::from_static("a=1; mb_session=abc; b=2"),
        );
        assert_eq!(session_cookie(&h).as_deref(), Some("abc"));
        let mut h2 = HeaderMap::new();
        h2.append("cookie", HeaderValue::from_static("mb_sessionx=nope"));
        assert_eq!(session_cookie(&h2), None);
    }
}
