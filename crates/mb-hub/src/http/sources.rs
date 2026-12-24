//! `/api/v1/sources`: everything backups read from, in one list, with a
//! test and a folder browser per source (`crate::sources`).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;

use super::auth::ApiAuth;
use crate::{
    error::HubResult,
    sources::{self, SourceView, TestReport},
    state::AppState,
};

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<SourceView>>> {
    Ok(Json(sources::list(&state, &p.caller).await?))
}

#[derive(Debug, Deserialize)]
pub struct BrowseQuery {
    #[serde(default)]
    pub path: String,
}

/// `GET /api/v1/sources/{kind}/{id}/list?path=`: one folder.
pub async fn api_browse(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((kind, id)): Path<(String, String)>,
    Query(q): Query<BrowseQuery>,
) -> HubResult<Json<mb_proto::fs::Listing>> {
    Ok(Json(
        sources::browse(&state, &p.caller, &kind, &id, &q.path).await?,
    ))
}

/// `POST /api/v1/sources/{kind}/{id}/test`: does it work, and what can it
/// reach.
pub async fn api_test(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((kind, id)): Path<(String, String)>,
) -> HubResult<Json<TestReport>> {
    Ok(Json(sources::test(&state, &p.caller, &kind, &id).await?))
}
