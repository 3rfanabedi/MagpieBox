//! The requesting side of a backup to a linked hub's destination: restic
//! (on this hub, or an agent's through its relay) speaks the REST protocol
//! to a socket in the job's private folder, and each request goes on to
//! the other hub over the pinned link with this link's secret. Backup
//! bytes cross the sites only between the two hubs (owner's decision).

use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderName, StatusCode, header},
    response::{IntoResponse, Response},
};
use zeroize::Zeroizing;

use crate::{
    error::{HubError, HubResult},
    state::AppState,
};

/// One request may carry a pack of several MB; give slow links time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

const REQUEST_HEADERS: [HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::RANGE,
    header::ACCEPT,
];
const RESPONSE_HEADERS: [HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
];

struct Upstream {
    base: String,
    token: Zeroizing<String>,
    client: reqwest::Client,
    /// The other hub's refusal (disk pulled out there, quota, hours, link
    /// removed): the job stops with it at once instead of letting restic
    /// retry (acceptance run 2026-11-03).
    refused: tokio::sync::watch::Sender<Option<String>>,
}

/// Statuses with which the other hub refuses, not just fails: retrying
/// does not help.
fn is_refusal(s: reqwest::StatusCode) -> bool {
    matches!(s.as_u16(), 401 | 403 | 409 | 507)
}

/// The other hub's own refusal (its JSON error, not one of rclone's
/// plain-text answers on the repository), in its words.
fn reason(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    v["error"].as_str()?;
    Some(
        v["message"]
            .as_str()
            .unwrap_or("it refused this hub")
            .to_string(),
    )
}

/// What [`start`] returns: the socket, the serving task (aborted when the
/// job's session closes) and the other hub's refusal, once it refused.
pub type Started = (
    PathBuf,
    tokio::task::JoinHandle<()>,
    tokio::sync::watch::Receiver<Option<String>>,
);

/// Serve `destination_id` of `peer_id` on `<dir>/peer.sock`.
pub async fn start(
    state: &Arc<AppState>,
    peer_id: &str,
    destination_id: &str,
    dir: &std::path::Path,
) -> HubResult<Started> {
    let pid = peer_id.to_string();
    let p = state
        .db
        .call(move |c| Ok(super::get(c, &pid)?))
        .await?
        .filter(|p| p.state == "active")
        .ok_or_else(|| HubError::Unreachable("the link with that hub was removed".into()))?;
    let token = super::outgoing_token(state, &p.id).await?.ok_or_else(|| {
        HubError::Conflict("the secret for this link is missing from the vault".into())
    })?;
    let (client, _) =
        super::pin::client(p.pin.as_deref(), REQUEST_TIMEOUT).map_err(HubError::Internal)?;
    let (refused, refusal) = tokio::sync::watch::channel(None);
    let up = Arc::new(Upstream {
        base: format!("{}/api/v1/peer/repo/{destination_id}/", p.url),
        token,
        client,
        refused,
    });
    let socket = dir.join("peer.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket)
        .map_err(|e| HubError::Internal(anyhow::anyhow!("forwarder socket: {e}")))?;
    let app = Router::new().fallback(forward).with_state(up);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((socket, task, refusal))
}

impl Upstream {
    fn refuse(&self, why: String) {
        self.refused.send_if_modified(|r| {
            let new = r.is_none();
            if new {
                *r = Some(why);
            }
            new
        });
    }

    async fn check(&self) {
        let r = self
            .client
            .get(format!("{}config", self.base))
            .header(
                header::AUTHORIZATION,
                format!("Peer {}", self.token.as_str()),
            )
            .timeout(Duration::from_secs(15))
            .send()
            .await;
        if let Ok(r) = r
            && is_refusal(r.status())
        {
            let body = r.bytes().await.unwrap_or_default();
            if let Some(why) = reason(&body) {
                self.refuse(why);
            }
        }
    }
}

async fn forward(State(up): State<Arc<Upstream>>, req: Request) -> Response {
    match pass(&up, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn pass(up: &Upstream, req: Request) -> HubResult<Response> {
    let path = req.uri().path().trim_start_matches('/').to_string();
    if path.split('/').any(|s| s == ".." || s == ".") {
        return Err(HubError::BadRequest("bad repository path".into()));
    }
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let (parts, body) = req.into_parts();
    // The other hub counts uploads by their exact length and refuses one
    // without (F-005). Streaming the body on would lose it when restic sent
    // none (an empty request), so it travels as a header.
    let exact = axum::body::HttpBody::size_hint(&body).exact();
    let mut b = up
        .client
        .request(parts.method, format!("{}{path}{query}", up.base))
        .header(header::AUTHORIZATION, format!("Peer {}", up.token.as_str()));
    for h in REQUEST_HEADERS {
        if let Some(v) = parts.headers.get(&h) {
            b = b.header(h, v);
        }
    }
    if !parts.headers.contains_key(header::CONTENT_LENGTH)
        && let Some(n) = exact
    {
        b = b.header(header::CONTENT_LENGTH, n);
    }
    let resp = match b
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            // It may have answered before taking the whole upload: ask
            // once more, with nothing to send, whether it refuses.
            up.check().await;
            return Err(HubError::Unreachable(format!("the other hub: {e}")));
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if is_refusal(resp.status()) {
        let body = resp.bytes().await.unwrap_or_default();
        match reason(&body) {
            Some(why) => up.refuse(why),
            // HEAD (restic's first look at a repository) has no body: ask
            // once with GET for the other hub's words.
            None if body.is_empty() => up.check().await,
            None => {}
        }
        return Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .map_err(|e| HubError::Internal(e.into()));
    }
    let mut out = Response::builder().status(status);
    for h in RESPONSE_HEADERS {
        if let Some(v) = resp.headers().get(h.as_str()) {
            out = out.header(h, v.as_bytes());
        }
    }
    out.body(Body::from_stream(resp.bytes_stream()))
        .map_err(|e| HubError::Internal(e.into()))
}

#[cfg(test)]
mod tests {
    use super::reason;

    #[test]
    fn only_the_other_hubs_own_errors_are_refusals() {
        assert_eq!(
            reason(br#"{"error":"conflict","message":"MBX-01 is not plugged in at site-b"}"#)
                .as_deref(),
            Some("MBX-01 is not plugged in at site-b")
        );
        // rclone's plain-text answers on the repository are passed on as
        // they are; restic decides.
        assert_eq!(reason(b"409 Conflict\n"), None);
        assert_eq!(reason(b""), None);
        assert_eq!(reason(br#"{"message":"no error field"}"#), None);
    }
}
