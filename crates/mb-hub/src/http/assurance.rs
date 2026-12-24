//! Phase 8 assurance routes: the 3-2-1 view, copy rules, offsite marks.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use mb_planner::copies::CopyRule;
use serde::Deserialize;

use super::auth::ApiAuth;
use crate::{
    assurance::{self, JobCopies},
    error::HubResult,
    state::AppState,
};

pub async fn api_copies(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<JobCopies>>> {
    Ok(Json(assurance::list(&state, &p.caller).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleReq {
    /// `null` removes the rule.
    pub rule: Option<CopyRule>,
}

pub async fn api_set_rule(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<RuleReq>,
) -> HubResult<Json<JobCopies>> {
    Ok(Json(
        assurance::set_rule(&state, &p.caller, &id, r.rule).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OffsiteReq {
    pub offsite: bool,
}

pub async fn api_set_offsite(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<OffsiteReq>,
) -> HubResult<StatusCode> {
    assurance::set_offsite(&state, &p.caller, &id, r.offsite).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    /// One backup job only (this hub).
    #[serde(default)]
    pub job: Option<String>,
}

/// Search the file-name index here and at linked same-organisation hubs.
pub async fn api_search(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    axum::extract::Query(q): axum::extract::Query<SearchQuery>,
) -> HubResult<Json<Vec<crate::index::SiteHits>>> {
    Ok(Json(
        crate::index::search_all(&state, &p.caller, &q.q, q.job).await?,
    ))
}

/// A linked hub of the same organisation searches this hub's index
/// (read-only; partners do not see this hub's catalog).
pub async fn peer_search(
    State(state): State<Arc<AppState>>,
    super::peers::PeerAuth(p): super::peers::PeerAuth,
    axum::extract::Query(q): axum::extract::Query<SearchQuery>,
) -> HubResult<Json<crate::index::SiteHits>> {
    if p.kind != "organisation" {
        return Err(crate::error::HubError::Forbidden);
    }
    Ok(Json(crate::index::search_local(&state, &q.q, None).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillReq {
    /// `null` turns drills off.
    pub drill: Option<crate::backup::drill::DrillSettings>,
}

pub async fn api_set_drill(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<DrillReq>,
) -> HubResult<Json<JobCopies>> {
    Ok(Json(
        assurance::set_drill(&state, &p.caller, &id, r.drill).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillNowReq {
    pub destination_id: String,
}

pub async fn api_drill_now(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<DrillNowReq>,
) -> HubResult<(StatusCode, Json<crate::backup::store::JobRow>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(assurance::drill_now(&state, &p.caller, &id, &r.destination_id).await?),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsolidateReq {
    /// Where the backups go.
    pub to: String,
    /// `retire <disk name>`.
    pub confirm: String,
}

/// Move every backup off a disk, verify, then retire it.
pub async fn api_consolidate(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<ConsolidateReq>,
) -> HubResult<(StatusCode, Json<crate::backup::store::JobRow>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(crate::backup::consolidate(&state, &p.caller, &id, &r.to, &r.confirm).await?),
    ))
}

/// Capacity, recovery point and time, disk ageing (Phase 8).
pub async fn api_reports(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<crate::reports::Reports>> {
    Ok(Json(crate::reports::get(&state, &p.caller).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatReq {
    /// `null` removes it.
    pub url: Option<String>,
    #[serde(default = "five")]
    pub every_minutes: u32,
}

fn five() -> u32 {
    5
}

pub async fn api_heartbeat(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<crate::heartbeat::Status>> {
    Ok(Json(crate::heartbeat::status(&state, &p.caller).await?))
}

pub async fn api_set_heartbeat(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(r): Json<HeartbeatReq>,
) -> HubResult<Json<crate::heartbeat::Status>> {
    Ok(Json(
        crate::heartbeat::set(&state, &p.caller, r.url, r.every_minutes).await?,
    ))
}

pub async fn api_test_heartbeat(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<crate::heartbeat::Status>> {
    Ok(Json(crate::heartbeat::test(&state, &p.caller).await?))
}
