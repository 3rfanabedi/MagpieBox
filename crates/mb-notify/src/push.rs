//! Push channels (Phase 8, owner 2026-11-03): ntfy, Gotify, Telegram and
//! WhatsApp (Meta's Cloud API, no third-party gateway).
//!
//! Each sends one notification as a short message: the title, the text,
//! and "site · severity". Their tokens come from the hub's vault; errors
//! never carry a request URL (Telegram's has the bot token in its path).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Notification, SendError};

pub(crate) fn client(timeout: Duration) -> Result<reqwest::Client, SendError> {
    crate::outbound::client_builder(timeout)
        .build()
        .map_err(|e| SendError::permanent(format!("http client: {e}")))
}

/// A POST to a typed-in address, after [`crate::outbound::check_url`].
pub(crate) fn post(timeout: Duration, url: &str) -> Result<reqwest::RequestBuilder, SendError> {
    crate::outbound::check_url(url).map_err(SendError::permanent)?;
    Ok(client(timeout)?.post(url))
}

/// The answer of a push service: retry on 5xx, 408 and 429.
pub(crate) async fn answer(
    what: &str,
    r: Result<reqwest::Response, reqwest::Error>,
) -> Result<(), SendError> {
    let r = r.map_err(|e| SendError::retryable(format!("{what}: {}", e.without_url())))?;
    let status = r.status();
    if status.is_success() {
        return Ok(());
    }
    let body: String = r
        .text()
        .await
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let msg = format!("{what} returned {status}: {body}");
    if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
        Err(SendError::retryable(msg))
    } else {
        Err(SendError::permanent(msg))
    }
}

fn text(n: &Notification) -> String {
    format!("{}\n\n{}\n\n{} · {}", n.title, n.body, n.site, n.severity)
}

// ------------------------------------------------------------------ ntfy

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NtfySettings {
    /// e.g. `https://ntfy.sh` or a self-hosted server.
    pub server: String,
    pub topic: String,
}

/// ntfy priorities: 5 urgent, 4 high, 3 default.
fn ntfy_priority(severity: &str) -> &'static str {
    match severity {
        "critical" => "5",
        "warning" => "4",
        _ => "3",
    }
}

pub async fn send_ntfy(
    s: &NtfySettings,
    token: Option<&str>,
    n: &Notification,
    timeout: Duration,
) -> Result<(), SendError> {
    let url = format!("{}/{}", s.server.trim_end_matches('/'), s.topic);
    let mut rq = post(timeout, &url)?
        .header("Title", n.title.replace(['\r', '\n'], " "))
        .header("Priority", ntfy_priority(&n.severity))
        .header(
            "Tags",
            if n.severity == "info" {
                "floppy_disk"
            } else {
                "warning"
            },
        )
        .body(format!("{}\n\n{} · {}", n.body, n.site, n.severity));
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        rq = rq.bearer_auth(t);
    }
    answer("ntfy", rq.send().await).await
}

// ------------------------------------------------------------------ Gotify

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GotifySettings {
    pub server: String,
}

/// Gotify priorities: 8 and up alert loudly on Android.
fn gotify_priority(severity: &str) -> u8 {
    match severity {
        "critical" => 8,
        "warning" => 5,
        _ => 2,
    }
}

pub async fn send_gotify(
    s: &GotifySettings,
    token: &str,
    n: &Notification,
    timeout: Duration,
) -> Result<(), SendError> {
    let url = format!("{}/message", s.server.trim_end_matches('/'));
    let rq = post(timeout, &url)?
        .header("X-Gotify-Key", token)
        .json(&serde_json::json!({
            "title": n.title,
            "message": format!("{}\n\n{} · {}", n.body, n.site, n.severity),
            "priority": gotify_priority(&n.severity),
        }));
    answer("gotify", rq.send().await).await
}

// ------------------------------------------------------------------ Telegram

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramSettings {
    /// A user, group or channel id (e.g. `-1001234567890`) or `@channel`.
    pub chat_id: String,
    /// Default `https://api.telegram.org` (tests point elsewhere).
    #[serde(default)]
    pub api_url: Option<String>,
}

pub async fn send_telegram(
    s: &TelegramSettings,
    bot_token: &str,
    n: &Notification,
    timeout: Duration,
) -> Result<(), SendError> {
    let base = s
        .api_url
        .as_deref()
        .unwrap_or("https://api.telegram.org")
        .trim_end_matches('/');
    let rq =
        post(timeout, &format!("{base}/bot{bot_token}/sendMessage"))?.json(&serde_json::json!({
            "chat_id": s.chat_id,
            "text": text(n),
            "disable_web_page_preview": true,
        }));
    answer("telegram", rq.send().await).await
}

// ------------------------------------------------------------------ WhatsApp

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappSettings {
    /// The WhatsApp Business phone number id (Meta's app dashboard).
    pub phone_number_id: String,
    /// Who receives it: the number in international form, digits only.
    pub to: String,
    /// An approved message template with two body variables:
    /// {{1}} the title, {{2}} the text. Meta requires a template for
    /// messages a business starts.
    pub template: String,
    /// The template's language, e.g. `en` or `en_US`.
    pub language: String,
    /// Default `https://graph.facebook.com/v21.0` (the Graph API version
    /// changes over time; tests point elsewhere).
    #[serde(default)]
    pub api_url: Option<String>,
}

/// WhatsApp template variables may not hold new lines or more than four
/// spaces in a row, and are limited in length.
fn template_text(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(max).collect()
}

pub async fn send_whatsapp(
    s: &WhatsappSettings,
    access_token: &str,
    n: &Notification,
    timeout: Duration,
) -> Result<(), SendError> {
    let base = s
        .api_url
        .as_deref()
        .unwrap_or("https://graph.facebook.com/v21.0")
        .trim_end_matches('/');
    let rq = post(timeout, &format!("{base}/{}/messages", s.phone_number_id))?
        .bearer_auth(access_token)
        .json(&serde_json::json!({
            "messaging_product": "whatsapp",
            "to": s.to,
            "type": "template",
            "template": {
                "name": s.template,
                "language": { "code": s.language },
                "components": [{
                    "type": "body",
                    "parameters": [
                        { "type": "text", "text": template_text(&n.title, 200) },
                        { "type": "text", "text": template_text(&format!("{} ({} · {})", n.body, n.site, n.severity), 900) },
                    ],
                }],
            },
        }));
    answer("whatsapp", rq.send().await).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities_and_template_text() {
        assert_eq!(ntfy_priority("critical"), "5");
        assert_eq!(gotify_priority("warning"), 5);
        assert_eq!(template_text("a\nb     c", 100), "a b c");
        assert_eq!(template_text("abcdef", 3), "abc");
    }
}
