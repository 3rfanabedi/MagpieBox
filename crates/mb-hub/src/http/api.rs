//! JSON API handlers (`/api/v1`). Thin: parse, call `service`, serialise.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use mb_core::auth::{Permission, Role};
use mb_notify::email::{SmtpSecurity, SmtpSettings};
use mb_proto::{
    StatusResponse, TestEventRequest, TestEventResponse, TokenRequest, TokenResponse,
    VaultUnlockRequest,
};
use serde::Deserialize;

use super::auth::{ApiAuth, client_ip};
use crate::{
    audit,
    error::{HubError, HubResult},
    events, notify, service,
    state::AppState,
    totp, users,
    vault::VaultMode,
};

/// Client address without authentication (for the token endpoint).
#[derive(Debug)]
pub struct Ip(pub String);

impl axum::extract::FromRequestParts<Arc<AppState>> for Ip {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(p: &mut Parts, _: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        Ok(Ip(client_ip(p)))
    }
}

pub async fn me(ApiAuth(p): ApiAuth) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "user": p.caller.user,
        "effective_role": p.caller.role,
        "actor": p.caller.actor.name(),
        // For browser sessions: send it back as `X-CSRF-Token` on writes.
        "csrf": p.csrf(),
    }))
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<StatusResponse>> {
    let (seq, pending, failed) = state
        .db
        .call(|c| {
            let seq = events::max_seq(c)?;
            let count = |s: &str| -> rusqlite::Result<i64> {
                c.query_row(
                    "SELECT COUNT(*) FROM deliveries WHERE status = ?1",
                    [s],
                    |r| r.get(0),
                )
            };
            Ok((seq, count("pending")?, count("failed")? + count("gave_up")?))
        })
        .await?;
    Ok(Json(StatusResponse {
        version: env!("CARGO_PKG_VERSION").into(),
        site_id: state.site_id.clone(),
        site_name: state.site_name(),
        vault: state.vault.state()?.as_str().into(),
        vault_mode: state.vault.mode()?.map(|m| m.as_str().to_string()),
        uptime_seconds: state.started.elapsed().as_secs(),
        last_event_seq: seq,
        pending_deliveries: pending,
        failed_deliveries: failed,
        memory: crate::memory::current(),
    }))
}

pub async fn create_token_with_password(
    State(state): State<Arc<AppState>>,
    Ip(ip): Ip,
    Json(req): Json<TokenRequest>,
) -> HubResult<(StatusCode, Json<TokenResponse>)> {
    let (secret, t) = service::issue_token_with_password(
        &state,
        &req.username,
        &req.password,
        req.totp.as_deref(),
        &req.name,
        &ip,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(TokenResponse {
            token: secret,
            id: t.id,
            name: t.name,
            role: t.role.as_str().into(),
            expires_at: t.expires_at,
        }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    since: Option<i64>,
    limit: Option<u32>,
}

pub async fn list_events(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(q): Query<EventsQuery>,
) -> HubResult<Json<Vec<events::StoredEvent>>> {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    let evs = state
        .db
        .call(move |c| {
            Ok(match q.since {
                Some(s) => events::list_since(c, s, limit)?,
                None => {
                    let mut v = events::latest(c, limit)?;
                    v.reverse();
                    v
                }
            })
        })
        .await?;
    Ok(Json(evs))
}

pub async fn test_event(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    body: Option<Json<TestEventRequest>>,
) -> HubResult<(StatusCode, Json<TestEventResponse>)> {
    let msg = body.map(|b| b.0.message).unwrap_or_default();
    let seq = service::send_test_event(&state, &p.caller, &msg).await?;
    Ok((StatusCode::ACCEPTED, Json(TestEventResponse { seq })))
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    limit: Option<u32>,
    before: Option<i64>,
}

pub async fn audit(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Query(q): Query<AuditQuery>,
) -> HubResult<Json<Vec<audit::AuditEntry>>> {
    p.caller.require(Permission::ReadAudit)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    Ok(Json(
        state
            .db
            .call(move |c| Ok(audit::list(c, limit, q.before)?))
            .await?,
    ))
}

pub async fn vault_unlock(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<VaultUnlockRequest>,
) -> HubResult<StatusCode> {
    service::vault_unlock(&state, &p.caller, &req.passphrase).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn vault_lock(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<StatusCode> {
    service::vault_lock(&state, &p.caller).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_channels(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<notify::Channel>>> {
    let all = state.db.call(|c| Ok(notify::list_channels(c)?)).await?;
    if p.caller.role.allows(Permission::ManageNotifications) {
        return Ok(Json(all));
    }
    Ok(Json(all.into_iter().map(notify::for_readers).collect()))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CreateChannel {
    Email {
        name: String,
        host: String,
        port: u16,
        security: SmtpSecurity,
        username: Option<String>,
        password: Option<String>,
        from: String,
    },
    Webhook {
        name: String,
        url: String,
        /// Omit to let the hub generate one (returned once).
        secret: Option<String>,
    },
    /// ntfy: `server` (e.g. https://ntfy.sh) and `topic`; `token` only for
    /// protected topics.
    Ntfy {
        name: String,
        server: String,
        topic: String,
        #[serde(default)]
        token: Option<String>,
    },
    /// Gotify: the server and an application token.
    Gotify {
        name: String,
        server: String,
        token: String,
    },
    /// Telegram: a bot token (from @BotFather) and the chat to write to.
    Telegram {
        name: String,
        chat_id: String,
        token: String,
        #[serde(default)]
        api_url: Option<String>,
    },
    /// WhatsApp Cloud API: the business phone number id, the recipient,
    /// an approved template with two body variables, an access token.
    Whatsapp {
        name: String,
        phone_number_id: String,
        to: String,
        template: String,
        #[serde(default = "default_language")]
        language: String,
        token: String,
        #[serde(default)]
        api_url: Option<String>,
    },
    /// Slack (and Mattermost, Rocket.Chat), Discord, Microsoft Teams
    /// (a Workflows webhook) or Google Chat: the incoming-webhook address.
    Slack {
        name: String,
        url: String,
    },
    Discord {
        name: String,
        url: String,
    },
    Teams {
        name: String,
        url: String,
    },
    GoogleChat {
        name: String,
        url: String,
    },
    /// PagerDuty Events API v2: the integration's routing key.
    Pagerduty {
        name: String,
        routing_key: String,
        #[serde(default)]
        api_url: Option<String>,
    },
    /// SNMP traps or informs through net-snmp's snmptrap: v2c with a
    /// community, or v3 with a user and passphrases.
    SnmpTrap {
        name: String,
        target: String,
        version: mb_notify::snmp::Version,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        auth: Option<String>,
        #[serde(default)]
        privacy: Option<String>,
        #[serde(default)]
        inform: bool,
        #[serde(default)]
        base_oid: Option<String>,
        #[serde(default)]
        community: Option<String>,
        #[serde(default)]
        auth_pass: Option<String>,
        #[serde(default)]
        priv_pass: Option<String>,
    },
}

fn default_language() -> String {
    "en".into()
}

pub async fn create_channel(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<CreateChannel>,
) -> HubResult<(StatusCode, Json<service::CreatedChannel>)> {
    let kind_of = match &req {
        CreateChannel::Slack { .. } => "slack",
        CreateChannel::Discord { .. } => "discord",
        CreateChannel::Teams { .. } => "teams",
        _ => "google_chat",
    };
    let created = match req {
        CreateChannel::Email {
            name,
            host,
            port,
            security,
            username,
            password,
            from,
        } => {
            let settings = SmtpSettings {
                host,
                port,
                security,
                username: username.filter(|u| !u.is_empty()),
                from,
            };
            service::create_email_channel(&state, &p.caller, &name, settings, password).await?
        }
        CreateChannel::Webhook { name, url, secret } => {
            service::create_webhook_channel(&state, &p.caller, &name, &url, secret).await?
        }
        CreateChannel::Ntfy {
            name,
            server,
            topic,
            token,
        } => {
            let s = mb_notify::push::NtfySettings { server, topic };
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "ntfy",
                serde_json::to_value(s).unwrap_or_default(),
                token,
            )
            .await?
        }
        CreateChannel::Gotify {
            name,
            server,
            token,
        } => {
            let s = mb_notify::push::GotifySettings { server };
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "gotify",
                serde_json::to_value(s).unwrap_or_default(),
                Some(token),
            )
            .await?
        }
        CreateChannel::Telegram {
            name,
            chat_id,
            token,
            api_url,
        } => {
            let s = mb_notify::push::TelegramSettings { chat_id, api_url };
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "telegram",
                serde_json::to_value(s).unwrap_or_default(),
                Some(token),
            )
            .await?
        }
        CreateChannel::Whatsapp {
            name,
            phone_number_id,
            to,
            template,
            language,
            token,
            api_url,
        } => {
            let s = mb_notify::push::WhatsappSettings {
                phone_number_id,
                to,
                template,
                language,
                api_url,
            };
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "whatsapp",
                serde_json::to_value(s).unwrap_or_default(),
                Some(token),
            )
            .await?
        }
        CreateChannel::Slack { name, url }
        | CreateChannel::Discord { name, url }
        | CreateChannel::Teams { name, url }
        | CreateChannel::GoogleChat { name, url } => {
            // The variant names the kind; the match above is exhaustive.
            let kind: &'static str = match kind_of {
                "slack" => "slack",
                "discord" => "discord",
                "teams" => "teams",
                _ => "google_chat",
            };
            let (url, host) = crate::notify::chat_url(kind, &url)?;
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                kind,
                serde_json::json!({ "host": host }),
                Some(url),
            )
            .await?
        }
        CreateChannel::Pagerduty {
            name,
            routing_key,
            api_url,
        } => {
            let k = routing_key.trim();
            if !(20..=64).contains(&k.len()) || !k.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(crate::error::HubError::BadRequest(
                    "the PagerDuty integration key is 32 letters and digits".into(),
                ));
            }
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "pagerduty",
                serde_json::to_value(mb_notify::chat::PagerDutySettings { api_url })
                    .unwrap_or_default(),
                Some(k.to_string()),
            )
            .await?
        }
        CreateChannel::SnmpTrap {
            name,
            target,
            version,
            user,
            auth,
            privacy,
            inform,
            base_oid,
            community,
            auth_pass,
            priv_pass,
        } => {
            let mut settings = mb_notify::snmp::SnmpTrapSettings {
                target,
                version,
                user,
                auth,
                privacy,
                inform,
                base_oid,
            };
            let secret = mb_notify::snmp::SnmpSecret {
                community: community.map(|c| c.trim().to_string()),
                auth_pass,
                priv_pass,
            };
            mb_notify::snmp::validate(&mut settings, &secret)
                .map_err(crate::error::HubError::BadRequest)?;
            service::create_push_channel(
                &state,
                &p.caller,
                &name,
                "snmp_trap",
                serde_json::to_value(settings).unwrap_or_default(),
                Some(serde_json::to_string(&secret).unwrap_or_default()),
            )
            .await?
        }
    };
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn delete_channel(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::delete_channel(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_recipients(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<notify::Recipient>>> {
    Ok(Json(
        state.db.call(|c| Ok(notify::list_recipients(c)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateRecipient {
    name: String,
    email: String,
    #[serde(default = "default_role")]
    role: Role,
}

fn default_role() -> Role {
    Role::Operator
}

pub async fn create_recipient(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<CreateRecipient>,
) -> HubResult<(StatusCode, Json<notify::Recipient>)> {
    let r = service::create_recipient(&state, &p.caller, &req.name, &req.email, req.role).await?;
    Ok((StatusCode::CREATED, Json(r)))
}

pub async fn delete_recipient(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::delete_recipient(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_routes(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<notify::Route>>> {
    Ok(Json(state.db.call(|c| Ok(notify::list_routes(c)?)).await?))
}

#[derive(Debug, Deserialize)]
pub struct CreateRoute {
    event_pattern: String,
    #[serde(default = "default_severity")]
    min_severity: String,
    channel_id: String,
    recipient_id: Option<String>,
}

fn default_severity() -> String {
    "info".into()
}

pub async fn create_route(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<CreateRoute>,
) -> HubResult<(StatusCode, Json<notify::Route>)> {
    let r = service::create_route(
        &state,
        &p.caller,
        &req.event_pattern,
        &req.min_severity,
        &req.channel_id,
        req.recipient_id.as_deref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(r)))
}

pub async fn delete_route(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::delete_route(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_deliveries(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<notify::Delivery>>> {
    let mut all = state
        .db
        .call(|c| Ok(notify::list_deliveries(c, 200)?))
        .await?;
    if !p.caller.role.allows(Permission::ManageNotifications) {
        for d in &mut all {
            d.last_error = d.last_error.as_deref().map(notify::scrub_urls);
        }
    }
    Ok(Json(all))
}

pub async fn list_users(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<crate::users::User>>> {
    Ok(Json(service::list_users(&state, &p.caller).await?))
}

#[derive(Debug, Deserialize)]
pub struct CreateUser {
    username: String,
    password: String,
    role: Role,
}

pub async fn create_user(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<CreateUser>,
) -> HubResult<(StatusCode, Json<crate::users::User>)> {
    let u = service::create_user(
        &state,
        &p.caller,
        req.username.trim(),
        &req.password,
        req.role,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(u)))
}

pub async fn disable_user(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::set_user_disabled(&state, &p.caller, &id, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn enable_user(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::set_user_disabled(&state, &p.caller, &id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Uniform 404 for unknown API paths.
pub async fn not_found() -> Response {
    HubError::NotFound.into_response()
}

// ------------------------------------------------------------- vault settings

#[derive(Debug, Deserialize)]
pub struct VaultModeRequest {
    mode: String,
}

pub async fn vault_mode(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<VaultModeRequest>,
) -> HubResult<StatusCode> {
    let mode = VaultMode::parse(&req.mode)
        .ok_or_else(|| HubError::BadRequest("unknown vault mode".into()))?;
    service::vault_set_mode(&state, &p.caller, mode).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Current and new value of a password or passphrase: no `Debug`, so it
/// cannot end up in a log.
#[allow(missing_debug_implementations)]
#[derive(Deserialize)]
pub struct ChangeSecret {
    current: String,
    new: String,
}

pub async fn vault_passphrase(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<ChangeSecret>,
) -> HubResult<StatusCode> {
    service::vault_change_passphrase(&state, &p.caller, &req.current, &req.new).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------- my account

/// Changes the caller's password; their sessions end, so sign in again.
pub async fn account_password(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<ChangeSecret>,
) -> HubResult<StatusCode> {
    service::change_password(&state, &p.caller, &req.current, &req.new).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Starts two-factor enrolment: the secret to add to an authenticator app,
/// and a sealed copy to send back with the first code.
pub async fn totp_start(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<serde_json::Value>> {
    let (secret, sealed) = service::totp_begin(&state, &p.caller.user)?;
    let account = format!("{}@{}", p.caller.user.username, state.site_name());
    let uri = totp::otpauth_uri("MagpieBox", &account, &secret);
    let qr = crate::disks::label::qr_svg(&uri)?;
    Ok(Json(serde_json::json!({
        "secret": totp::secret_base32(&secret),
        "uri": uri,
        "qr_svg": qr,
        "sealed": sealed,
    })))
}

#[allow(missing_debug_implementations)]
#[derive(Deserialize)]
pub struct TotpConfirm {
    sealed: String,
    code: String,
}

pub async fn totp_confirm(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<TotpConfirm>,
) -> HubResult<StatusCode> {
    service::totp_confirm(&state, &p.caller, &req.sealed, &req.code).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[allow(missing_debug_implementations)]
#[derive(Deserialize)]
pub struct KitRequest {
    password: String,
    code: String,
}

/// `POST /api/v1/recovery-kit`: every repository's location and password,
/// after the caller's password and two-factor code. Never cached.
pub async fn recovery_kit(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<KitRequest>,
) -> HubResult<impl axum::response::IntoResponse> {
    let kit = crate::recovery::export(&state, &p.caller, &req.password, &req.code).await?;
    Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(kit)))
}

#[allow(missing_debug_implementations)]
#[derive(Deserialize)]
pub struct TotpDisable {
    password: String,
    /// A current code from the authenticator app (F-009).
    #[serde(default)]
    code: String,
}

pub async fn totp_disable(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<TotpDisable>,
) -> HubResult<StatusCode> {
    service::totp_disable(&state, &p.caller, &req.password, &req.code).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_tokens(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<users::ApiToken>>> {
    let uid = p.caller.user.id.clone();
    Ok(Json(
        state
            .db
            .call(move |c| Ok(users::list_tokens(c, &uid)?))
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateToken {
    name: String,
    role: Role,
    expires_days: Option<u32>,
}

/// The secret is in the response once and never again.
pub async fn create_token(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<CreateToken>,
) -> HubResult<(StatusCode, Json<serde_json::Value>)> {
    if req.expires_days.is_some_and(|d| !(1..=3650).contains(&d)) {
        return Err(HubError::BadRequest("expiry must be 1-3650 days".into()));
    }
    let (secret, t) =
        service::create_api_token(&state, &p.caller, &req.name, req.role, req.expires_days).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "secret": secret, "token": t })),
    ))
}

pub async fn revoke_token(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    service::revoke_api_token(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct SiteNameReq {
    pub name: String,
}

/// `PUT /api/v1/settings/site`: rename this site (admin; audited).
/// The programs the hub runs and whether each is installed.
pub async fn system_tools(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<crate::tools::Status>> {
    Ok(Json(crate::tools::status(&state, &p.caller)?))
}

/// SNMP polling through the machine's snmpd (Settings > Monitoring).
pub async fn snmp_polling(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<crate::snmp_agent::Status>> {
    Ok(Json(crate::snmp_agent::status(&state, &p.caller)?))
}

pub async fn set_snmp_polling(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(r): Json<crate::snmp_agent::Request>,
) -> HubResult<Json<crate::snmp_agent::Status>> {
    Ok(Json(crate::snmp_agent::set(&state, &p.caller, r).await?))
}

pub async fn set_site_name(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(r): Json<SiteNameReq>,
) -> HubResult<Json<serde_json::Value>> {
    let name = crate::site::rename(&state, &p.caller, &r.name).await?;
    Ok(Json(serde_json::json!({ "site_name": name })))
}
