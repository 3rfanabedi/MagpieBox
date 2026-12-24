//! Links to other hubs (ADR-010): `/api/v1/peers` for this hub's admins,
//! and `/api/v1/peer/*`, which other hubs call — pairing without
//! credentials (nothing is trusted until an admin approves the code),
//! everything else with the secret exchanged at pairing.

use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequestParts, Path, Query, Request, State},
    http::{StatusCode, request::Parts},
    response::Response,
};
use mb_proto::peer::{Claim, ClaimReply, Hello, HelloReply, Inventory};
use serde::Deserialize;

use super::auth::{ApiAuth, client_ip};
use crate::{
    error::{HubError, HubResult},
    events::StoredEvent,
    peers::{self, Cached, PairInput, Peer, PeerView, SettingsInput},
    state::AppState,
};

// ------------------------------------------------------------ admin API

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<PeerView>>> {
    Ok(Json(peers::views(&state).await?))
}

pub async fn api_pair(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<PairInput>,
) -> HubResult<(StatusCode, Json<PeerView>)> {
    Ok((
        StatusCode::CREATED,
        Json(peers::start(&state, &p.caller, input).await?),
    ))
}

pub async fn api_confirm(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<SettingsInput>,
) -> HubResult<Json<PeerView>> {
    Ok(Json(peers::confirm(&state, &p.caller, &id, input).await?))
}

pub async fn api_update(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<SettingsInput>,
) -> HubResult<Json<PeerView>> {
    Ok(Json(peers::update(&state, &p.caller, &id, input).await?))
}

pub async fn api_remove(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    peers::remove(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn api_inventory(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<Cached>> {
    Ok(Json(peers::cached(&state, &p.caller, &id).await?))
}

pub async fn api_refresh(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<PeerView>> {
    Ok(Json(peers::refresh(&state, &p.caller, &id).await?))
}

// ------------------------------------------------------------ peer API

/// The calling peer, from `Authorization: Peer <secret>`.
#[derive(Debug)]
pub struct PeerAuth(pub Peer);

impl FromRequestParts<Arc<AppState>> for PeerAuth {
    type Rejection = HubError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        if !state.cfg.peers.enabled {
            return Err(HubError::NotFound);
        }
        let token = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Peer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or(HubError::Unauthorized)?
            .to_string();
        // Only the inventory, events, whoami and unlink are served to a hub
        // that does not fit: they are how each side learns the other's
        // version and pauses the link (ADR-013 part D).
        let link = parts
            .headers
            .get(mb_proto::peer::LINK_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let path = parts.uri.path();
        let always = [
            "/peer/inventory",
            "/peer/events",
            "/peer/whoami",
            "/peer/unlink",
        ]
        .iter()
        .any(|e| path.ends_with(e));
        let refusal = if always { None } else { link_refusal(link) };
        let ip = client_ip(parts);
        let key = format!("peer-auth:{ip}");
        if !state.unlock_limiter.allowed(&key) {
            return Err(HubError::RateLimited);
        }
        match state
            .db
            .call(move |c| Ok(peers::by_token(c, &token)?))
            .await?
        {
            // Known hub, but one this build does not fit (checked only
            // after the secret, so nobody else learns anything).
            Some(_) if refusal.is_some() => Err(HubError::Conflict(refusal.unwrap_or_default())),
            Some(p) => Ok(PeerAuth(p)),
            None => {
                state.unlock_limiter.record_failure(&key);
                Err(HubError::Unauthorized)
            }
        }
    }
}

/// Why a request from a hub that sent `link` (`<protocol> <oldest>`, empty
/// before 0.9.1) is not served here.
fn link_refusal(link: &str) -> Option<String> {
    let mut it = link
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap_or(0));
    let (theirs, min) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
    mb_proto::peer::link_fits(theirs, min, "the calling hub", "(another version)")
        .err()
        .map(|_| {
            format!(
                "this hub runs MagpieBox {} and does not speak the calling hub's link protocol; \
                 the link is paused until the older hub is upgraded",
                env!("CARGO_PKG_VERSION")
            )
        })
}

pub async fn peer_hello(
    State(state): State<Arc<AppState>>,
    parts: Parts,
    Json(h): Json<Hello>,
) -> HubResult<Json<HelloReply>> {
    Ok(Json(peers::hello(&state, h, &client_ip(&parts)).await?))
}

pub async fn peer_claim(
    State(state): State<Arc<AppState>>,
    parts: Parts,
    Json(c): Json<Claim>,
) -> HubResult<Json<ClaimReply>> {
    Ok(Json(peers::claim(&state, c, &client_ip(&parts)).await?))
}

pub async fn peer_inventory(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
) -> HubResult<Json<Inventory>> {
    Ok(Json(peers::inventory_for(&state, &p).await?))
}

#[derive(Debug, Deserialize)]
pub struct AfterQuery {
    #[serde(default)]
    pub after: i64,
}

pub async fn peer_events(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    Query(q): Query<AfterQuery>,
) -> HubResult<Json<Vec<StoredEvent>>> {
    Ok(Json(peers::events_for(&state, &p, q.after).await?))
}

pub async fn peer_unlink(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
) -> HubResult<StatusCode> {
    peers::unlinked_by(&state, &p).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// restic REST requests of a linked hub for one of our destinations.
pub async fn peer_repo(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    Path((dest, rest)): Path<(String, String)>,
    req: Request,
) -> HubResult<Response> {
    peers::serve::handle(&state, &p, &dest, &rest, req).await
}

/// The same for the repository root (`POST /?create=true`).
pub async fn peer_repo_root(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    Path(dest): Path<String>,
    req: Request,
) -> HubResult<Response> {
    peers::serve::handle(&state, &p, &dest, "", req).await
}

pub async fn peer_plug_request(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    Json(ask): Json<peers::serve::PlugAsk>,
) -> HubResult<Json<peers::serve::PlugAnswer>> {
    Ok(Json(peers::serve::plug_request(&state, &p, ask).await?))
}

#[derive(Debug, Deserialize)]
pub struct DoneReq {
    pub destination_id: String,
}

pub async fn peer_plug_done(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    Json(d): Json<DoneReq>,
) -> HubResult<StatusCode> {
    peers::serve::plug_done(&state, &p, &d.destination_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------ actions

/// Ask a linked hub to do something (organisation links).
pub async fn api_act(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(action): Json<peers::act::Action>,
) -> HubResult<Json<peers::act::ActAnswer>> {
    Ok(Json(
        peers::act::send(&state, &p.caller, &id, action).await?,
    ))
}

pub async fn api_approvals(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<peers::act::Approval>>> {
    p.caller.require(mb_core::auth::Permission::ManagePeers)?;
    Ok(Json(peers::act::approvals(&state).await?))
}

#[derive(Debug, Deserialize)]
pub struct DecideReq {
    pub approve: bool,
    #[serde(default)]
    pub confirm: String,
}

pub async fn api_decide(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(d): Json<DecideReq>,
) -> HubResult<Json<peers::act::Approval>> {
    Ok(Json(
        peers::act::decide(&state, &p.caller, &id, d.approve, &d.confirm).await?,
    ))
}

/// A linked hub's action request.
pub async fn peer_act(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    parts: Parts,
    Json(req): Json<peers::act::ActRequest>,
) -> HubResult<Json<peers::act::ActAnswer>> {
    Ok(Json(
        peers::act::handle(&state, &p, req, &client_ip(&parts)).await?,
    ))
}

// ------------------------------------------------------------ scan

pub async fn api_scan(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<peers::scan::ScanInput>,
) -> HubResult<Json<peers::scan::ScanResult>> {
    Ok(Json(peers::scan::scan(&state, &p.caller, input).await?))
}

/// Which hub this is (no credentials: names only, for "Find hubs").
pub async fn peer_whoami(
    State(state): State<Arc<AppState>>,
) -> HubResult<Json<peers::scan::WhoAmI>> {
    if !state.cfg.peers.enabled {
        return Err(HubError::NotFound);
    }
    Ok(Json(peers::scan::whoami(&state)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn link_header() {
        assert!(super::link_refusal("").is_none());
        assert!(super::link_refusal("1 1").is_none());
        assert!(super::link_refusal("garbage").is_none());
        let next = mb_proto::peer::LINK_PROTOCOL + 5;
        assert!(super::link_refusal(&format!("{next} {next}")).is_some());
    }
}
