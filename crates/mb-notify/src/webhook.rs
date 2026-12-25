//! Signed JSON webhooks (plan B.8).
//!
//! Each request carries `X-MB-Signature: t=<unix seconds>,v1=<hex>` where
//! `v1 = HMAC-SHA256(secret, "<t>.<raw body>")`. Receivers recompute it and
//! reject old timestamps to stop replays. `X-MB-Event`, `X-MB-Delivery` and
//! `X-MB-Seq` are informational.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{Notification, SendError};

pub const SIGNATURE_HEADER: &str = "X-MB-Signature";

/// Compute the signature header value for `body` sent at `timestamp`.
pub fn sign(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    format!(
        "t={timestamp},v1={}",
        hex::encode(mac(secret, timestamp, body))
    )
}

/// Verify a signature header. `now` and `tolerance` bound the timestamp.
pub fn verify(secret: &[u8], header: &str, body: &[u8], now: i64, tolerance: Duration) -> bool {
    let mut ts = None;
    let mut sig = None;
    for part in header.split(',') {
        match part.split_once('=') {
            Some(("t", v)) => ts = v.parse::<i64>().ok(),
            Some(("v1", v)) => sig = hex::decode(v).ok(),
            _ => {}
        }
    }
    let (Some(ts), Some(sig)) = (ts, sig) else {
        return false;
    };
    let tolerance = i64::try_from(tolerance.as_secs()).unwrap_or(i64::MAX);
    if now.abs_diff(ts) > tolerance.unsigned_abs() {
        return false;
    }
    let Ok(mut m) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    m.update(format!("{ts}.").as_bytes());
    m.update(body);
    m.verify_slice(&sig).is_ok()
}

fn mac(secret: &[u8], timestamp: i64, body: &[u8]) -> Vec<u8> {
    // HMAC accepts keys of any length, so this cannot fail.
    let mut m = match Hmac::<Sha256>::new_from_slice(secret) {
        Ok(m) => m,
        Err(_) => unreachable!("HMAC accepts any key length"),
    };
    m.update(format!("{timestamp}.").as_bytes());
    m.update(body);
    m.finalize().into_bytes().to_vec()
}

#[derive(Debug, Clone)]
pub struct WebhookChannel {
    client: reqwest::Client,
    url: String,
    secret: Vec<u8>,
}

impl WebhookChannel {
    /// The caller must have installed a rustls crypto provider (the hub uses
    /// `ring`) before creating channels.
    pub fn new(url: String, secret: Vec<u8>, timeout: Duration) -> Result<Self, SendError> {
        crate::outbound::check_url(&url).map_err(SendError::permanent)?;
        let client = crate::outbound::client_builder(timeout)
            .build()
            .map_err(|e| SendError::permanent(format!("webhook client: {e}")))?;
        Ok(WebhookChannel {
            client,
            url,
            secret,
        })
    }

    pub async fn send(&self, n: &Notification, now_unix: i64) -> Result<(), SendError> {
        let body = serde_json::to_vec(n)
            .map_err(|e| SendError::permanent(format!("serialize notification: {e}")))?;
        let resp = self
            .client
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(SIGNATURE_HEADER, sign(&self.secret, now_unix, &body))
            .header("X-MB-Event", &n.event_type)
            .header("X-MB-Delivery", &n.delivery_id)
            .header("X-MB-Seq", n.seq.to_string())
            .body(body)
            .send()
            .await
            // Never the URL: it may carry the receiver's secret (F-008).
            .map_err(|e| {
                SendError::retryable(format!("webhook request failed: {}", e.without_url()))
            })?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408 {
            Err(SendError::retryable(format!("webhook returned {status}")))
        } else {
            Err(SendError::permanent(format!("webhook returned {status}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_secs(300);

    #[test]
    fn sign_and_verify_round_trip() {
        let h = sign(b"secret", 1_000, b"{\"a\":1}");
        assert!(h.starts_with("t=1000,v1="));
        assert!(verify(b"secret", &h, b"{\"a\":1}", 1_100, T));
    }

    #[test]
    fn rejects_tampering_wrong_key_and_old_timestamps() {
        let h = sign(b"secret", 1_000, b"body");
        assert!(!verify(b"secret", &h, b"body!", 1_000, T));
        assert!(!verify(b"other", &h, b"body", 1_000, T));
        assert!(!verify(b"secret", &h, b"body", 1_000 + 301, T));
        assert!(!verify(b"secret", &h, b"body", 1_000 - 301, T));
        let forged_ts = h.replace("t=1000", "t=1200");
        assert!(!verify(b"secret", &forged_ts, b"body", 1_200, T));
    }

    #[test]
    fn rejects_malformed_headers() {
        for h in ["", "t=1", "v1=00", "t=x,v1=00", "t=1,v1=zz"] {
            assert!(!verify(b"s", h, b"b", 1, T), "{h:?}");
        }
    }

    #[test]
    fn known_vector() {
        // HMAC-SHA256(key="key", "1.The quick brown fox jumps over the lazy dog")
        // computed independently with `openssl dgst -sha256 -hmac key`.
        let h = sign(b"key", 1, b"The quick brown fox jumps over the lazy dog");
        assert_eq!(
            h,
            "t=1,v1=3ff4d3cc115b639a16dc5b217aa5c89be41d1e4b54efc356d63d0cd2a65b30f1"
        );
    }
}
