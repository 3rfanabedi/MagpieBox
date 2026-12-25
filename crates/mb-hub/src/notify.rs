//! Notification channels, recipients, routes and the delivery dispatcher.
//!
//! Flow: an event is committed → the dispatcher wakes → *fan-out* creates one
//! `deliveries` row per matching route → *send* delivers due rows with retry
//! and backoff. Channel secrets (SMTP password, webhook signing secret) are in
//! the **ops** secret tier, so notifications work while the vault is locked.

use std::{sync::Arc, time::Duration};

use mb_core::{
    auth::Role,
    events::{EventPattern, EventType, Severity},
};
use mb_notify::{
    Notification, SendError,
    email::{EmailChannel, SmtpSettings},
    retry::RetryPolicy,
    webhook::WebhookChannel,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    db,
    error::{HubError, HubResult},
    events::{self, NewEvent},
    state::AppState,
    util,
    vault::Tier,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_POLL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub config: serde_json::Value,
    pub enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookSettings {
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Recipient {
    pub id: String,
    pub name: String,
    pub email: String,
    pub role: Role,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub id: String,
    pub event_pattern: String,
    pub min_severity: String,
    pub channel_id: String,
    pub channel_name: String,
    pub recipient_id: Option<String>,
    pub recipient_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: String,
    pub event_seq: i64,
    pub event_type: String,
    pub channel_name: String,
    pub recipient: Option<String>,
    pub status: String,
    pub attempts: i64,
    pub next_attempt_at: Option<String>,
    pub last_error: Option<String>,
    pub updated_at: String,
}

fn secret_name(channel_id: &str) -> String {
    format!("notify/channel/{channel_id}")
}

// ------------------------------------------------------------------ CRUD

pub fn validate_name(name: &str) -> HubResult<String> {
    let n = name.trim();
    if n.is_empty() || n.len() > 64 {
        return Err(HubError::BadRequest("name must be 1-64 characters".into()));
    }
    Ok(n.to_string())
}

pub fn validate_email_settings(s: &SmtpSettings) -> HubResult<()> {
    if s.host.trim().is_empty() || s.port == 0 {
        return Err(HubError::BadRequest(
            "SMTP host and port are required".into(),
        ));
    }
    if !s.from.contains('@') {
        return Err(HubError::BadRequest("sender address looks invalid".into()));
    }
    Ok(())
}

pub fn validate_webhook_settings(s: &WebhookSettings) -> HubResult<()> {
    let u = s.url.trim();
    if !(u.starts_with("https://") || u.starts_with("http://")) || u.len() > 2048 {
        return Err(HubError::BadRequest(
            "webhook URL must start with https:// or http://".into(),
        ));
    }
    Ok(())
}

fn http_url(what: &str, u: &str) -> HubResult<String> {
    let u = u.trim().trim_end_matches('/');
    if !(u.starts_with("https://") || u.starts_with("http://"))
        || u.len() > 2048
        || u.contains(char::is_whitespace)
    {
        return Err(HubError::BadRequest(format!(
            "{what} must start with https:// or http://"
        )));
    }
    Ok(u.to_string())
}

/// Check (and tidy) the settings of a push channel.
pub fn validate_push_settings(
    kind: &str,
    config: serde_json::Value,
    has_token: bool,
) -> HubResult<serde_json::Value> {
    use mb_notify::push::{GotifySettings, NtfySettings, TelegramSettings, WhatsappSettings};
    let bad = |e: serde_json::Error| HubError::BadRequest(format!("{kind} settings: {e}"));
    let need_token = |what: &str| -> HubResult<()> {
        if has_token {
            Ok(())
        } else {
            Err(HubError::BadRequest(format!("{kind} needs {what}")))
        }
    };
    let simple = |s: &str, what: &str| -> HubResult<()> {
        if s.is_empty()
            || s.len() > 200
            || !s
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_@.".contains(c))
        {
            Err(HubError::BadRequest(format!("{what} looks invalid")))
        } else {
            Ok(())
        }
    };
    let out = match kind {
        "ntfy" => {
            let mut s: NtfySettings = serde_json::from_value(config).map_err(bad)?;
            s.server = http_url("the ntfy server", &s.server)?;
            simple(s.topic.trim(), "the ntfy topic")?;
            s.topic = s.topic.trim().to_string();
            serde_json::to_value(s)
        }
        "gotify" => {
            let mut s: GotifySettings = serde_json::from_value(config).map_err(bad)?;
            s.server = http_url("the Gotify server", &s.server)?;
            need_token("an application token")?;
            serde_json::to_value(s)
        }
        "telegram" => {
            let mut s: TelegramSettings = serde_json::from_value(config).map_err(bad)?;
            s.chat_id = s.chat_id.trim().to_string();
            simple(&s.chat_id, "the chat id")?;
            if let Some(u) = &s.api_url {
                s.api_url = Some(http_url("the Telegram API address", u)?);
            }
            need_token("a bot token")?;
            serde_json::to_value(s)
        }
        "whatsapp" => {
            let mut s: WhatsappSettings = serde_json::from_value(config).map_err(bad)?;
            s.to = s.to.trim().trim_start_matches('+').to_string();
            if !(8..=15).contains(&s.to.len()) || !s.to.chars().all(|c| c.is_ascii_digit()) {
                return Err(HubError::BadRequest(
                    "the WhatsApp number: international form, digits only (e.g. 447700900123)"
                        .into(),
                ));
            }
            if s.phone_number_id.is_empty()
                || !s.phone_number_id.chars().all(|c| c.is_ascii_digit())
            {
                return Err(HubError::BadRequest(
                    "the phone number id is the number Meta shows, digits only".into(),
                ));
            }
            simple(&s.template, "the template name")?;
            simple(&s.language, "the template language")?;
            if let Some(u) = &s.api_url {
                s.api_url = Some(http_url("the Graph API address", u)?);
            }
            need_token("an access token")?;
            serde_json::to_value(s)
        }
        // Chat apps: the webhook address is the secret (it carries the
        // access token); only its host is kept in the clear.
        "slack" | "discord" | "teams" | "google_chat" => {
            need_token("its incoming-webhook address")?;
            Ok(config)
        }
        "pagerduty" => {
            let mut s: mb_notify::chat::PagerDutySettings =
                serde_json::from_value(config).map_err(bad)?;
            if let Some(u) = &s.api_url {
                s.api_url = Some(http_url("the PagerDuty events address", u)?);
            }
            need_token("an integration (routing) key")?;
            serde_json::to_value(s)
        }
        "snmp_trap" => {
            let s: mb_notify::snmp::SnmpTrapSettings =
                serde_json::from_value(config).map_err(bad)?;
            serde_json::to_value(s)
        }
        other => {
            return Err(HubError::BadRequest(format!(
                "unknown channel kind {other}"
            )));
        }
    };
    out.map_err(|e| HubError::Internal(e.into()))
}

/// A chat app's incoming-webhook address: https, or http to this machine
/// (a local relay). Returns it and its host (shown, audited).
pub fn chat_url(kind: &str, u: &str) -> HubResult<(String, String)> {
    let u = u.trim();
    let local = u.starts_with("http://127.0.0.1")
        || u.starts_with("http://localhost")
        || u.starts_with("http://[::1]");
    if !(u.starts_with("https://") || local) || u.len() > 2048 || u.contains(char::is_whitespace) {
        return Err(HubError::BadRequest(format!(
            "the {kind} webhook address must start with https://"
        )));
    }
    let host = u
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or("")
        .to_string();
    Ok((u.to_string(), host))
}

/// Where a push channel sends to, for the audit log (never a token).
pub fn push_target(kind: &str, config: &serde_json::Value) -> String {
    match kind {
        "ntfy" => format!(
            "{}/{}",
            config["server"].as_str().unwrap_or(""),
            config["topic"].as_str().unwrap_or("")
        ),
        "gotify" => config["server"].as_str().unwrap_or("").to_string(),
        "telegram" => format!("chat {}", config["chat_id"].as_str().unwrap_or("")),
        "slack" | "discord" | "teams" | "google_chat" => {
            config["host"].as_str().unwrap_or("").to_string()
        }
        "pagerduty" => config["api_url"]
            .as_str()
            .unwrap_or("events.pagerduty.com")
            .to_string(),
        "snmp_trap" => format!(
            "{} (SNMP {})",
            config["target"].as_str().unwrap_or(""),
            config["version"].as_str().unwrap_or("")
        ),
        "whatsapp" => format!(
            "+{} (template {})",
            config["to"].as_str().unwrap_or(""),
            config["template"].as_str().unwrap_or("")
        ),
        _ => String::new(),
    }
}

pub fn insert_channel(
    c: &Connection,
    name: &str,
    kind: &str,
    config: &serde_json::Value,
) -> HubResult<Channel> {
    let id = util::new_id();
    let now = util::now_str();
    let res = c.execute(
        "INSERT INTO notification_channels (id, name, kind, config, secret_name, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, name, kind, config.to_string(), secret_name(&id), now],
    );
    if let Err(rusqlite::Error::SqliteFailure(e, _)) = &res
        && e.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return Err(HubError::Conflict(format!(
            "a channel named {name:?} exists"
        )));
    }
    res?;
    Ok(Channel {
        id,
        name: name.to_string(),
        kind: kind.to_string(),
        config: config.clone(),
        enabled: true,
        created_at: now,
    })
}

pub fn list_channels(c: &Connection) -> rusqlite::Result<Vec<Channel>> {
    let mut stmt = c.prepare(
        "SELECT id, name, kind, config, enabled, created_at FROM notification_channels ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| {
        let cfg: String = r.get(3)?;
        Ok(Channel {
            id: r.get(0)?,
            name: r.get(1)?,
            kind: r.get(2)?,
            config: serde_json::from_str(&cfg).unwrap_or(serde_json::Value::Null),
            enabled: r.get::<_, i64>(4)? != 0,
            created_at: r.get(5)?,
        })
    })?;
    rows.collect()
}

/// What someone who may not manage channels sees (F-008): addresses keep
/// only their scheme, host and port (a webhook's path or query is often its
/// key), and an ntfy topic, which on public servers is the read key, is
/// hidden.
pub fn for_readers(mut ch: Channel) -> Channel {
    if let serde_json::Value::Object(m) = &mut ch.config {
        for (k, v) in m.iter_mut() {
            let Some(s) = v.as_str() else { continue };
            if k == "topic" {
                *v = serde_json::Value::String("(hidden)".into());
            } else if s.starts_with("http://") || s.starts_with("https://") {
                *v = serde_json::Value::String(mb_notify::outbound::redact_url(s));
            }
        }
    }
    ch
}

/// Error texts with every address cut down to scheme, host and port (texts
/// stored before 1.2.1 could repeat a full URL).
pub fn scrub_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = ["http://", "https://"]
        .iter()
        .filter_map(|p| rest.find(p))
        .min()
    {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        // An address ends at a space, a quote or a closing bracket.
        let end = tail
            .find(|c: char| c.is_whitespace() || "\"'<>()[]{}".contains(c))
            .unwrap_or(tail.len());
        out.push_str(&mb_notify::outbound::redact_url(&tail[..end]));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

pub fn get_channel(c: &Connection, id: &str) -> rusqlite::Result<Option<Channel>> {
    Ok(list_channels(c)?.into_iter().find(|ch| ch.id == id))
}

pub fn delete_channel(c: &Connection, id: &str) -> HubResult<String> {
    let name: Option<String> = c
        .query_row(
            "SELECT name FROM notification_channels WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let name = name.ok_or(HubError::NotFound)?;
    c.execute("DELETE FROM notification_channels WHERE id = ?1", [id])?;
    c.execute("DELETE FROM secrets WHERE name = ?1", [secret_name(id)])?;
    Ok(name)
}

pub fn insert_recipient(
    c: &Connection,
    site_id: &str,
    name: &str,
    email: &str,
    role: Role,
) -> HubResult<Recipient> {
    let name = validate_name(name)?;
    let email = email.trim();
    if !email.contains('@') || email.len() > 254 {
        return Err(HubError::BadRequest("email address looks invalid".into()));
    }
    let id = util::new_id();
    let now = util::now_str();
    c.execute(
        "INSERT INTO recipients (id, name, email, role, site_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, name, email, role.as_str(), site_id, now],
    )?;
    Ok(Recipient {
        id,
        name,
        email: email.to_string(),
        role,
        created_at: now,
    })
}

pub fn list_recipients(c: &Connection) -> rusqlite::Result<Vec<Recipient>> {
    let mut stmt =
        c.prepare("SELECT id, name, email, role, created_at FROM recipients ORDER BY name")?;
    let rows = stmt.query_map([], |r| {
        let role: String = r.get(3)?;
        Ok(Recipient {
            id: r.get(0)?,
            name: r.get(1)?,
            email: r.get(2)?,
            role: Role::parse(&role).unwrap_or(Role::Viewer),
            created_at: r.get(4)?,
        })
    })?;
    rows.collect()
}

pub fn delete_recipient(c: &Connection, id: &str) -> HubResult<String> {
    let name: Option<String> = c
        .query_row("SELECT name FROM recipients WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let name = name.ok_or(HubError::NotFound)?;
    c.execute("DELETE FROM recipients WHERE id = ?1", [id])?;
    Ok(name)
}

pub fn insert_route(
    c: &Connection,
    pattern: &str,
    min_severity: &str,
    channel_id: &str,
    recipient_id: Option<&str>,
) -> HubResult<Route> {
    let pattern =
        EventPattern::parse(pattern.trim()).map_err(|e| HubError::BadRequest(e.to_string()))?;
    let sev = Severity::parse(min_severity)
        .ok_or_else(|| HubError::BadRequest("severity must be info, warning or critical".into()))?;
    let channel = get_channel(c, channel_id)?
        .ok_or_else(|| HubError::BadRequest("unknown channel".into()))?;
    let recipient_id = recipient_id.filter(|r| !r.is_empty());
    match (channel.kind.as_str(), recipient_id) {
        ("email", None) => {
            return Err(HubError::BadRequest(
                "an email route needs a recipient".into(),
            ));
        }
        (k, Some(_)) if k != "email" => {
            return Err(HubError::BadRequest(format!(
                "a {k} route has no recipient: the channel sends to its own target"
            )));
        }
        _ => {}
    }
    if let Some(rid) = recipient_id
        && !list_recipients(c)?.iter().any(|r| r.id == rid)
    {
        return Err(HubError::BadRequest("unknown recipient".into()));
    }
    let id = util::new_id();
    c.execute(
        "INSERT INTO routes (id, event_pattern, min_severity, channel_id, recipient_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id,
            pattern.as_str(),
            sev.as_str(),
            channel_id,
            recipient_id,
            util::now_str()
        ],
    )?;
    list_routes(c)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or(HubError::NotFound)
}

pub fn list_routes(c: &Connection) -> rusqlite::Result<Vec<Route>> {
    let mut stmt = c.prepare(
        "SELECT r.id, r.event_pattern, r.min_severity, r.channel_id, ch.name, r.recipient_id, rc.name
         FROM routes r
         JOIN notification_channels ch ON ch.id = r.channel_id
         LEFT JOIN recipients rc ON rc.id = r.recipient_id
         ORDER BY ch.name, r.event_pattern",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Route {
            id: r.get(0)?,
            event_pattern: r.get(1)?,
            min_severity: r.get(2)?,
            channel_id: r.get(3)?,
            channel_name: r.get(4)?,
            recipient_id: r.get(5)?,
            recipient_name: r.get(6)?,
        })
    })?;
    rows.collect()
}

pub fn delete_route(c: &Connection, id: &str) -> HubResult<()> {
    if c.execute("DELETE FROM routes WHERE id = ?1", [id])? == 0 {
        return Err(HubError::NotFound);
    }
    Ok(())
}

pub fn list_deliveries(c: &Connection, limit: u32) -> rusqlite::Result<Vec<Delivery>> {
    let mut stmt = c.prepare(
        "SELECT d.id, d.event_seq, e.type, COALESCE(ch.name, '(deleted)'), d.recipient, d.status,
                d.attempts, d.next_attempt_at, d.last_error, d.updated_at
         FROM deliveries d
         JOIN events e ON e.seq = d.event_seq
         LEFT JOIN notification_channels ch ON ch.id = d.channel_id
         ORDER BY d.created_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit], |r| {
        Ok(Delivery {
            id: r.get(0)?,
            event_seq: r.get(1)?,
            event_type: r.get(2)?,
            channel_name: r.get(3)?,
            recipient: r.get(4)?,
            status: r.get(5)?,
            attempts: r.get(6)?,
            next_attempt_at: r.get(7)?,
            last_error: r.get(8)?,
            updated_at: r.get(9)?,
        })
    })?;
    rows.collect()
}

// ------------------------------------------------------------ dispatcher

/// Create delivery rows for events after the cursor. Returns rows created.
pub fn fan_out(c: &mut Connection) -> rusqlite::Result<usize> {
    let tx = c.transaction()?;
    let cursor: i64 = match db::get_setting(&tx, "notify_cursor")? {
        Some(v) => v.parse().unwrap_or(0),
        None => 0,
    };
    let evs = events::list_since(&tx, cursor, 500)?;
    let Some(last) = evs.last().map(|e| e.seq) else {
        return Ok(0);
    };
    let routes: Vec<(String, EventPattern, Severity, String, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT r.id, r.event_pattern, r.min_severity, r.channel_id, rc.email
             FROM routes r
             JOIN notification_channels ch ON ch.id = r.channel_id AND ch.enabled = 1
             LEFT JOIN recipients rc ON rc.id = r.recipient_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        rows.filter_map(|r| r.ok())
            .filter_map(|(id, p, s, ch, email)| {
                Some((
                    id,
                    EventPattern::parse(&p).ok()?,
                    Severity::parse(&s)?,
                    ch,
                    email,
                ))
            })
            .collect()
    };
    let now = util::now_str();
    let mut created = 0;
    for ev in &evs {
        let sev = Severity::parse(&ev.severity).unwrap_or(Severity::Info);
        // Overlapping routes to the same channel and recipient send once.
        let mut sent_to = std::collections::HashSet::new();
        for (route_id, pattern, min, channel_id, email) in &routes {
            if pattern.matches(&ev.event_type)
                && sev >= *min
                && sent_to.insert((channel_id.as_str(), email.as_deref()))
            {
                created += tx.execute(
                    "INSERT INTO deliveries (id, event_seq, route_id, channel_id, recipient, status,
                                             attempts, next_attempt_at, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?6, ?6)
                     ON CONFLICT(event_seq, route_id) DO NOTHING",
                    params![util::new_id(), ev.seq, route_id, channel_id, email, now],
                )?;
            }
        }
    }
    db::set_setting(&tx, "notify_cursor", &last.to_string())?;
    tx.commit()?;
    Ok(created)
}

#[derive(Debug, Clone)]
struct Due {
    id: String,
    attempts: u32,
    recipient: Option<String>,
    channel: Channel,
    event: events::StoredEvent,
}

fn due_deliveries(c: &Connection, limit: u32) -> rusqlite::Result<Vec<Due>> {
    let mut stmt = c.prepare(
        "SELECT d.id, d.attempts, d.recipient, d.channel_id, d.event_seq FROM deliveries d
         WHERE d.status = 'pending' AND d.next_attempt_at <= ?1
         ORDER BY d.next_attempt_at LIMIT ?2",
    )?;
    let rows: Vec<(String, i64, Option<String>, String, i64)> = stmt
        .query_map(params![util::now_str(), limit], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, attempts, recipient, channel_id, seq) in rows {
        let channel = get_channel(c, &channel_id)?;
        let event = events::list_since(c, seq - 1, 1)?.into_iter().next();
        match (channel, event) {
            (Some(channel), Some(event)) if event.seq == seq => out.push(Due {
                id,
                attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                recipient,
                channel,
                event,
            }),
            _ => {
                c.execute(
                    "UPDATE deliveries SET status = 'failed', last_error = 'channel or event deleted',
                     updated_at = ?2 WHERE id = ?1",
                    params![id, util::now_str()],
                )?;
            }
        }
    }
    Ok(out)
}

async fn send_one(state: &Arc<AppState>, d: &Due) -> Result<(), SendError> {
    let site_name = state.cfg.site.name.clone();
    let n = Notification {
        delivery_id: d.id.clone(),
        seq: d.event.seq,
        event_type: d.event.event_type.clone(),
        severity: d.event.severity.clone(),
        site: site_name,
        occurred_at: d.event.created_at.clone(),
        title: d.event.title.clone(),
        body: d.event.body.clone(),
        payload: d.event.payload.clone(),
    };
    let secret_key = secret_name(&d.channel.id);
    let secret = state
        .blocking(move |s| s.vault.get_secret(Tier::Ops, &secret_key))
        .await
        .map_err(|e| SendError::retryable(format!("read channel secret: {e}")))?;
    match d.channel.kind.as_str() {
        "email" => {
            let settings: SmtpSettings = serde_json::from_value(d.channel.config.clone())
                .map_err(|e| SendError::permanent(format!("channel config: {e}")))?;
            let password = secret.map(|s| String::from_utf8_lossy(&s).into_owned());
            let to = d
                .recipient
                .as_deref()
                .ok_or_else(|| SendError::permanent("email delivery without recipient"))?;
            EmailChannel::new(&settings, password, SEND_TIMEOUT)?
                .send(&n, to)
                .await
        }
        "webhook" => {
            let settings: WebhookSettings = serde_json::from_value(d.channel.config.clone())
                .map_err(|e| SendError::permanent(format!("channel config: {e}")))?;
            let secret = secret.ok_or_else(|| SendError::permanent("webhook secret missing"))?;
            WebhookChannel::new(settings.url, secret.to_vec(), SEND_TIMEOUT)?
                .send(&n, util::now().unix_timestamp())
                .await
        }
        kind @ ("ntfy" | "gotify" | "telegram" | "whatsapp") => {
            use mb_notify::push;
            let cfg = d.channel.config.clone();
            let bad = |e: serde_json::Error| SendError::permanent(format!("channel config: {e}"));
            let token = secret.map(|s| String::from_utf8_lossy(&s).into_owned());
            let need = || {
                token
                    .clone()
                    .ok_or_else(|| SendError::permanent(format!("{kind} token missing")))
            };
            match kind {
                "ntfy" => {
                    let s: push::NtfySettings = serde_json::from_value(cfg).map_err(bad)?;
                    push::send_ntfy(&s, token.as_deref(), &n, SEND_TIMEOUT).await
                }
                "gotify" => {
                    let s: push::GotifySettings = serde_json::from_value(cfg).map_err(bad)?;
                    push::send_gotify(&s, &need()?, &n, SEND_TIMEOUT).await
                }
                "telegram" => {
                    let s: push::TelegramSettings = serde_json::from_value(cfg).map_err(bad)?;
                    push::send_telegram(&s, &need()?, &n, SEND_TIMEOUT).await
                }
                _ => {
                    let s: push::WhatsappSettings = serde_json::from_value(cfg).map_err(bad)?;
                    push::send_whatsapp(&s, &need()?, &n, SEND_TIMEOUT).await
                }
            }
        }
        kind @ ("slack" | "discord" | "teams" | "google_chat" | "pagerduty") => {
            let secret = secret
                .map(|s| String::from_utf8_lossy(&s).into_owned())
                .ok_or_else(|| SendError::permanent(format!("{kind} address or key missing")))?;
            let pd: mb_notify::chat::PagerDutySettings = if kind == "pagerduty" {
                serde_json::from_value(d.channel.config.clone())
                    .map_err(|e| SendError::permanent(format!("channel config: {e}")))?
            } else {
                Default::default()
            };
            mb_notify::chat::send(kind, &secret, &pd, &n, SEND_TIMEOUT).await
        }
        "snmp_trap" => {
            let s: mb_notify::snmp::SnmpTrapSettings =
                serde_json::from_value(d.channel.config.clone())
                    .map_err(|e| SendError::permanent(format!("channel config: {e}")))?;
            let sec: mb_notify::snmp::SnmpSecret = secret
                .and_then(|b| serde_json::from_slice(&b).ok())
                .ok_or_else(|| SendError::permanent("SNMP community or passphrases missing"))?;
            // tmpfs next to the connections' run folder (/run/magpiebox):
            // the one-run snmp.conf with the passphrases never hits a disk.
            let work = state.cfg.connections.run_dir.with_file_name("snmp");
            mb_notify::snmp::send(
                &s,
                &sec,
                &n,
                state.cfg.metrics.snmptrap.as_deref(),
                &work,
                SEND_TIMEOUT,
            )
            .await
        }
        other => Err(SendError::permanent(format!(
            "unknown channel kind {other}"
        ))),
    }
}

/// Deliver due rows once. Returns how many were attempted.
pub async fn send_due(state: &Arc<AppState>, policy: RetryPolicy) -> HubResult<usize> {
    let due = state.db.call(|c| Ok(due_deliveries(c, 20)?)).await?;
    let n = due.len();
    for d in due {
        let result = send_one(state, &d).await;
        let attempts = d.attempts + 1;
        let (status, next, err) = match &result {
            Ok(()) => ("sent", None, None),
            Err(e) if e.retryable => match policy.delay_before(attempts + 1) {
                Some(delay) => (
                    "pending",
                    Some(util::rfc3339(
                        util::now() + time::Duration::try_from(delay).unwrap_or_default(),
                    )),
                    Some(e.message.clone()),
                ),
                None => ("gave_up", None, Some(e.message.clone())),
            },
            Err(e) => ("failed", None, Some(e.message.clone())),
        };
        match &result {
            Ok(()) => {
                tracing::info!(delivery = %d.id, channel = %d.channel.name, "notification sent")
            }
            Err(e) => tracing::warn!(delivery = %d.id, channel = %d.channel.name,
                                     status, error = %e.message, "notification delivery failed"),
        }
        let final_failure = matches!(status, "failed" | "gave_up");
        let ev_type = d.event.event_type.clone();
        let channel_name = d.channel.name.clone();
        let id = d.id.clone();
        state
            .write(move |tx| {
                tx.conn.execute(
                    "UPDATE deliveries SET status = ?2, attempts = ?3, next_attempt_at = ?4,
                       last_error = ?5, updated_at = ?6 WHERE id = ?1",
                    params![id, status, attempts, next, err, util::now_str()],
                )?;
                // Undeliverable notifications raise system.error (plan B.8),
                // except for system.error itself to avoid loops.
                if final_failure && ev_type != EventType::SystemError.as_str() {
                    tx.emit(
                        NewEvent::new(
                            EventType::SystemError,
                            "Notification could not be delivered",
                            format!(
                                "Delivery of {ev_type} via channel {channel_name:?} failed: {}",
                                err.as_deref().unwrap_or("unknown error")
                            ),
                        )
                        .with_payload(serde_json::json!({ "delivery_id": id })),
                    )?;
                }
                Ok(())
            })
            .await?;
    }
    Ok(n)
}

/// Background loop. Runs until the process exits.
pub async fn run_dispatcher(state: Arc<AppState>) {
    let policy = RetryPolicy::default();
    loop {
        if let Err(e) = state.db.call(|c| Ok(fan_out(c)?)).await {
            tracing::error!(error = %e, "notification fan-out failed");
        }
        match send_due(&state, policy).await {
            Ok(n) if n > 0 => continue,
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "notification send failed"),
        }
        tokio::select! {
            _ = state.bus.dispatcher.notified() => {}
            _ = tokio::time::sleep(IDLE_POLL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn fan_out_matches_patterns_and_severity_once() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let wh = insert_channel(
                c,
                "hook",
                "webhook",
                &serde_json::json!({"url": "https://x"}),
            )
            .unwrap();
            let em = insert_channel(c, "mail", "email", &serde_json::json!({})).unwrap();
            let r = insert_recipient(c, "site", "Ops", "ops@example.org", Role::Admin).unwrap();
            insert_route(c, "*", "info", &wh.id, None).unwrap();
            insert_route(c, "system.*", "critical", &em.id, Some(&r.id)).unwrap();
            assert!(
                insert_route(c, "*", "info", &em.id, None).is_err(),
                "email needs recipient"
            );
            assert!(insert_route(c, "*", "info", &wh.id, Some(&r.id)).is_err());
            assert!(insert_route(c, "bad pattern", "info", &wh.id, None).is_err());

            events::insert(c, "site", &NewEvent::new(EventType::SystemTest, "t", "b"))?;
            events::insert(c, "site", &NewEvent::new(EventType::SystemError, "e", "b"))?;
            assert_eq!(fan_out(c)?, 3, "webhook x2 + email for the critical one");
            assert_eq!(fan_out(c)?, 0, "cursor advanced, nothing duplicated");
            let ds = list_deliveries(c, 10)?;
            assert_eq!(
                ds.iter()
                    .filter(|d| d.recipient.as_deref() == Some("ops@example.org"))
                    .count(),
                1
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn readers_see_hosts_only() {
        let ch = Channel {
            id: "1".into(),
            name: "n".into(),
            kind: "webhook".into(),
            config: serde_json::json!({ "url": "https://hooks.example.org/T1/secret?k=v", "topic": "my-topic", "chat_id": 5 }),
            enabled: true,
            created_at: String::new(),
        };
        let r = for_readers(ch);
        assert_eq!(r.config["url"], "https://hooks.example.org/…");
        assert_eq!(r.config["topic"], "(hidden)");
        assert_eq!(r.config["chat_id"], 5);
        assert_eq!(
            scrub_urls(
                "error sending request for url (https://h.example.org/x?k=SECRET): timed out"
            ),
            "error sending request for url (https://h.example.org/…): timed out"
        );
    }

    #[test]
    fn overlapping_routes_send_one_message() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let em = insert_channel(c, "mail", "email", &serde_json::json!({})).unwrap();
            let a = insert_recipient(c, "site", "A", "a@example.org", Role::Admin).unwrap();
            let b = insert_recipient(c, "site", "B", "b@example.org", Role::Admin).unwrap();
            for sev in ["info", "warning", "critical"] {
                insert_route(c, "*", sev, &em.id, Some(&a.id)).unwrap();
            }
            insert_route(c, "system.*", "info", &em.id, Some(&b.id)).unwrap();
            events::insert(c, "site", &NewEvent::new(EventType::SystemError, "e", "b"))?;
            assert_eq!(fan_out(c)?, 2, "one for A despite three routes, one for B");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_channel_removes_routes_and_secret() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let wh = insert_channel(c, "hook", "webhook", &serde_json::json!({"url": "https://x"})).unwrap();
            insert_route(c, "*", "info", &wh.id, None).unwrap();
            c.execute(
                "INSERT INTO secrets (name, tier, nonce, ciphertext, updated_at) VALUES (?1, 'ops', x'00', x'00', 't')",
                [secret_name(&wh.id)],
            )?;
            delete_channel(c, &wh.id).unwrap();
            assert!(list_routes(c)?.is_empty());
            let n: i64 = c.query_row("SELECT COUNT(*) FROM secrets", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }
}
