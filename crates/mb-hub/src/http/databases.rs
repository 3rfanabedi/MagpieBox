//! `/api/v1/databases`: connections to database servers (ADR-008) and the
//! databases on them.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};

use super::{agents::InventoryQuery, auth::ApiAuth};
use crate::{
    databases::{self, DbConnectionInput, DbConnectionRow},
    error::HubResult,
    state::AppState,
};

#[derive(Debug, serde::Deserialize)]
pub struct TrialQuery {
    /// The saved connection being edited.
    pub id: Option<String>,
}

/// `POST /api/v1/databases/test[?id=]`: try the details, save nothing.
pub async fn api_test(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Query(q): Query<TrialQuery>,
    Json(input): Json<DbConnectionInput>,
) -> HubResult<Json<databases::Trial>> {
    Ok(Json(
        databases::test(&state, &p.caller, input, q.id.as_deref()).await?,
    ))
}

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<DbConnectionRow>>> {
    p.caller.require(mb_core::auth::Permission::Read)?;
    Ok(Json(state.db.call(|c| Ok(databases::list(c)?)).await?))
}

/// `GET /api/v1/databases/engines`: every engine, and whether MagpieBox
/// can back it up yet.
pub async fn api_engines(ApiAuth(p): ApiAuth) -> HubResult<Json<serde_json::Value>> {
    p.caller.require(mb_core::auth::Permission::Read)?;
    Ok(Json(databases::engines()))
}

/// `POST /api/v1/databases`: logs in first (on the agent, or on the hub
/// without one), so a wrong address or password is never saved.
pub async fn api_create(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<DbConnectionInput>,
) -> HubResult<(StatusCode, Json<DbConnectionRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(databases::create(&state, &p.caller, input).await?),
    ))
}

/// `PUT /api/v1/databases/{id}`: an empty password keeps the stored one
/// unless `clear_password`.
pub async fn api_update(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<DbConnectionInput>,
) -> HubResult<Json<DbConnectionRow>> {
    Ok(Json(
        databases::update(&state, &p.caller, &id, input).await?,
    ))
}

pub async fn api_delete(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    databases::delete(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/databases/{id}/inventory[?refresh=true]`: the server's
/// version and databases.
pub async fn api_inventory(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Query(q): Query<InventoryQuery>,
) -> HubResult<Json<serde_json::Value>> {
    Ok(Json(
        databases::inventory(&state, &p.caller, &id, q.refresh).await?,
    ))
}
