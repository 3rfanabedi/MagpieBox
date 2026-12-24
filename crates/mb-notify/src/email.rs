//! Email over SMTP (plan B.8), via `lettre` with rustls.

use std::time::Duration;

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::authentication::Credentials,
};
use serde::{Deserialize, Serialize};

use crate::{Notification, SendError};

/// How the connection to the SMTP server is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// Implicit TLS, usually port 465.
    Tls,
    /// Plain connection upgraded with STARTTLS (required), usually port 587.
    StartTls,
    /// No encryption. Only for a relay on localhost or a trusted LAN.
    None,
}

/// Non-secret SMTP settings. The password lives in the hub vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub security: SmtpSecurity,
    pub username: Option<String>,
    pub from: String,
}

#[derive(Debug, Clone)]
pub struct EmailChannel {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    security: SmtpSecurity,
}

impl EmailChannel {
    pub fn new(
        settings: &SmtpSettings,
        password: Option<String>,
        timeout: Duration,
    ) -> Result<Self, SendError> {
        let builder = match settings.security {
            SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&settings.host),
            SmtpSecurity::StartTls => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&settings.host)
            }
            SmtpSecurity::None => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
                settings.host.clone(),
            )),
        }
        .map_err(|e| SendError::permanent(format!("smtp settings: {e}")))?;
        let mut builder = builder.port(settings.port).timeout(Some(timeout));
        if let Some(user) = &settings.username {
            builder =
                builder.credentials(Credentials::new(user.clone(), password.unwrap_or_default()));
        }
        let from = settings
            .from
            .parse::<Mailbox>()
            .map_err(|e| SendError::permanent(format!("invalid sender address: {e}")))?;
        Ok(EmailChannel {
            transport: builder.build(),
            from,
            security: settings.security,
        })
    }

    pub async fn send(&self, n: &Notification, to: &str) -> Result<(), SendError> {
        let to = to
            .parse::<Mailbox>()
            .map_err(|e| SendError::permanent(format!("invalid recipient address: {e}")))?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject(n))
            .header(ContentType::TEXT_PLAIN)
            .body(text_body(n))
            .map_err(|e| SendError::permanent(format!("build email: {e}")))?;
        match self.transport.send(message).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_permanent() => Err(SendError::permanent(format!("smtp: {e}"))),
            Err(e) => Err(SendError::retryable(format!(
                "smtp: {e}{}",
                tls_hint(&e.to_string(), self.security)
            ))),
        }
    }
}

/// A plain-language hint for the usual TLS mix-up: rustls reports a
/// plain-text greeting as "corrupt message of type InvalidContentType".
fn tls_hint(err: &str, security: SmtpSecurity) -> &'static str {
    if security == SmtpSecurity::Tls && err.contains("InvalidContentType") {
        ". The server answered without TLS: for port 587 or 25 choose STARTTLS, implicit TLS is usually port 465"
    } else {
        ""
    }
}

pub fn subject(n: &Notification) -> String {
    let tag = match n.severity.as_str() {
        "critical" => "[CRITICAL] ",
        "warning" => "[WARNING] ",
        _ => "",
    };
    format!("{tag}MagpieBox {}: {}", n.site, n.title)
}

pub fn text_body(n: &Notification) -> String {
    format!(
        "{}\n\nEvent: {}\nSeverity: {}\nSite: {}\nTime: {}\nSequence: {}\nDelivery: {}\n",
        n.body, n.event_type, n.severity, n.site, n.occurred_at, n.seq, n.delivery_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_on_a_starttls_port_gets_a_hint() {
        let e = "Connection error: received corrupt message of type InvalidContentType";
        assert!(tls_hint(e, SmtpSecurity::Tls).contains("STARTTLS"));
        assert_eq!(tls_hint(e, SmtpSecurity::StartTls), "");
        assert_eq!(tls_hint("timed out", SmtpSecurity::Tls), "");
    }

    fn n(severity: &str) -> Notification {
        Notification {
            delivery_id: "d1".into(),
            seq: 7,
            event_type: "system.test".into(),
            severity: severity.into(),
            site: "home".into(),
            occurred_at: "2026-10-25T12:00:00Z".into(),
            title: "Test event".into(),
            body: "Hello".into(),
            payload: serde_json::json!({}),
        }
    }

    #[test]
    fn subject_tags_severity() {
        assert_eq!(subject(&n("info")), "MagpieBox home: Test event");
        assert_eq!(
            subject(&n("critical")),
            "[CRITICAL] MagpieBox home: Test event"
        );
    }

    #[test]
    fn body_contains_event_details() {
        let b = text_body(&n("info"));
        assert!(b.starts_with("Hello\n"));
        assert!(b.contains("Event: system.test"));
        assert!(b.contains("Sequence: 7"));
    }

    #[test]
    fn invalid_sender_is_permanent_error() {
        let s = SmtpSettings {
            host: "localhost".into(),
            port: 25,
            security: SmtpSecurity::None,
            username: None,
            from: "not an address".into(),
        };
        let e = EmailChannel::new(&s, None, Duration::from_secs(5)).unwrap_err();
        assert!(!e.retryable);
    }
}
