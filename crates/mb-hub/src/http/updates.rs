//! `/api/v1/updates`: is a newer MagpieBox out (ADR-013 B).

use std::sync::Arc;

use axum::{Json, extract::State};

use super::auth::ApiAuth;
use crate::{
    error::HubResult,
    state::AppState,
    updates::{self, SetReq, Status},
};

pub async fn api_status(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Status>> {
    Ok(Json(updates::status(&state, &p.caller).await?))
}

pub async fn api_set(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(r): Json<SetReq>,
) -> HubResult<Json<Status>> {
    Ok(Json(updates::set(&state, &p.caller, r).await?))
}

pub async fn api_check(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Status>> {
    Ok(Json(updates::check_now(&state, &p.caller).await?))
}
