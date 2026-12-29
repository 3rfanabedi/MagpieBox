//! Schedules, plug requests, dry-run planner and capacity forecast:
//! `/api/v1/schedules…`, `/api/v1/plug-requests`, `/api/v1/plan/…` and the
//! minimal pages.

// Form and template structs: no Debug, consistent with ui.rs.
#![allow(missing_debug_implementations)]

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use super::auth::ApiAuth;
use crate::{
    error::{HubError, HubResult},
    scheduler::{self, DryRun, Forecast, PlugRequest, ScheduleInput, ScheduleRow},
    state::AppState,
};

// ---------------------------------------------------------------- API

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<ScheduleRow>>> {
    Ok(Json(state.db.call(|c| Ok(scheduler::schedules(c)?)).await?))
}

pub async fn api_create(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<ScheduleInput>,
) -> HubResult<(StatusCode, Json<ScheduleRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(scheduler::create_schedule(&state, &p.caller, input).await?),
    ))
}

pub async fn api_update(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<ScheduleInput>,
) -> HubResult<Json<ScheduleRow>> {
    Ok(Json(
        scheduler::update_schedule(&state, &p.caller, &id, input).await?,
    ))
}

pub async fn api_delete(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    scheduler::delete_schedule(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct CalendarQuery {
    /// First day, `YYYY-MM-DD` in the site time zone.
    pub from: String,
    pub days: Option<i64>,
}

/// Backups that ran and runs still planned, day by day.
pub async fn api_calendar(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(q): Query<CalendarQuery>,
) -> HubResult<Json<scheduler::Calendar>> {
    Ok(Json(
        scheduler::calendar(&state, &q.from, q.days.unwrap_or(7)).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct PreviewQuery {
    pub cron: String,
    pub n: Option<usize>,
}

/// Next runs of a cron line in the site time zone.
pub async fn api_preview(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(q): Query<PreviewQuery>,
) -> HubResult<Json<serde_json::Value>> {
    let runs = scheduler::preview(&state, &q.cron, q.n.unwrap_or(5).min(50))?;
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    Ok(Json(
        serde_json::json!({ "cron": q.cron, "time_zone": tz.iana_name(), "next": runs }),
    ))
}

pub async fn api_plug_requests(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<PlugRequest>>> {
    Ok(Json(
        state
            .db
            .call(|c| Ok(scheduler::plug_requests(c, false)?))
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct DryRunQuery {
    /// RFC 3339; default now.
    pub at: Option<String>,
}

pub async fn api_dry_run(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(q): Query<DryRunQuery>,
) -> HubResult<Json<DryRun>> {
    let at = match q.at.as_deref() {
        Some(s) => Some(
            s.parse()
                .map_err(|_| HubError::BadRequest("at must be an RFC 3339 time".into()))?,
        ),
        None => None,
    };
    Ok(Json(scheduler::dry_run(&state, at).await?))
}

pub async fn api_forecast(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<Forecast>>> {
    Ok(Json(scheduler::forecast(&state).await?))
}
