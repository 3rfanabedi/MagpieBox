//! Chat apps and incident tools, through their incoming webhooks: Slack
//! (and Mattermost, Rocket.Chat), Discord, Microsoft Teams (Workflows),
//! Google Chat, and PagerDuty (Events API v2). The webhook address, or
//! PagerDuty's routing key, is the secret and lives in the vault.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    Notification, SendError,
    push::{answer, client},
};

/// The chat formats, by channel kind.
pub const KINDS: [&str; 5] = ["slack", "discord", "teams", "google_chat", "pagerduty"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PagerDutySettings {
    /// Default `https://events.pagerduty.com/v2/enqueue` (EU accounts:
    /// `https://events.eu.pagerduty.com/v2/enqueue`).
    #[serde(default)]
    pub api_url: Option<String>,
}

const PAGERDUTY: &str = "https://events.pagerduty.com/v2/enqueue";

fn label(severity: &str) -> &'static str {
    match severity {
        "critical" => "CRITICAL",
        "warning" => "WARNING",
        _ => "INFO",
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    }
}

/// Slack's and Discord's markup characters, so a disk or job name cannot
/// format the message or mention people.
fn plain(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('@', "@\u{200b}")
}

/// The JSON body each service expects.
pub fn body(kind: &str, n: &Notification, routing_key: Option<&str>) -> serde_json::Value {
    let head = format!("[{}] {}", label(&n.severity), n.title);
    match kind {
        "slack" => json!({
            "text": format!("*{}*\n{}\n_{} · {}_", plain(&head), plain(&cut(&n.body, 3000)), plain(&n.site), n.occurred_at),
        }),
        "discord" => json!({
            "content": "",
            "allowed_mentions": { "parse": [] },
            "embeds": [{
                "title": cut(&head, 256),
                "description": cut(&n.body, 4000),
                "color": match n.severity.as_str() { "critical" => 0xD32F2F, "warning" => 0xF9A825, _ => 0x1E88E5 },
                "footer": { "text": cut(&format!("{} · {}", n.site, n.event_type), 2048) },
                "timestamp": n.occurred_at,
            }],
        }),
        "teams" => json!({
            "type": "message",
            "attachments": [{
                "contentType": "application/vnd.microsoft.card.adaptive",
                "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                    "type": "AdaptiveCard",
                    "version": "1.4",
                    "body": [
                        { "type": "TextBlock", "text": head, "weight": "Bolder", "size": "Medium", "wrap": true,
                          "color": match n.severity.as_str() { "critical" => "Attention", "warning" => "Warning", _ => "Default" } },
                        { "type": "TextBlock", "text": cut(&n.body, 3000), "wrap": true },
                        { "type": "FactSet", "facts": [
                            { "title": "Hub", "value": n.site },
                            { "title": "Event", "value": n.event_type },
                            { "title": "Time", "value": n.occurred_at },
                        ] },
                    ],
                },
            }],
        }),
        "google_chat" => json!({
            "text": format!("*{}*\n{}\n_{} · {}_", head, cut(&n.body, 3000), n.site, n.occurred_at),
        }),
        // PagerDuty Events v2: one alert per subject (the job, disk or
        // destination the event is about), so repeats group together.
        _ => {
            let subject = [
                "source_id",
                "destination_id",
                "disk_id",
                "job_id",
                "peer_id",
            ]
            .iter()
            .find_map(|k| n.payload.get(*k).and_then(|v| v.as_str()))
            .unwrap_or("hub");
            json!({
                "routing_key": routing_key.unwrap_or(""),
                "event_action": "trigger",
                "dedup_key": cut(&format!("magpiebox:{}:{}:{}", n.site, n.event_type, subject), 255),
                "payload": {
                    "summary": cut(&format!("{} ({})", n.title, n.site), 1024),
                    "source": n.site,
                    "severity": match n.severity.as_str() { "critical" => "critical", "warning" => "warning", _ => "info" },
                    "timestamp": n.occurred_at,
                    "component": "magpiebox",
                    "group": n.event_type,
                    "class": n.event_type,
                    "custom_details": { "body": n.body, "event_seq": n.seq, "details": n.payload },
                },
            })
        }
    }
}

/// Send one notification. `secret` is the webhook address (chat apps) or
/// the routing key (PagerDuty).
pub async fn send(
    kind: &str,
    secret: &str,
    pagerduty: &PagerDutySettings,
    n: &Notification,
    timeout: Duration,
) -> Result<(), SendError> {
    let (url, b) = if kind == "pagerduty" {
        (
            pagerduty
                .api_url
                .clone()
                .unwrap_or_else(|| PAGERDUTY.into()),
            body(kind, n, Some(secret)),
        )
    } else {
        (secret.to_string(), body(kind, n, None))
    };
    let what = match kind {
        "slack" => "Slack",
        "discord" => "Discord",
        "teams" => "Teams",
        "google_chat" => "Google Chat",
        _ => "PagerDuty",
    };
    answer(what, client(timeout)?.post(url).json(&b).send().await).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n() -> Notification {
        Notification {
            delivery_id: "d1".into(),
            seq: 7,
            event_type: "job.failed".into(),
            severity: "critical".into(),
            site: "home".into(),
            occurred_at: "2026-12-24T10:00:00Z".into(),
            title: "Backup of <photos> failed".into(),
            body: "@channel disk full".into(),
            payload: json!({ "source_id": "s1" }),
        }
    }

    #[test]
    fn each_format_carries_the_event_and_cannot_mention_or_format() {
        let s = body("slack", &n(), None);
        let t = s["text"].as_str().unwrap();
        assert!(
            t.contains("[CRITICAL] Backup of &lt;photos&gt; failed")
                && t.contains("@\u{200b}channel"),
            "{t}"
        );
        let d = body("discord", &n(), None);
        assert_eq!(d["allowed_mentions"]["parse"], json!([]));
        assert_eq!(d["embeds"][0]["color"], 0xD32F2F);
        let m = body("teams", &n(), None);
        assert_eq!(m["attachments"][0]["content"]["type"], "AdaptiveCard");
        assert_eq!(
            m["attachments"][0]["content"]["body"][0]["color"],
            "Attention"
        );
        let g = body("google_chat", &n(), None);
        assert!(g["text"].as_str().unwrap().contains("disk full"));
        let p = body("pagerduty", &n(), Some("R0UT1NG"));
        assert_eq!(p["routing_key"], "R0UT1NG");
        assert_eq!(p["payload"]["severity"], "critical");
        assert_eq!(p["dedup_key"], "magpiebox:home:job.failed:s1");
    }
}
